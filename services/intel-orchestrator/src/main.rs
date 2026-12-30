use chrono::Utc;
use contracts_proto::intel::v1::{
    ingestion_service_client::IngestionServiceClient,
    orchestrator_service_server::{OrchestratorService, OrchestratorServiceServer},
    AgUiEventFrame, ForkFromBundleRequest, GetWorkflowRequest, HumanApprovalRequest,
    HumanApprovalResponse, SearchAndIngestRequest, StartWorkflowRequest, StartWorkflowResponse,
    StreamRunEventsRequest, WorkflowSnapshotResponse,
};
use domain_core::{
    audit_article_citations, AgentCheckpoint, ArticleDraft, FrozenEvidenceBundle, NumberedEvidence,
    SourceAuthorityTier, Topic, WorkflowRun,
};
use infra_model_router::ModelRouter;
use infra_nats::NatsBus;
use infra_postgres::PostgresStore;
use infra_seaweedfs::SeaweedFsStore;
use infra_wechat::WeChatDraftPublisher;
use ports::{KnowledgeStorePort, LlmPort, LlmRequest, ModelRole, PublisherPort};
use shared_kernel::{sha256_hex, ApprovalAuthority, BudgetPolicy, BudgetUsage};
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tokio_stream::{wrappers::BroadcastStream, Stream, StreamExt};
use tonic::{transport::Server, Request, Response, Status};
use uuid::Uuid;

