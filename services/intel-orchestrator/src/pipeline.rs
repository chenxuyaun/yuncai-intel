use chrono::Utc;
use contracts_proto::intel::v1::{
    ingestion_service_client::IngestionServiceClient, AgUiEventFrame, SearchAndIngestRequest,
};
use domain_core::{
    audit_article_citations, parse_verify_report, AgentCheckpoint, ArticleDraft,
    FrozenEvidenceBundle, NumberedEvidence, SourceAuthorityTier, WorkflowRun, REVIEWER_PREFIX,
};
use infra_model_router::ModelRouter;
use infra_nats::NatsBus;
use infra_postgres::PostgresStore;
use infra_seaweedfs::SeaweedFsStore;
use ports::{KnowledgeStorePort, LlmPort, LlmRequest, ModelRole};
use shared_kernel::sha256_hex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use uuid::Uuid;

pub(crate) const WRITER_PREFIX: &str = r#"你是云说情报首席专栏主笔。只能基于【冻结证据包】撰写完整高质量 Markdown 长文：
1. 开篇有画面感与问题钩子，正文拆为 3–4 个 ## 小节（必要时含 Markdown 对比表），结尾克制有力。
2. 凡引用事实、数据或观点必须在句尾标注对应 [E#] 编号。
3. 严禁编造不在冻结证据包中的编号或统计数据；去除「此外」「值得注意的是」「综上所述」「由此可见」等 AI 模板过渡词。"#;

pub(crate) struct OrchestratorHandle {
    pub(crate) pg: Arc<PostgresStore>,
    pub(crate) nats: Arc<NatsBus>,
    pub(crate) router: Arc<ModelRouter>,
    pub(crate) seaweed: Option<Arc<SeaweedFsStore>>,
    pub(crate) ingestor_url: String,
    pub(crate) tx: broadcast::Sender<AgUiEventFrame>,
    pub(crate) seq: Arc<AtomicU64>,
}

impl OrchestratorHandle {
    pub(crate) async fn emit_frame(
        &self,
        run_id: Uuid,
        ev: &str,
        node: &str,
        msg: &str,
        payload: serde_json::Value,
    ) -> Result<(), String> {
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
pub(crate) async fn record_checkpoint(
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
        idempotency_key: sha256_hex(
            format!(
                "{}|{}|{}|{}",
                run.id,
                branch_id,
                node_name,
                Utc::now().timestamp_nanos_opt().unwrap_or(0)
            )
            .as_bytes(),
        ),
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

pub(crate) async fn execute_pipeline(
    h: &OrchestratorHandle,
    run: &mut WorkflowRun,
    branch_id: Uuid,
    query: &str,
    max_sources: u32,
    traceparent: &str,
) -> Result<(), String> {
    h.emit_frame(
        run.id,
        "RUN_STARTED",
        "plan",
        &format!("启动分布式研究任务：{query}"),
        serde_json::json!({ "topic_id": run.topic_id }),
    )
    .await?;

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
        h,
        run,
        branch_id,
        None,
        "collect",
        format!(
            "gRPC 归档 {} 个 SeaweedFS Zstd 快照（去重 {}）",
            ing_resp.snapshots.len(),
            ing_resp.duplicate_count
        ),
        0,
        0,
        0,
        0.0,
        t0.elapsed().as_millis() as i64,
    )
    .await;
    h.emit_frame(
        run.id,
        "STEP_FINISHED",
        "collect",
        &format!("已落盘 {} 个 Bronze 快照并写入 PG18 Outbox", ing_resp.snapshots.len()),
        serde_json::json!({ "snapshots": ing_resp.snapshots.len() }),
    )
    .await?;

    // 2. Wait for async intel-decomposer (consuming NATS JetStream STREAM_RAW) to persist verified claims into PG18
    run.status = "decomposing".into();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;
    let t1 = Instant::now();
    h.emit_frame(
        run.id,
        "STEP_STARTED",
        "decompose",
        "等待 intel-decomposer 消费 JetStream 并回查原文入库 PG18…",
        serde_json::json!({}),
    )
    .await?;

    let target_docs = ing_resp
        .snapshots
        .len()
        .saturating_sub(ing_resp.duplicate_count as usize)
        .max(1) as i64;
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut verified_claims = Vec::new();
    while Instant::now() < deadline {
        let doc_cnt = h.pg.count_documents_for_topic(run.tenant_id, run.topic_id).await.unwrap_or(0);
        verified_claims = h
            .pg
            .list_verified_claims_for_topic(run.tenant_id, run.topic_id, 20)
            .await
            .unwrap_or_default();
        if doc_cnt >= target_docs && !verified_claims.is_empty() {
            break;
        }
        if !verified_claims.is_empty() && t1.elapsed() >= Duration::from_secs(12) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
    }

    if verified_claims.is_empty() {
        return Err(
            "等待 intel-decomposer 超时：PG18 未产生任何通过逐字回查的核验断言（请确认 intel-decomposer 与 NATS 正常运行）"
                .into(),
        );
    }

    let cp_dec = record_checkpoint(
        h,
        run,
        branch_id,
        cp_collect,
        "decompose_and_verify",
        format!("从 PG18 回收 {} 条已通过原文逐字回查的核验断言", verified_claims.len()),
        0,
        0,
        0,
        0.0,
        t1.elapsed().as_millis() as i64,
    )
    .await;
    h.emit_frame(
        run.id,
        "STEP_FINISHED",
        "decompose",
        &format!("回收 {} 条真核验断言", verified_claims.len()),
        serde_json::json!({ "verified_claims": verified_claims.len() }),
    )
    .await?;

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
    h.emit_frame(
        run.id,
        "STATE_DELTA",
        "freeze",
        &format!(
            "已冻结 {} 条不可变证据卡（{}…）",
            bundle.items.len(),
            &bundle.bundle_sha256[..12]
        ),
        serde_json::json!({ "count": bundle.items.len() }),
    )
    .await?;

    draft_and_audit(h, run, branch_id, cp_dec, &bundle, None).await
}

pub(crate) async fn draft_and_audit(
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
    h.emit_frame(
        run.id,
        "STEP_STARTED",
        "draft",
        "主笔 Agent 正基于冻结证据包流式成稿…",
        serde_json::json!({}),
    )
    .await?;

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
        h,
        run,
        branch_id,
        parent_cp,
        "draft_and_review",
        format!(
            "成稿 {} 字，合法引用 {}，虚构引用 {} · 模型 {}",
            article.markdown.chars().count(),
            audit.valid_refs.len(),
            audit.invalid_refs.len(),
            model_tag
        ),
        llm_resp.input_tokens as i64,
        llm_resp.cached_input_tokens as i64,
        llm_resp.output_tokens as i64,
        llm_resp.cost_usd,
        t2.elapsed().as_millis() as i64,
    )
    .await;

    // Advisory semantic verification & anti-AI-tone review via ModelRole::Verify.
    // Non-destructive: records findings in `verify_and_review` checkpoint right before human Ed25519 approval.
    if h.router.has_ready_provider(ModelRole::Verify).await {
        run_verify_review(h, run, branch_id, cp_draft, &article, &evidence_text).await;
    }

    run.status = "awaiting_human_approval".into();
    run.updated_at = Utc::now();
    h.pg.upsert_run(run).await.map_err(|e| e.to_string())?;
    h.emit_frame(
        run.id,
        "approval_required",
        "approval",
        "文章就绪并锁定 SHA-256，等待人工审批签发 Ed25519 令牌",
        serde_json::json!({
            "article_id": article.id,
            "article_sha256": article.article_sha256,
            "citation_coverage": article.citation_coverage,
        }),
    )
    .await?;
    Ok(())
}

async fn run_verify_review(
    h: &OrchestratorHandle,
    run: &mut WorkflowRun,
    branch_id: Uuid,
    cp_draft: Option<Uuid>,
    article: &ArticleDraft,
    evidence_text: &str,
) {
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
    let review_prompt = format!("【冻结证据包】\n{evidence_text}\n\n【待审稿件】\n{}", article.markdown);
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
                        .map(|i| format!(" · 首项[{}] {}", i.issue_type, i.reason.chars().take(36).collect::<String>()))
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
                                    "type": i.issue_type,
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
