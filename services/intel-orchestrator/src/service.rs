use crate::pipeline::{draft_and_audit, record_checkpoint, OrchestratorHandle, CANCELLED_ERR};
use crate::workflows::{WorkflowContext, WorkflowRegistry};
use chrono::Utc;
use contracts_proto::intel::v1::{
    orchestrator_service_server::OrchestratorService, AgUiEventFrame, ForkFromBundleRequest,
    GetWorkflowRequest, HumanApprovalRequest, HumanApprovalResponse, StartWorkflowRequest,
    StartWorkflowResponse, StreamRunEventsRequest, WorkflowSnapshotResponse,
};
use domain_core::{parse_workflow_kind, Topic, WorkflowRun, WORKFLOW_KIND_INTEL_ARTICLE};
use infra_model_router::ModelRouter;
use infra_nats::NatsBus;
use infra_postgres::PostgresStore;
use infra_seaweedfs::SeaweedFsStore;
use infra_wechat::WeChatDraftPublisher;
use ports::{KnowledgeStorePort, PublisherPort};
use shared_kernel::{ApprovalAuthority, BudgetPolicy, BudgetUsage};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{broadcast, watch, RwLock};
use tokio_stream::{wrappers::BroadcastStream, Stream, StreamExt};
use tonic::{Request, Response, Status};
use uuid::Uuid;

pub(crate) type CancelRegistry = Arc<RwLock<HashMap<Uuid, watch::Sender<bool>>>>;

pub(crate) struct OrchestratorSvc {
    pub(crate) pg: Arc<PostgresStore>,
    pub(crate) nats: Arc<NatsBus>,
    pub(crate) router: Arc<ModelRouter>,
    pub(crate) authority: Arc<ApprovalAuthority>,
    pub(crate) seaweed: Option<Arc<SeaweedFsStore>>,
    pub(crate) wechat: Option<Arc<WeChatDraftPublisher>>,
    pub(crate) ingestor_url: String,
    pub(crate) tx: broadcast::Sender<AgUiEventFrame>,
    pub(crate) seq: AtomicU64,
    pub(crate) active_cancels: CancelRegistry,
}

async fn finalize_cancelled_run(h: &OrchestratorHandle, run: &mut WorkflowRun) {
    let img_count = run
        .artifact_json
        .as_ref()
        .and_then(|v| v.get("images"))
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    if run.article.is_some() {
        run.status = "awaiting_human_approval".into();
        run.error = None;
    } else {
        run.status = "interrupted".into();
        run.error = Some(if img_count > 0 {
            format!("已按你的要求停止（已保留已生成的 {img_count} 张图片）")
        } else if run.evidence_bundle.is_some() {
            "已按你的要求停止（已保留收集到的参考资料，点「再试一次」可直接续写）".into()
        } else {
            "已按你的要求停止（可以随时点「再试一次」或换个要求重来）".into()
        });
    }
    run.updated_at = Utc::now();
    let _ = h.pg.upsert_run(run).await;
    let _ = h
        .pg
        .append_audit_chain(
            run.tenant_id,
            "user",
            "run_cancelled_by_user",
            run.id,
            serde_json::json!({
                "final_status": run.status,
                "preserved_article": run.article.is_some(),
                "preserved_evidence": run.evidence_bundle.is_some(),
                "preserved_images": img_count,
            }),
        )
        .await;
    let _ = h
        .emit_frame(
            run.id,
            "STATE_DELTA",
            "cancel",
            "已按你的要求停止任务",
            serde_json::json!({ "status": run.status, "cancelled": true }),
        )
        .await;
}

impl OrchestratorSvc {
    async fn register_run_handle(&self, run_id: Uuid) -> Arc<OrchestratorHandle> {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.active_cancels.write().await.insert(run_id, cancel_tx);
        Arc::new(OrchestratorHandle {
            pg: self.pg.clone(),
            nats: self.nats.clone(),
            router: self.router.clone(),
            seaweed: self.seaweed.clone(),
            ingestor_url: self.ingestor_url.clone(),
            tx: self.tx.clone(),
            seq: Arc::new(AtomicU64::new(self.seq.fetch_add(10000, Ordering::Relaxed))),
            cancel_rx,
        })
    }