const WRITER_PREFIX: &str = r#"你是云说情报首席专栏主笔。只能基于【冻结证据包】撰写完整高质量 Markdown 长文：
1. 开篇有画面感与问题钩子，正文拆为 3–4 个 ## 小节（必要时含 Markdown 对比表），结尾克制有力。
2. 凡引用事实、数据或观点必须在句尾标注对应 [E#] 编号。
3. 严禁编造不在冻结证据包中的编号或统计数据；去除「此外」「值得注意的是」「综上所述」「由此可见」等 AI 模板过渡词。"#;

const REVIEWER_PREFIX: &str = r#"你是严谨的事实核验与去 AI 味审校编辑。只输出合法 JSON 对象，不要附加解释文字：
{
  "verdict": "pass" | "revise",
  "issues": [
    { "type": "unsupported_claim|ai_tone|contradiction|style", "excerpt": "原文短句", "reason": "具体问题与建议" }
  ],
  "summary": "一句话审校结论（不超过60字）"
}
检查项：
1. unsupported_claim：超出冻结证据包范围的事实断言、数据或未标注 [E#] 的关键论断。
2. contradiction：与证据包原文数值、口径或结论相反的表述。
3. ai_tone：模板过渡词（如「此外」「值得注意的是」「综上所述」「由此可见」）、空泛拔高。
若无明显问题则 verdict 为 "pass"，issues 为 []。"#;

#[derive(Debug, serde::Deserialize)]
struct VerifyIssue {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    excerpt: String,
    #[serde(default)]
    reason: String,
}

#[derive(Debug, serde::Deserialize)]
struct VerifyReport {
    #[serde(default = "default_verdict")]
    verdict: String,
    #[serde(default)]
    issues: Vec<VerifyIssue>,
    #[serde(default)]
    summary: String,
}

fn default_verdict() -> String {
    "pass".into()
}

fn parse_verify_report(raw: &str) -> Result<VerifyReport, serde_json::Error> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(str::trim)
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    serde_json::from_str::<VerifyReport>(stripped)
}

struct OrchestratorSvc {
    pg: Arc<PostgresStore>,
    nats: Arc<NatsBus>,
    router: Arc<ModelRouter>,
    authority: Arc<ApprovalAuthority>,
    seaweed: Option<Arc<SeaweedFsStore>>,
    wechat: Option<Arc<WeChatDraftPublisher>>,
    ingestor_url: String,
    tx: broadcast::Sender<AgUiEventFrame>,
    seq: AtomicU64,
}

impl OrchestratorSvc {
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

        let mut run = WorkflowRun {
            id: run_id,
            tenant_id,
            topic_id,
            objective: req.objective.clone(),
            status: "planned".into(),
            budget,
            usage: BudgetUsage::default(),
            evidence_bundle: None,
            article: None,
            error: None,
            created_at: now,
            updated_at: now,
        };
        self.pg.upsert_run(&run).await.map_err(|e| Status::internal(e.to_string()))?;

        let handle = Arc::new(OrchestratorHandle {
            pg: self.pg.clone(),
            nats: self.nats.clone(),
            router: self.router.clone(),
            ingestor_url: self.ingestor_url.clone(),
            tx: self.tx.clone(),
            seq: Arc::new(AtomicU64::new(self.seq.fetch_add(10000, Ordering::Relaxed))),
        });
        let query = req.query.clone();
        let max_sources = req.max_sources.clamp(1, 12);
        let traceparent = req.traceparent.clone();
        tokio::spawn(async move {
            let branch_id = Uuid::now_v7();
            if let Err(err) = execute_pipeline(&handle, &mut run, branch_id, &query, max_sources, &traceparent).await {
                run.status = "failed".into();
                run.error = Some(err.clone());
                run.updated_at = Utc::now();
                let _ = handle.pg.upsert_run(&run).await;
                let _ = handle.emit_frame(run.id, "RUN_ERROR", "pipeline", &err, serde_json::json!({})).await;
            }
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
            objective: format!("{}（分叉：{}）", source.objective, feedback),
            status: "drafting".into(),
            budget: source.budget,
            usage: BudgetUsage::default(),
            evidence_bundle: Some(bundle.clone()),
            article: None,
            error: None,
            created_at: now,
            updated_at: now,
        };
        self.pg.upsert_run(&forked).await.map_err(|e| Status::internal(e.to_string()))?;

        let handle = Arc::new(OrchestratorHandle {
            pg: self.pg.clone(),
            nats: self.nats.clone(),
            router: self.router.clone(),
            ingestor_url: self.ingestor_url.clone(),
            tx: self.tx.clone(),
            seq: Arc::new(AtomicU64::new(self.seq.fetch_add(10000, Ordering::Relaxed))),
        });

        let forked_topic_id = forked.topic_id.to_string();
        tokio::spawn(async move {
            let _ = handle.emit_frame(run_id, "RUN_STARTED", "fork", "已零成本复用冻结证据包，开始流式分叉重写…", serde_json::json!({ "source_run_id": source_id })).await;
            let _ = record_checkpoint(
                &handle, &forked, branch_id, parent_cp, "fork_from_bundle",
                format!("复用冻结证据包 {}（{} 条）", &bundle.bundle_sha256[..12], bundle.items.len()),
                0, 0, 0, 0.0, 0,
            ).await;
            if let Err(err) = draft_and_audit(&handle, &mut forked, branch_id, Some(parent_cp).flatten(), &bundle, Some(&feedback)).await {
                forked.status = "failed".into();
                forked.error = Some(err.clone());
                let _ = handle.pg.upsert_run(&forked).await;
                let _ = handle.emit_frame(run_id, "RUN_ERROR", "draft", &err, serde_json::json!({})).await;
            }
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
            let key = format!("{}/covers/{}.png", run.tenant_id, run.id);
            match s3.get_raw_object(&key).await {
                Ok(bytes) if !bytes.is_empty() => {
                    tracing::info!(run_id = %run.id, bytes = bytes.len(), "loaded custom cover from SeaweedFS for WeChat draft");
                    Some(bytes)
                }
                _ => None,
            }
        } else {
            None
        };

        let receipt = wechat
            .push_wechat_draft_with_cover(
                &article.title,
                "云说",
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

struct OrchestratorHandle {
    pg: Arc<PostgresStore>,
    nats: Arc<NatsBus>,
    router: Arc<ModelRouter>,
    ingestor_url: String,
    tx: broadcast::Sender<AgUiEventFrame>,
    seq: Arc<AtomicU64>,
}

impl OrchestratorHandle {
    async fn emit_frame(&self, run_id: Uuid, ev: &str, node: &str, msg: &str, payload: serde_json::Value) -> Result<(), String> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let frame = AgUiEventFrame {
            seq,
            run_id: run_id.to_string(),
            event_type: ev.into(),
            node_id: node.into(),
            message: msg.into(),
            payload_json: payload.to_string(),
            emitted_at_ms: Utc::now().timestamp_millis(),
        };
        let _ = self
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
            .await;
        let _ = self.tx.send(frame);
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
async fn record_checkpoint(
    h: &OrchestratorHandle,
    run: &WorkflowRun,
    branch_id: Uuid,
    parent: Option<Uuid>,
    node_name: &str,
    summary: String,
    input_tokens: i64,
    cached_tokens: i64,
    output_tokens: i64,
    cost_usd: f64,
    latency_ms: i64,
) -> Option<Uuid> {
    let cp = AgentCheckpoint {
        id: Uuid::now_v7(),
        tenant_id: run.tenant_id,
        run_id: run.id,
        branch_id,
        parent_checkpoint_id: parent,
        node_name: node_name.into(),
        idempotency_key: sha256_hex(format!("{}|{}|{}|{}", run.id, branch_id, node_name, Utc::now().timestamp_nanos_opt().unwrap_or(0)).as_bytes()),
        status: "completed".into(),
        summary,
        input_tokens,
        cached_input_tokens: cached_tokens,
        output_tokens,
        cost_usd,
        latency_ms,
        created_at: Utc::now(),
    };
    let id = cp.id;
    if let Err(e) = h.pg.insert_checkpoint(&cp).await {
        tracing::warn!(error = %e, "failed inserting checkpoint");
        return None;
    }
    Some(id)
}

async fn execute_pipeline(
    h: &OrchestratorHandle,
    run: &mut WorkflowRun,
    branch_id: Uuid,
    query: &str,
    max_sources: u32,
    traceparent: &str,
) -> Result<(), String> {
    h.emit_frame(run.id, "RUN_STARTED", "plan", &format!("启动分布式研究任务：{query}"), serde_json::json!({ "topic_id": run.topic_id })).await?;

    // 1. REAL 4D Budget check & gRPC call to intel-ingestor
    run.usage.enforce(&run.budget).map_err(|e| e.to_string())?;
    run.usage.turns_used += 1;
    run.usage.tool_calls_used += 1;
    run.status = "collecting".into();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;

    let t0 = Instant::now();
    let mut ing_client = IngestionServiceClient::connect(h.ingestor_url.clone())
        .await
        .map_err(|e| format!("连接 intel-ingestor gRPC 失败：{e}"))?;
    let ing_resp = ing_client
        .search_and_ingest(SearchAndIngestRequest {
            tenant_id: run.tenant_id.to_string(),
            topic_id: run.topic_id.to_string(),
            query: query.into(),
            max_sources,
            traceparent: traceparent.into(),
        })
        .await
        .map_err(|e| format!("ingestor SearchAndIngest 失败：{e}"))?
        .into_inner();

    let cp_collect = record_checkpoint(
        h, run, branch_id, None, "collect",
        format!("gRPC 归档 {} 个 SeaweedFS Zstd 快照（去重 {}）", ing_resp.snapshots.len(), ing_resp.duplicate_count),
        0, 0, 0, 0.0, t0.elapsed().as_millis() as i64,
    ).await;
    h.emit_frame(run.id, "STEP_FINISHED", "collect", &format!("已落盘 {} 个 Bronze 快照并写入 PG18 Outbox", ing_resp.snapshots.len()), serde_json::json!({ "snapshots": ing_resp.snapshots.len() })).await?;

    // 2. Wait for async intel-decomposer (consuming NATS JetStream STREAM_RAW) to persist verified claims into PG18
    run.status = "decomposing".into();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;
    let t1 = Instant::now();
    h.emit_frame(run.id, "STEP_STARTED", "decompose", "等待 intel-decomposer 消费 JetStream 并回查原文入库 PG18…", serde_json::json!({})).await?;

    let target_docs = ing_resp.snapshots.len().saturating_sub(ing_resp.duplicate_count as usize).max(1) as i64;
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut verified_claims = Vec::new();
    while Instant::now() < deadline {
        let doc_cnt = h.pg.count_documents_for_topic(run.tenant_id, run.topic_id).await.unwrap_or(0);
        verified_claims = h.pg.list_verified_claims_for_topic(run.tenant_id, run.topic_id, 20).await.unwrap_or_default();
        if doc_cnt >= target_docs && !verified_claims.is_empty() {
            break;
        }
        if !verified_claims.is_empty() && t1.elapsed() >= Duration::from_secs(12) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
    }

    if verified_claims.is_empty() {
        return Err("等待 intel-decomposer 超时：PG18 未产生任何通过逐字回查的核验断言（请确认 intel-decomposer 与 NATS 正常运行）".into());
    }

    let cp_dec = record_checkpoint(
        h, run, branch_id, cp_collect, "decompose_and_verify",
        format!("从 PG18 回收 {} 条已通过原文逐字回查的核验断言", verified_claims.len()),
        0, 0, 0, 0.0, t1.elapsed().as_millis() as i64,
    ).await;
    h.emit_frame(run.id, "STEP_FINISHED", "decompose", &format!("回收 {} 条真核验断言", verified_claims.len()), serde_json::json!({ "verified_claims": verified_claims.len() })).await?;

    // 3. Freeze REAL verified claims from PG18
    run.status = "freezing".into();
    let items: Vec<NumberedEvidence> = verified_claims
        .into_iter()
        .enumerate()
        .map(|(i, (claim_id, title, url, tier, quote))| NumberedEvidence {
            ref_code: format!("E{}", i + 1),
            claim_id,
            source_title: title,
            canonical_url: url,
            authority_tier: SourceAuthorityTier::from_u8(tier as u8),
            verbatim_quote: quote,
        })
        .collect();
    let bundle = FrozenEvidenceBundle::freeze(run.id, items);
    run.evidence_bundle = Some(bundle.clone());
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;
    h.emit_frame(run.id, "STATE_DELTA", "freeze", &format!("已冻结 {} 条不可变证据卡（{}…）", bundle.items.len(), &bundle.bundle_sha256[..12]), serde_json::json!({ "count": bundle.items.len() })).await?;

    draft_and_audit(h, run, branch_id, cp_dec, &bundle, None).await
}

async fn draft_and_audit(
    h: &OrchestratorHandle,
    run: &mut WorkflowRun,
    branch_id: Uuid,
    parent_cp: Option<Uuid>,
    bundle: &FrozenEvidenceBundle,
    editorial_feedback: Option<&str>,
) -> Result<(), String> {
    run.usage.enforce(&run.budget).map_err(|e| e.to_string())?;
    run.usage.turns_used += 1;
    run.status = "drafting".into();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;
    let t2 = Instant::now();
    h.emit_frame(run.id, "STEP_STARTED", "draft", "主笔 Agent 正基于冻结证据包流式成稿…", serde_json::json!({})).await?;

    let evidence_text = bundle
        .items
        .iter()
        .map(|e| format!("[{}] {}（{}）：“{}”", e.ref_code, e.source_title, e.authority_tier.label(), e.verbatim_quote))
        .collect::<Vec<_>>()
        .join("\n");
    let prompt = match editorial_feedback {
        Some(fb) => format!("选题：{}\n编辑分叉指示：{fb}\n\n【冻结证据包（仅可引用以下编号）】\n{evidence_text}", run.objective),
        None => format!("选题：{}\n\n【冻结证据包（仅可引用以下编号）】\n{evidence_text}", run.objective),
    };

    let tx_stream = h.tx.clone();
    let seq_arc = h.seq.clone();
    let rid = run.id;
    let cb = move |delta: String| {
        let seq = seq_arc.fetch_add(1, Ordering::Relaxed);
        let _ = tx_stream.send(AgUiEventFrame {
            seq,
            run_id: rid.to_string(),
            event_type: "TEXT_MESSAGE_CONTENT".into(),
            node_id: "draft".into(),
            message: String::new(),
            payload_json: serde_json::json!({ "delta": delta }).to_string(),
            emitted_at_ms: Utc::now().timestamp_millis(),
        });
    };

    let llm_resp = h
        .router
        .complete_stream(
            LlmRequest {
                role: ModelRole::Draft,
                static_system_prefix: WRITER_PREFIX.into(),
                user_prompt: prompt,
                temperature: if editorial_feedback.is_some() { 0.78 } else { 0.65 },
                json_mode: false,
                prefer_pro: true,
            },
            &cb,
        )
        .await
        .map_err(|e| e.to_string())?;
    tracing::info!(
        provider_id = %llm_resp.provider_id,
        model = %llm_resp.model,
        latency_ms = llm_resp.latency_ms,
        used_fallback = llm_resp.used_fallback,
        pricing_unknown = llm_resp.pricing_unknown,
        "orchestrator drafted article via model router"
    );

    run.usage.input_tokens += llm_resp.input_tokens;
    run.usage.cached_input_tokens += llm_resp.cached_input_tokens;
    run.usage.output_tokens += llm_resp.output_tokens;
    run.usage.cost_usd += llm_resp.cost_usd;

    let audit = audit_article_citations(&llm_resp.content, bundle);
    let title = llm_resp
        .content
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim_start_matches('#').trim().to_string())
        .unwrap_or_else(|| "未命名文章".into());
    let article = ArticleDraft {
        id: Uuid::now_v7(),
        run_id: run.id,
        topic_id: run.topic_id,
        title,
        markdown: llm_resp.content.clone(),
        article_sha256: sha256_hex(llm_resp.content.as_bytes()),
        valid_citations: audit.valid_refs.clone(),
        invalid_citations: audit.invalid_refs.clone(),
        citation_coverage: audit.coverage,
        created_at: Utc::now(),
    };
    run.article = Some(article.clone());
    let model_tag = format!(
        "{}/{}{}{}",
        llm_resp.provider_id,
        llm_resp.model,
        if llm_resp.used_fallback { " [fallback]" } else { "" },
        if llm_resp.pricing_unknown { " [未定价]" } else { "" },
    );
    let cp_draft = record_checkpoint(
        h, run, branch_id, parent_cp, "draft_and_review",
        format!(
            "成稿 {} 字，合法引用 {}，虚构引用 {} · 模型 {}",
            article.markdown.chars().count(),
            audit.valid_refs.len(),
            audit.invalid_refs.len(),
            model_tag
        ),
        llm_resp.input_tokens as i64, llm_resp.cached_input_tokens as i64, llm_resp.output_tokens as i64, llm_resp.cost_usd, t2.elapsed().as_millis() as i64,
    ).await;

    // Advisory semantic verification & anti-AI-tone review via ModelRole::Verify.
    // Non-destructive: records findings in `verify_and_review` checkpoint right before human Ed25519 approval.
    if h.router.has_ready_provider(ModelRole::Verify).await {
        let t_v = Instant::now();
        let _ = h
            .emit_frame(
                run.id,
                "STEP_STARTED",
                "approval",
                "审校 Agent（verify 角色）正执行事实边界与去 AI 味复核…",
                serde_json::json!({}),
            )
            .await;
        let review_prompt = format!(
            "【冻结证据包】\n{evidence_text}\n\n【待审稿件】\n{}",
            article.markdown
        );
        match h
            .router
            .complete(LlmRequest {
                role: ModelRole::Verify,
                static_system_prefix: REVIEWER_PREFIX.into(),
                user_prompt: review_prompt,
                temperature: 0.1,
                json_mode: true,
                prefer_pro: true,
            })
            .await
        {
            Ok(v_resp) => {
                run.usage.input_tokens += v_resp.input_tokens;
                run.usage.cached_input_tokens += v_resp.cached_input_tokens;
                run.usage.output_tokens += v_resp.output_tokens;
                run.usage.cost_usd += v_resp.cost_usd;

                let v_model_tag = format!(
                    "{}/{}{}{}",
                    v_resp.provider_id,
                    v_resp.model,
                    if v_resp.used_fallback { " [fallback]" } else { "" },
                    if v_resp.pricing_unknown { " [未定价]" } else { "" },
                );
                let summary_text = match parse_verify_report(&v_resp.content) {
                    Ok(rep) => {
                        let status_label = if rep.verdict.eq_ignore_ascii_case("pass") { "通过" } else { "建议修订" };
                        let top_issue = rep
                            .issues
                            .first()
                            .map(|i| format!(" · 首项[{}] {}", i.r#type, i.reason.chars().take(36).collect::<String>()))
                            .unwrap_or_default();
                        let note = if rep.summary.trim().is_empty() {
                            format!("发现 {} 项提示", rep.issues.len())
                        } else {
                            rep.summary.trim().to_string()
                        };
                        let _ = h
                            .pg
                            .append_audit_chain(
                                run.tenant_id,
                                "verify-agent",
                                "verify_review_completed",
                                article.id,
                                serde_json::json!({
                                    "verdict": rep.verdict,
                                    "issue_count": rep.issues.len(),
                                    "summary": note,
                                    "issues": rep.issues.iter().take(6).map(|i| serde_json::json!({
                                        "type": i.r#type,
                                        "excerpt": i.excerpt,
                                        "reason": i.reason,
                                    })).collect::<Vec<_>>(),
                                    "provider_id": v_resp.provider_id,
                                    "model": v_resp.model,
                                    "latency_ms": v_resp.latency_ms,
                                    "used_fallback": v_resp.used_fallback,
                                }),
                            )
                            .await;
                        format!(
                            "复核{status_label}（{} 项提示）：{note}{top_issue} · 模型 {v_model_tag}",
                            rep.issues.len()
                        )
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "verify agent returned non-JSON report");
                        format!("审校输出解析失败（未阻断人工审批）· 模型 {v_model_tag}")
                    }
                };
                tracing::info!(
                    provider_id = %v_resp.provider_id,
                    model = %v_resp.model,
                    latency_ms = v_resp.latency_ms,
                    used_fallback = v_resp.used_fallback,
                    "orchestrator verified article via model router"
                );
                let _ = record_checkpoint(
                    h,
                    run,
                    branch_id,
                    cp_draft,
                    "verify_and_review",
                    summary_text,
                    v_resp.input_tokens as i64,
                    v_resp.cached_input_tokens as i64,
                    v_resp.output_tokens as i64,
                    v_resp.cost_usd,
                    t_v.elapsed().as_millis() as i64,
                )
                .await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "verify agent failed; leaving draft ready for human approval");
                let _ = record_checkpoint(
                    h,
                    run,
                    branch_id,
                    cp_draft,
                    "verify_and_review",
                    format!("审校跳过（上游异常：{e}）"),
                    0,
                    0,
                    0,
                    0.0,
                    t_v.elapsed().as_millis() as i64,
                )
                .await;
            }
        }
    }

    run.status = "awaiting_human_approval".into();
    run.updated_at = Utc::now();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;
    h.emit_frame(run.id, "approval_required", "approval", "文章就绪并锁定 SHA-256，等待人工审批签发 Ed25519 令牌", serde_json::json!({
        "article_id": article.id,
        "article_sha256": article.article_sha256,
        "citation_coverage": article.citation_coverage,
    })).await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    obs_telemetry::init_json_tracing("intel-orchestrator");
    let pg = Arc::new(PostgresStore::connect_from_env().await?);
    let nats = Arc::new(NatsBus::connect_from_env().await?);
    let router = Arc::new(ModelRouter::from_env());
    router.spawn_hot_reload_watcher((*nats).clone());
    let authority = Arc::new(ApprovalAuthority::from_env_or_file(Path::new(".secrets/ed25519.key"))?);
    let seaweed = SeaweedFsStore::from_env().ok().map(Arc::new);
    let wechat = match WeChatDraftPublisher::from_env(authority.clone()) {
        Ok(w) => {
            tracing::info!("WeChat draft-only adapter enabled");
            Some(Arc::new(w))
        }
        Err(e) => {
            tracing::warn!(reason = %e, "WeChat draft-only adapter disabled (approval push will fail honestly until configured)");
            None
        }
    };
    let ingestor_url = std::env::var("INGESTOR_GRPC_URL").unwrap_or_else(|_| "http://127.0.0.1:50051".into());
    let (tx, _) = broadcast::channel(2048);

    let addr: SocketAddr = std::env::var("ORCHESTRATOR_BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:50052".into())
        .parse()?;
    tracing::info!(%addr, %ingestor_url, "intel-orchestrator gRPC server starting");
    Server::builder()
        .add_service(OrchestratorServiceServer::new(OrchestratorSvc {
            pg,
            nats,
            router,
            authority,
            seaweed,
            wechat,
            ingestor_url,
            tx,
            seq: AtomicU64::new(1),
        }))
        .serve(addr)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_verify_report_with_and_without_markdown_fences() {
        let fenced = "```json\n{\"verdict\":\"revise\",\"issues\":[{\"type\":\"ai_tone\",\"excerpt\":\"值得注意的是\",\"reason\":\"改为直接陈述\"}],\"summary\":\"1处AI腔\"}\n```";
        let r = parse_verify_report(fenced).expect("parse fenced json");
        assert_eq!(r.verdict, "revise");
        assert_eq!(r.issues.len(), 1);
        assert_eq!(r.issues[0].r#type, "ai_tone");

        let plain = r#"{"verdict":"pass","issues":[],"summary":"事实有据，行文克制"}"#;
        let r2 = parse_verify_report(plain).expect("parse plain json");
        assert_eq!(r2.verdict, "pass");
        assert!(r2.issues.is_empty());

        assert!(parse_verify_report("not valid json").is_err());
    }
}