    async fn emit(&self, run_id: Uuid, event_type: &str, node_id: &str, message: &str, payload: serde_json::Value) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let frame = AgUiEventFrame {
            seq,
            run_id: run_id.to_string(),
            event_type: event_type.into(),
            node_id: node_id.into(),
            message: message.into(),
            payload_json: payload.to_string(),
            emitted_at_ms: Utc::now().timestamp_millis(),
        };
        if let Err(e) = self
            .nats
            .publish_dedup(
                &format!("agui.run.{run_id}"),
                Uuid::now_v7(),
                &serde_json::json!({
                    "seq": frame.seq,
                    "run_id": frame.run_id,
                    "event_type": frame.event_type,
                    "node_id": frame.node_id,
                    "message": frame.message,
                    "payload": payload,
                    "emitted_at_ms": frame.emitted_at_ms,
                }),
            )
            .await
        {
            tracing::warn!(error = %e, "failed publishing AG-UI frame to NATS");
        }
        let _ = self.tx.send(frame);
    }
}

#[tonic::async_trait]
impl OrchestratorService for OrchestratorSvc {
    type StreamRunEventsStream = Pin<Box<dyn Stream<Item = Result<AgUiEventFrame, Status>> + Send>>;

    async fn start_workflow(
        &self,
        request: Request<StartWorkflowRequest>,
    ) -> Result<Response<StartWorkflowResponse>, Status> {
        let req = request.into_inner();
        let tenant_id = Uuid::parse_str(&req.tenant_id).map_err(|e| Status::invalid_argument(e.to_string()))?;
        let topic_id = Uuid::now_v7();
        let run_id = Uuid::now_v7();
        let now = Utc::now();
        let budget = req
            .budget
            .map(|b| BudgetPolicy {
                max_turns: b.max_turns.max(1),
                max_tool_calls: b.max_tool_calls.max(1),
                max_total_tokens: b.max_total_tokens.max(1000),
                max_cost_usd: b.max_cost_usd.max(0.01),
            })
            .unwrap_or_default();

        self.pg
            .upsert_topic(&Topic {
                id: topic_id,
                tenant_id,
                title: req.topic_title.clone(),
                query: req.query.clone(),
                created_at: now,
            })
            .await
            .map_err(|e| Status::internal(e.to_string()))?;

        let workflow_kind = parse_workflow_kind(&req.workflow_kind)
            .map_err(Status::invalid_argument)?
            .to_string();
        let input_json = if req.input_json.trim().is_empty() {
            None
        } else {
            Some(serde_json::from_str(&req.input_json).map_err(|e| Status::invalid_argument(format!("input_json 格式非法：{e}")))?)
        };

        let mut run = WorkflowRun {
            id: run_id,
            tenant_id,
            topic_id,
            workflow_kind,
            objective: req.objective.clone(),
            status: "planned".into(),
            budget,
            usage: BudgetUsage::default(),
            evidence_bundle: None,
            article: None,
            input_json,
            artifact_json: None,
            error: None,
            created_at: now,
            updated_at: now,
        };
        self.pg.upsert_run(&run).await.map_err(|e| Status::internal(e.to_string()))?;

        let policy = self.router.policy().await;
        let handle = self.register_run_handle(run_id).await;
        let active_cancels = self.active_cancels.clone();
        let query = req.query.clone();
        let max_sources = req.max_sources.clamp(1, policy.max_sources_limit.clamp(1, 20));
        let traceparent = req.traceparent.clone();
        tokio::spawn(async move {
            let branch_id = Uuid::now_v7();
            let registry = WorkflowRegistry::default_registry();
            let ctx = WorkflowContext {
                handle: &handle,
                run: &mut run,
                branch_id,
                query: &query,
                max_sources,
                traceparent: &traceparent,
            };
            if let Err(err) = registry.dispatch(ctx).await {
                if err == CANCELLED_ERR || handle.is_cancelled() {
                    finalize_cancelled_run(&handle, &mut run).await;
                } else {
                    run.status = "failed".into();
                    run.error = Some(err.clone());
                    run.updated_at = Utc::now();
                    let _ = handle.pg.upsert_run(&run).await;
                    let _ = handle.emit_frame(run.id, "RUN_ERROR", "pipeline", &err, serde_json::json!({})).await;
                }
            }
            active_cancels.write().await.remove(&run_id);
        });

        Ok(Response::new(StartWorkflowResponse {
            run_id: run_id.to_string(),
            topic_id: topic_id.to_string(),
            status: "planned".into(),
        }))
    }

    async fn get_workflow(&self, request: Request<GetWorkflowRequest>) -> Result<Response<WorkflowSnapshotResponse>, Status> {
        let run_id = Uuid::parse_str(&request.into_inner().run_id).map_err(|e| Status::invalid_argument(e.to_string()))?;
        let run = self
            .pg
            .get_run(run_id)
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .ok_or_else(|| Status::not_found("未找到工作流任务"))?;
        let checkpoints = self.pg.list_checkpoints_for_run(run_id).await.unwrap_or_default();
        let mut val = serde_json::to_value(&run).map_err(|e| Status::internal(e.to_string()))?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("checkpoints".into(), serde_json::to_value(checkpoints).unwrap_or_default());
        }
        Ok(Response::new(WorkflowSnapshotResponse {
            run_json: serde_json::to_string(&val).unwrap_or_default(),
        }))
    }

    async fn fork_from_bundle(&self, request: Request<ForkFromBundleRequest>) -> Result<Response<StartWorkflowResponse>, Status> {
        let req = request.into_inner();
        let source_id = Uuid::parse_str(&req.source_run_id).map_err(|e| Status::invalid_argument(e.to_string()))?;
        let source = self
            .pg
            .get_run(source_id)
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .ok_or_else(|| Status::not_found("源任务不存在"))?;
        let bundle = source
            .evidence_bundle
            .ok_or_else(|| Status::failed_precondition("源任务尚无冻结证据包，无法分叉"))?;
        let parent_cp = self.pg.list_checkpoints_for_run(source_id).await.ok().and_then(|v| v.last().map(|c| c.id));

        let run_id = Uuid::now_v7();
        let branch_id = Uuid::now_v7();
        let now = Utc::now();
        let feedback = if req.editorial_feedback.trim().is_empty() {
            "换一个更锋利、偏实操落地的角度重写".to_string()
        } else {
            req.editorial_feedback.trim().to_string()
        };
        let mut forked = WorkflowRun {
            id: run_id,
            tenant_id: source.tenant_id,
            topic_id: source.topic_id,
            workflow_kind: WORKFLOW_KIND_INTEL_ARTICLE.into(),
            objective: format!("{}（分叉：{}）", source.objective, feedback),
            status: "drafting".into(),
            budget: source.budget,
            usage: BudgetUsage::default(),
            evidence_bundle: Some(bundle.clone()),
            article: None,
            input_json: None,
            artifact_json: None,
            error: None,
            created_at: now,
            updated_at: now,
        };
        self.pg.upsert_run(&forked).await.map_err(|e| Status::internal(e.to_string()))?;

        let handle = self.register_run_handle(run_id).await;
        let active_cancels = self.active_cancels.clone();
        let forked_topic_id = forked.topic_id.to_string();
        tokio::spawn(async move {
            let _ = handle.emit_frame(run_id, "RUN_STARTED", "fork", "已零成本复用冻结证据包，开始流式分叉重写…", serde_json::json!({ "source_run_id": source_id })).await;
            let _ = record_checkpoint(
                &handle,
                &forked,
                branch_id,
                parent_cp,
                "fork_from_bundle",
                format!("复用冻结证据包 {}（{} 条）", &bundle.bundle_sha256[..12], bundle.items.len()),
                0,
                0,
                0,
                0.0,
                0,
            )
            .await;
            if let Err(err) = draft_and_audit(&handle, &mut forked, branch_id, parent_cp, &bundle, Some(&feedback)).await {
                if err == CANCELLED_ERR || handle.is_cancelled() {
                    finalize_cancelled_run(&handle, &mut forked).await;
                } else {
                    forked.status = "failed".into();
                    forked.error = Some(err.clone());
                    forked.updated_at = Utc::now();
                    let _ = handle.pg.upsert_run(&forked).await;
                    let _ = handle.emit_frame(run_id, "RUN_ERROR", "draft", &err, serde_json::json!({})).await;
                }
            }
            active_cancels.write().await.remove(&run_id);
        });

        Ok(Response::new(StartWorkflowResponse {
            run_id: run_id.to_string(),
            topic_id: forked_topic_id,
            status: "drafting".into(),
        }))
    }

    async fn submit_human_approval(&self, request: Request<HumanApprovalRequest>) -> Result<Response<HumanApprovalResponse>, Status> {
        let req = request.into_inner();
        let run_id = Uuid::parse_str(&req.run_id).map_err(|e| Status::invalid_argument(e.to_string()))?;
        let mut run = self
            .pg
            .get_run(run_id)
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .ok_or_else(|| Status::not_found("任务不存在"))?;
        let article = run.article.clone().ok_or_else(|| Status::failed_precondition("无待审批文章"))?;

        if !req.approved {
            run.status = "rejected".into();
            run.updated_at = Utc::now();
            self.pg.upsert_run(&run).await.map_err(|e| Status::internal(e.to_string()))?;
            let audit = self
                .pg
                .append_audit_chain(
                    run.tenant_id,
                    &req.approver_user_id,
                    "approval_rejected",
                    article.id,
                    serde_json::json!({ "comment": req.comment }),
                )
                .await
                .map_err(|e| Status::internal(e.to_string()))?;
            return Ok(Response::new(HumanApprovalResponse {
                run_status: run.status.clone(),
                draft_id: String::new(),
                publish_mode: "rejected".into(),
                audit_entry_hash: audit.entry_hash,
                run_json: serde_json::to_string(&run).unwrap_or_default(),
            }));
        }

        let Some(wechat) = &self.wechat else {
            return Err(Status::failed_precondition(
                "未配置 WECHAT_APP_ID / WECHAT_APP_SECRET，拒绝伪造草稿箱推送成功；请配置凭证后重试审批",
            ));
        };

        let token = self.authority.sign_approval(run.id, article.id, &article.article_sha256, &req.approver_user_id, 15);
        self.pg
            .append_audit_chain(
                run.tenant_id,
                &req.approver_user_id,
                "approval_granted_ed25519",
                article.id,
                serde_json::json!({ "approval_id": token.approval_id, "article_sha256": article.article_sha256 }),
            )
            .await
            .map_err(|e| Status::internal(e.to_string()))?;

        let custom_cover = if let Some(s3) = &self.seaweed {
            let canonical_key = format!("{}/covers/{}", run.tenant_id, run.id);
            let legacy_key = format!("{}/covers/{}.png", run.tenant_id, run.id);
            let loaded = match s3.get_raw_object(&canonical_key).await {
                Ok(b) if !b.is_empty() => Ok(b),
                _ => s3.get_raw_object(&legacy_key).await,
            };
            match loaded {
                Ok(bytes) if !bytes.is_empty() => {
                    tracing::info!(run_id = %run.id, bytes = bytes.len(), "loaded custom cover from SeaweedFS for WeChat draft");
                    Some(bytes)
                }
                _ => None,
            }
        } else {
            None
        };

        let policy = self.router.policy().await;
        let receipt = wechat
            .push_wechat_draft_with_cover(
                &article.title,
                &policy.author_name,
                &article.markdown,
                &article.article_sha256,
                &token,
                custom_cover.as_deref(),
            )
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        let audit = self
            .pg
            .append_audit_chain(
                run.tenant_id,
                "intel-orchestrator",
                "wechat_draft_add_only",
                article.id,
                serde_json::json!({
                    "media_id": receipt.media_id,
                    "uploaded_images": receipt.uploaded_images,
                    "cover_source": receipt.cover_source,
                }),
            )
            .await
            .map_err(|e| Status::internal(e.to_string()))?;

        run.status = "draft_pushed".into();
        run.updated_at = Utc::now();
        self.pg.upsert_run(&run).await.map_err(|e| Status::internal(e.to_string()))?;
        self.emit(run.id, "RUN_FINISHED", "publish_draft", "已写入公众号草稿箱", serde_json::json!({ "media_id": receipt.media_id })).await;

        Ok(Response::new(HumanApprovalResponse {
            run_status: run.status.clone(),
            draft_id: receipt.media_id,
            publish_mode: receipt.mode,
            audit_entry_hash: audit.entry_hash,
            run_json: serde_json::to_string(&run).unwrap_or_default(),
        }))
    }

    async fn stream_run_events(&self, request: Request<StreamRunEventsRequest>) -> Result<Response<Self::StreamRunEventsStream>, Status> {
        let req = request.into_inner();
        let target_run = req.run_id;
        let last_seq = req.last_event_seq;
        let rx = self.tx.subscribe();
        let stream = BroadcastStream::new(rx).filter_map(move |res| match res {
            Ok(frame) if frame.run_id == target_run && frame.seq > last_seq => Some(Ok(frame)),
            _ => None,
        });
        Ok(Response::new(Box::pin(stream)))
    }
}
