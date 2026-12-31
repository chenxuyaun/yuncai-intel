use crate::state::GatewayState;
use chrono::Utc;
use contracts_proto::intel::v1::{
    orchestrator_service_client::OrchestratorServiceClient, BudgetPolicy as ProtoBudget,
    ForkFromBundleRequest, StartWorkflowRequest,
};
use domain_core::{
    audit_article_citations, insert_markdown_image_after_section, parse_verify_report,
    AgentCheckpoint, ArticleDraft, WORKFLOW_KIND_IMAGE_BATCH, WORKFLOW_KIND_INTEL_ARTICLE,
    WORKFLOW_KIND_XHS_CARD,
};
use ports::{ImageGenPort, ImageGenRequest, KnowledgeStorePort, LlmPort, LlmRequest, ModelRole};
use shared_kernel::{default_tenant_id, sha256_hex};
use uuid::Uuid;

/// Hard security deny-list: AI / MCP tools must never self-approve or publish to WeChat.
pub fn is_forbidden_tool(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    ["approve", "approval", "push", "wechat", "publish", "freepublish", "sign"]
        .iter()
        .any(|kw| lower.contains(kw))
}

pub fn safe_tool_catalog_json() -> serde_json::Value {
    let mut base = serde_json::json!([
        {
            "name": "intel_command_overview",
            "description": "读取 PG18 实时态势、任务列表、实体指标与审计链（只读）",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "intel_start_article",
            "description": "发起新的情报文章流水线（采集→核验→成稿→审校，止于待人工签发）",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "选题标题" },
                    "max_sources": { "type": "integer", "description": "可选采集来源数 (1-20)" }
                },
                "required": ["title"]
            }
        },
        {
            "name": "intel_start_image_batch",
            "description": "发起独立生图工作流（扩写提示词→生图→存入 SeaweedFS）",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "画面主题" },
                    "count": { "type": "integer", "description": "张数 (1-8)" },
                    "size": { "type": "string", "description": "尺寸，如 1024x576 / 1024x1024 / 900x383" },
                    "style_hint": { "type": "string" },
                    "expand_prompt": { "type": "boolean" }
                },
                "required": ["prompt"]
            }
        },
        {
            "name": "intel_start_xhs_card",
            "description": "发起小红书图文套图工作流（文案策划+标签+3:4 竖版套图生成归档）；传入 source_run_id 可直接基于定稿长文一鱼多吃拆成套图",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "topic": { "type": "string", "description": "笔记主题" },
                    "source_run_id": { "type": "string", "description": "可选：来源公众号文章的 run_id，传入后自动复用定稿全文提炼卡片" },
                    "count": { "type": "integer", "description": "卡片张数 (1-8，默认 3)" },
                    "size": { "type": "string", "description": "默认 864x1152" },
                    "style_hint": { "type": "string" }
                },
                "required": ["topic"]
            }
        },
        {
            "name": "intel_fork_run",
            "description": "基于当前/指定任务的冻结证据包，零采集成本按新角度分叉重写",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "editorial_feedback": { "type": "string", "description": "新角度或改写要求" }
                },
                "required": ["editorial_feedback"]
            }
        },
        {
            "name": "intel_revise_article",
            "description": "按最新审校问题或补充要求自动修订正文、重算 SHA-256 并再次 verify 复核",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "extra_note": { "type": "string" }
                }
            }
        },
        {
            "name": "intel_generate_cover",
            "description": "为当前/指定文章生成封面图并存入 SeaweedFS（不推送微信）",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "prompt": { "type": "string" },
                    "size": { "type": "string" }
                }
            }
        },
        {
            "name": "intel_generate_illustration",
            "description": "生成正文配图并插入指定 ## 小节后（0 为第 1 个 ## 小节，留空插入末尾）",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "prompt": { "type": "string" },
                    "alt": { "type": "string" },
                    "size": { "type": "string" },
                    "insert_after_section": { "type": "integer" }
                }
            }
        },
        {
            "name": "intel_retry_run",
            "description": "重试状态为 interrupted 或 failed 的任务",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" }
                }
            }
        },
        {
            "name": "intel_cancel_run",
            "description": "停止正在运行中的任务，并尽量保留已完成阶段（如参考资料、初稿或已生成图片）",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" }
                }
            }
        }
    ]);
    if let Some(arr) = base.as_array_mut() {
        arr.extend(crate::actions_ext::ext_tool_catalog_json());
    }
    base
}

fn detect_image_ct(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/png"
    }
}

fn resolve_target_run_id(args: &serde_json::Value, default_run_id: Option<Uuid>) -> Result<Uuid, String> {
    if let Some(raw) = args.get("run_id").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
        return Uuid::parse_str(raw.trim()).map_err(|e| format!("run_id 无效：{e}"));
    }
    default_run_id.ok_or_else(|| "缺少 run_id，且当前未选中任何任务".into())
}

pub async fn execute_safe_tool(
    st: &GatewayState,
    actor: &str,
    name: &str,
    args: &serde_json::Value,
    default_run_id: Option<Uuid>,
) -> Result<serde_json::Value, String> {
    if is_forbidden_tool(name) {
        return Err(format!("安全策略拒绝：工具 `{name}` 涉及审批或发布权限，必须由人工亲手点击执行"));
    }
    match name {
        "intel_command_overview" => st
            .pg
            .fetch_full_dashboard_overview(default_tenant_id())
            .await
            .map_err(|e| e.to_string()),
        "intel_start_article" => {
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("缺少 title")?;
            let policy = st.router.policy().await;
            let cap = policy.max_sources_limit.clamp(1, 20);
            let max_sources = args
                .get("max_sources")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32)
                .unwrap_or(policy.default_max_sources)
                .clamp(1, cap);
            let mut client = OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone())
                .await
                .map_err(|e| format!("连接 orchestrator 失败：{e}"))?;
            let resp = client
                .start_workflow(StartWorkflowRequest {
                    tenant_id: default_tenant_id().to_string(),
                    topic_title: title.into(),
                    query: title.into(),
                    objective: title.into(),
                    max_sources,
                    budget: Some(ProtoBudget {
                        max_turns: policy.default_budget_max_turns,
                        max_tool_calls: policy.default_budget_max_tool_calls,
                        max_total_tokens: policy.default_budget_max_tokens,
                        max_cost_usd: policy.default_budget_max_cost_usd,
                    }),
                    idempotency_key: Uuid::now_v7().to_string(),
                    traceparent: obs_telemetry::new_traceparent(),
                    workflow_kind: WORKFLOW_KIND_INTEL_ARTICLE.into(),
                    input_json: String::new(),
                })
                .await
                .map_err(|e| e.message().to_string())?
                .into_inner();
            let _ = st
                .pg
                .append_audit_chain(
                    default_tenant_id(),
                    actor,
                    "agent_tool_start_article",
                    Uuid::parse_str(&resp.run_id).unwrap_or_else(|_| Uuid::now_v7()),
                    serde_json::json!({ "title": title, "max_sources": max_sources }),
                )
                .await;
            Ok(serde_json::json!({
                "run_id": resp.run_id,
                "workflow_kind": WORKFLOW_KIND_INTEL_ARTICLE,
                "status": resp.status,
                "summary": format!("已启动情报文章任务《{title}》")
            }))
        }
        "intel_start_image_batch" => {
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("缺少 prompt")?;
            let policy = st.router.policy().await;
            let count = args
                .get("count")
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .clamp(1, policy.image_max_batch.clamp(1, 8) as u64) as u32;
            let size = args.get("size").and_then(|v| v.as_str()).unwrap_or("1024x576");
            let style_hint = args.get("style_hint").and_then(|v| v.as_str());
            let expand_prompt = args.get("expand_prompt").and_then(|v| v.as_bool()).unwrap_or(true);
            let input_val = serde_json::json!({
                "prompt": prompt,
                "count": count,
                "size": size,
                "style_hint": style_hint,
                "expand_prompt": expand_prompt,
            });
            let mut client = OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone())
                .await
                .map_err(|e| format!("连接 orchestrator 失败：{e}"))?;
            let resp = client
                .start_workflow(StartWorkflowRequest {
                    tenant_id: default_tenant_id().to_string(),
                    topic_title: prompt.into(),
                    query: prompt.into(),
                    objective: prompt.into(),
                    max_sources: 1,
                    budget: Some(ProtoBudget {
                        max_turns: policy.default_budget_max_turns,
                        max_tool_calls: policy.default_budget_max_tool_calls,
                        max_total_tokens: policy.default_budget_max_tokens,
                        max_cost_usd: policy.default_budget_max_cost_usd,
                    }),
                    idempotency_key: Uuid::now_v7().to_string(),
                    traceparent: obs_telemetry::new_traceparent(),
                    workflow_kind: WORKFLOW_KIND_IMAGE_BATCH.into(),
                    input_json: input_val.to_string(),
                })
                .await
                .map_err(|e| e.message().to_string())?
                .into_inner();
            let _ = st
                .pg
                .append_audit_chain(
                    default_tenant_id(),
                    actor,
                    "agent_tool_start_image_batch",
                    Uuid::parse_str(&resp.run_id).unwrap_or_else(|_| Uuid::now_v7()),
                    input_val,
                )
                .await;
            Ok(serde_json::json!({
                "run_id": resp.run_id,
                "workflow_kind": WORKFLOW_KIND_IMAGE_BATCH,
                "status": resp.status,
                "summary": format!("已启动独立生图任务（{count} 张 · {size}）")
            }))
        }
        "intel_start_xhs_card" => {
            let topic = args
                .get("topic")
                .or_else(|| args.get("prompt"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("缺少 topic")?;
            let policy = st.router.policy().await;
            let count = args
                .get("count")
                .and_then(|v| v.as_u64())
                .unwrap_or(3)
                .clamp(1, policy.image_max_batch.clamp(1, 8) as u64) as u32;
            let size = args.get("size").and_then(|v| v.as_str()).unwrap_or("864x1152");
            let style_hint = args.get("style_hint").and_then(|v| v.as_str());
            let source_run_id = args
                .get("source_run_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let input_val = serde_json::json!({
                "topic": topic,
                "source_run_id": source_run_id,
                "count": count,
                "size": size,
                "style_hint": style_hint,
            });
            let mut client = OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone())
                .await
                .map_err(|e| format!("连接 orchestrator 失败：{e}"))?;
            let resp = client
                .start_workflow(StartWorkflowRequest {
                    tenant_id: default_tenant_id().to_string(),
                    topic_title: topic.into(),
                    query: topic.into(),
                    objective: topic.into(),
                    max_sources: 1,
                    budget: Some(ProtoBudget {
                        max_turns: policy.default_budget_max_turns,
                        max_tool_calls: policy.default_budget_max_tool_calls,
                        max_total_tokens: policy.default_budget_max_tokens,
                        max_cost_usd: policy.default_budget_max_cost_usd,
                    }),
                    idempotency_key: Uuid::now_v7().to_string(),
                    traceparent: obs_telemetry::new_traceparent(),
                    workflow_kind: WORKFLOW_KIND_XHS_CARD.into(),
                    input_json: input_val.to_string(),
                })
                .await
                .map_err(|e| e.message().to_string())?
                .into_inner();
            let _ = st
                .pg
                .append_audit_chain(
                    default_tenant_id(),
                    actor,
                    "agent_tool_start_xhs_card",
                    Uuid::parse_str(&resp.run_id).unwrap_or_else(|_| Uuid::now_v7()),
                    input_val,
                )
                .await;
            Ok(serde_json::json!({
                "run_id": resp.run_id,
                "workflow_kind": WORKFLOW_KIND_XHS_CARD,
                "status": resp.status,
                "summary": format!("已启动小红书图文套图任务《{topic}》（{count} 张）")
            }))
        }
        "intel_fork_run" => {
            let run_id = resolve_target_run_id(args, default_run_id)?;
            let fb = args
                .get("editorial_feedback")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("缺少 editorial_feedback")?;
            let mut client = OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone())
                .await
                .map_err(|e| format!("连接 orchestrator 失败：{e}"))?;
            let resp = client
                .fork_from_bundle(ForkFromBundleRequest {
                    tenant_id: default_tenant_id().to_string(),
                    source_run_id: run_id.to_string(),
                    editorial_feedback: fb.into(),
                })
                .await
                .map_err(|e| e.message().to_string())?
                .into_inner();
            let _ = st
                .pg
                .append_audit_chain(
                    default_tenant_id(),
                    actor,
                    "agent_tool_fork_run",
                    run_id,
                    serde_json::json!({ "new_run_id": resp.run_id, "editorial_feedback": fb }),
                )
                .await;
            Ok(serde_json::json!({
                "run_id": resp.run_id,
                "status": resp.status,
                "summary": format!("已零采集成本分叉新任务：{fb}")
            }))
        }
        "intel_revise_article" => {
            let run_id = resolve_target_run_id(args, default_run_id)?;
            let extra_note = args
                .get("extra_note")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if !st.router.has_ready_provider(ModelRole::Draft).await {
                return Err("未配置可用主笔模型（draft 角色）".into());
            }
            let mut run = st
                .pg
                .get_run(run_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("任务不存在")?;
            let prev_article = run.article.clone().ok_or("任务尚未生成文章")?;
            let bundle = run.evidence_bundle.clone().ok_or("缺少冻结证据包")?;
            let trace_val = st.pg.fetch_run_trace(default_tenant_id(), run_id).await.ok().flatten();
            let issues_text = trace_val
                .as_ref()
                .and_then(|t| t.get("audits"))
                .and_then(|v| v.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .filter(|a| a.get("action").and_then(|x| x.as_str()) == Some("verify_review_completed"))
                        .max_by_key(|a| a.get("seq_id").and_then(|x| x.as_i64()).unwrap_or(0))
                })
                .and_then(|a| a.pointer("/payload/issues"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .enumerate()
                        .map(|(i, it)| {
                            format!(
                                "{}. [{}] 原文：「{}」→ 建议：{}",
                                i + 1,
                                it.get("type").and_then(|x| x.as_str()).unwrap_or("style"),
                                it.get("excerpt").and_then(|x| x.as_str()).unwrap_or(""),
                                it.get("reason").and_then(|x| x.as_str()).unwrap_or("")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            if issues_text.is_empty() && extra_note.is_none() {
                return Err("当前无待修订审校意见，且未提供 extra_note".into());
            }
            let evidence_text = bundle
                .items
                .iter()
                .map(|e| format!("[{}] {}（{}）：“{}”", e.ref_code, e.source_title, e.authority_tier.label(), e.verbatim_quote))
                .collect::<Vec<_>>()
                .join("\n");
            let mut parts = vec![
                format!("【冻结证据包】\n{evidence_text}"),
                format!("【上一版稿件】\n{}", prev_article.markdown),
            ];
            if !issues_text.is_empty() {
                parts.push(format!("【审校问题清单】\n{issues_text}"));
            }
            if let Some(n) = extra_note {
                parts.push(format!("【编辑补充要求】\n{n}"));
            }
            let policy = st.router.policy().await;
            let draft_resp = st
                .router
                .complete(LlmRequest {
                    role: ModelRole::Draft,
                    static_system_prefix: policy.reviser_prompt.clone(),
                    user_prompt: parts.join("\n\n"),
                    temperature: policy.reviser_temperature,
                    json_mode: false,
                    prefer_pro: true,
                })
                .await
                .map_err(|e| e.to_string())?;
            let revised_md = draft_resp.content.trim().to_string();
            if revised_md.chars().count() < 120 {
                return Err("修订结果过短，已保留原稿".into());
            }
            let title = revised_md
                .lines()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim_start_matches('#').trim().to_string())
                .unwrap_or_else(|| prev_article.title.clone());
            let audit = audit_article_citations(&revised_md, &bundle);
            let new_hash = sha256_hex(revised_md.as_bytes());
            let _ = st
                .pg
                .push_article_revision(
                    run.tenant_id,
                    run.id,
                    &prev_article.title,
                    &prev_article.markdown,
                    &prev_article.article_sha256,
                    "对话指令改稿",
                )
                .await;
            run.article = Some(ArticleDraft {
                id: prev_article.id,
                run_id: run.id,
                topic_id: run.topic_id,
                title,
                markdown: revised_md.clone(),
                article_sha256: new_hash.clone(),
                valid_citations: audit.valid_refs,
                invalid_citations: audit.invalid_refs,
                citation_coverage: audit.coverage,
                created_at: Utc::now(),
            });
            run.status = "awaiting_human_approval".into();
            run.updated_at = Utc::now();
            st.pg.upsert_run(&run).await.map_err(|e| e.to_string())?;
            let _ = st
                .pg
                .append_audit_chain(
                    run.tenant_id,
                    actor,
                    "article_revised_from_verify",
                    prev_article.id,
                    serde_json::json!({ "prev_article_sha256": prev_article.article_sha256, "new_article_sha256": new_hash }),
                )
                .await;
            let mut verdict = "skipped".to_string();
            if st.router.has_ready_provider(ModelRole::Verify).await
                && let Ok(v_resp) = st
                    .router
                    .complete(LlmRequest {
                        role: ModelRole::Verify,
                        static_system_prefix: policy.reviewer_prompt,
                        user_prompt: format!("【冻结证据包】\n{evidence_text}\n\n【待审稿件】\n{revised_md}"),
                        temperature: policy.reviewer_temperature,
                        json_mode: true,
                        prefer_pro: true,
                    })
                    .await
                && let Ok(rep) = parse_verify_report(&v_resp.content)
            {
                verdict = format!("{}（{} 项）", rep.verdict, rep.issues.len());
                let _ = st
                    .pg
                    .append_audit_chain(
                        run.tenant_id,
                        "verify-agent",
                        "verify_review_completed",
                        prev_article.id,
                        serde_json::json!({
                            "verdict": rep.verdict,
                            "issue_count": rep.issues.len(),
                            "summary": rep.summary,
                            "issues": rep.issues.iter().take(6).map(|i| serde_json::json!({
                                "type": i.issue_type,
                                "excerpt": i.excerpt,
                                "reason": i.reason,
                            })).collect::<Vec<_>>(),
                            "provider_id": v_resp.provider_id,
                            "model": v_resp.model,
                        }),
                    )
                    .await;
                let _ = st
                    .pg
                    .insert_checkpoint(&AgentCheckpoint {
                        id: Uuid::now_v7(),
                        tenant_id: run.tenant_id,
                        run_id: run.id,
                        branch_id: run.topic_id,
                        parent_checkpoint_id: None,
                        node_name: "verify_and_review".into(),
                        idempotency_key: format!("agent-verify-{}-{}", run.id, Uuid::now_v7()),
                        status: "completed".into(),
                        summary: format!("复核{verdict}：{}", rep.summary),
                        input_tokens: v_resp.input_tokens as i64,
                        cached_input_tokens: v_resp.cached_input_tokens as i64,
                        output_tokens: v_resp.output_tokens as i64,
                        cost_usd: v_resp.cost_usd,
                        latency_ms: v_resp.latency_ms as i64,
                        created_at: Utc::now(),
                    })
                    .await;
            }
            Ok(serde_json::json!({
                "run_id": run_id,
                "new_sha256": new_hash,
                "verify": verdict,
                "summary": format!("已修订并重算哈希（旧审批失效），复核结果：{verdict}")
            }))
        }
        "intel_generate_cover" => {
            let run_id = resolve_target_run_id(args, default_run_id)?;
            if !st.router.has_ready_provider(ModelRole::Image).await {
                return Err("未配置可用生图服务（image 角色）".into());
            }
            let seaweed = st.seaweed.as_ref().ok_or("未配置 SEAWEEDFS_S3_URL")?;
            let run = st
                .pg
                .get_run(run_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("任务不存在")?;
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| {
                    let t = run.article.as_ref().map(|a| a.title.as_str()).unwrap_or(&run.objective);
                    format!("极简瑞士工程美学插画封面，无任何文字，主题：{t}，浅灰白与靛蓝青绿点缀")
                });
            let size = args.get("size").and_then(|v| v.as_str()).unwrap_or("1280x544");
            let img = st
                .router
                .generate(ImageGenRequest {
                    prompt,
                    size: size.into(),
                    style_hint: None,
                })
                .await
                .map_err(|e| e.to_string())?;
            let ct = detect_image_ct(&img.bytes);
            let key = format!("{}/covers/{run_id}", run.tenant_id);
            let s3_uri = seaweed.put_raw_object(&key, ct, &img.bytes).await.map_err(|e| e.to_string())?;
            let _ = st
                .pg
                .append_audit_chain(
                    run.tenant_id,
                    actor,
                    "cover_generated",
                    run.article.as_ref().map(|a| a.id).unwrap_or(run.id),
                    serde_json::json!({ "s3_uri": s3_uri, "content_type": ct, "bytes": img.bytes.len(), "via": "agent_tool" }),
                )
                .await;
            Ok(serde_json::json!({
                "run_id": run_id,
                "preview_url": format!("/api/v1/runs/{run_id}/cover"),
                "content_type": ct,
                "bytes": img.bytes.len(),
                "summary": format!("已生成封面图并存入 SeaweedFS（{} B · {ct}）", img.bytes.len())
            }))
        }
        "intel_generate_illustration" => {
            let run_id = resolve_target_run_id(args, default_run_id)?;
            if !st.router.has_ready_provider(ModelRole::Image).await {
                return Err("未配置可用生图服务（image 角色）".into());
            }
            let seaweed = st.seaweed.as_ref().ok_or("未配置 SEAWEEDFS_S3_URL")?;
            let mut run = st
                .pg
                .get_run(run_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("任务不存在")?;
            let title = run.article.as_ref().map(|a| a.title.as_str()).unwrap_or(&run.objective).to_string();
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| format!("极简扁平概念配图，无文字水印，主题「{title}」，白底蓝青线条"));
            let alt = args.get("alt").and_then(|v| v.as_str()).unwrap_or("正文配图");
            let size = args.get("size").and_then(|v| v.as_str()).unwrap_or("1024x576");
            let section_idx = args.get("insert_after_section").and_then(|v| v.as_u64()).map(|n| n as usize);
            let img = st
                .router
                .generate(ImageGenRequest {
                    prompt,
                    size: size.into(),
                    style_hint: None,
                })
                .await
                .map_err(|e| e.to_string())?;
            let ct = detect_image_ct(&img.bytes);
            let image_id = Uuid::now_v7();
            let key = format!("{}/illustrations/{run_id}/{image_id}", run.tenant_id);
            seaweed.put_raw_object(&key, ct, &img.bytes).await.map_err(|e| e.to_string())?;
            let policy = st.router.policy().await;
            let base_url = policy.public_base_url.unwrap_or_else(|| {
                let bind = std::env::var("GATEWAY_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8088".into());
                format!("http://{bind}")
            });
            let url = format!("{base_url}/api/v1/runs/{run_id}/illustrations/{image_id}");
            if let Some(prev_art) = run.article.clone() {
                let _ = st
                    .pg
                    .push_article_revision(
                        run.tenant_id,
                        run.id,
                        &prev_art.title,
                        &prev_art.markdown,
                        &prev_art.article_sha256,
                        "对话插入配图",
                    )
                    .await;
            }
            if let Some(article) = run.article.as_mut() {
                article.markdown = insert_markdown_image_after_section(&article.markdown, section_idx, &format!("![{alt}]({url})"));
                article.article_sha256 = sha256_hex(article.markdown.as_bytes());
                run.status = "awaiting_human_approval".into();
                run.updated_at = Utc::now();
                st.pg.upsert_run(&run).await.map_err(|e| e.to_string())?;
            }
            let _ = st
                .pg
                .append_audit_chain(
                    run.tenant_id,
                    actor,
                    "illustration_generated",
                    run.article.as_ref().map(|a| a.id).unwrap_or(run.id),
                    serde_json::json!({ "image_id": image_id, "bytes": img.bytes.len(), "insert_after_section": section_idx, "via": "agent_tool" }),
                )
                .await;
            Ok(serde_json::json!({
                "run_id": run_id,
                "image_id": image_id,
                "preview_url": format!("/api/v1/runs/{run_id}/illustrations/{image_id}"),
                "summary": format!("已生成配图并插入正文（{} B · {ct}）", img.bytes.len())
            }))
        }
        "intel_retry_run" => {
            let run_id = resolve_target_run_id(args, default_run_id)?;
            let run = st
                .pg
                .get_run(run_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("任务不存在")?;
            if !matches!(run.status.as_str(), "interrupted" | "failed") {
                return Err(format!("仅支持重试 interrupted/failed 任务，当前：{}", run.status));
            }
            let mut client = OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone())
                .await
                .map_err(|e| format!("连接 orchestrator 失败：{e}"))?;
            let new_id = if run.evidence_bundle.is_some() {
                client
                    .fork_from_bundle(ForkFromBundleRequest {
                        tenant_id: run.tenant_id.to_string(),
                        source_run_id: run.id.to_string(),
                        editorial_feedback: "AI 触发断点恢复重试（复用冻结证据包）".into(),
                    })
                    .await
                    .map_err(|e| e.message().to_string())?
                    .into_inner()
                    .run_id
            } else {
                let (title, query) = st
                    .pg
                    .get_topic_by_id(run.topic_id)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| (run.objective.clone(), run.objective.clone()));
                client
                    .start_workflow(StartWorkflowRequest {
                        tenant_id: run.tenant_id.to_string(),
                        topic_title: title,
                        query,
                        objective: run.objective.clone(),
                        max_sources: 5,
                        budget: Some(ProtoBudget {
                            max_turns: run.budget.max_turns,
                            max_tool_calls: run.budget.max_tool_calls,
                            max_total_tokens: run.budget.max_total_tokens,
                            max_cost_usd: run.budget.max_cost_usd,
                        }),
                        idempotency_key: Uuid::now_v7().to_string(),
                        traceparent: obs_telemetry::new_traceparent(),
                        workflow_kind: run.workflow_kind.clone(),
                        input_json: run.input_json.as_ref().map(|v| v.to_string()).unwrap_or_default(),
                    })
                    .await
                    .map_err(|e| e.message().to_string())?
                    .into_inner()
                    .run_id
            };
            let _ = st
                .pg
                .append_audit_chain(
                    run.tenant_id,
                    actor,
                    "run_retry_triggered",
                    run.id,
                    serde_json::json!({ "new_run_id": new_id, "via": "agent_tool" }),
                )
                .await;
            Ok(serde_json::json!({
                "run_id": new_id,
                "summary": format!("已重试任务，新 run_id：{new_id}")
            }))
        }
        "intel_cancel_run" => {
            let run_id = resolve_target_run_id(args, default_run_id)?;
            let mut run = st
                .pg
                .get_run(run_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("任务不存在")?;
            if !crate::routes_runs::is_active_run_status(&run.status) {
                return Err(format!("当前任务已结束（{}），无需停止", run.status));
            }
            if let Some(nats) = &st.nats {
                let _ = nats
                    .publish_core_json(
                        infra_nats::SUBJECT_RUN_CANCEL,
                        &serde_json::json!({ "run_id": run.id.to_string(), "reason": "assistant_cancel" }),
                    )
                    .await;
            }
            let preserved_article = run.article.is_some();
            if preserved_article {
                run.status = "awaiting_human_approval".into();
                run.error = None;
            } else {
                run.status = "interrupted".into();
                run.error = Some("已按你的要求停止（可随时点「再试一次」或换个要求重来）".into());
            }
            run.updated_at = Utc::now();
            st.pg.upsert_run(&run).await.map_err(|e| e.to_string())?;
            let _ = st
                .pg
                .append_audit_chain(
                    run.tenant_id,
                    actor,
                    "run_cancel_requested",
                    run.id,
                    serde_json::json!({ "final_status": run.status, "via": "agent_tool" }),
                )
                .await;
            Ok(serde_json::json!({
                "run_id": run.id,
                "status": run.status,
                "summary": if preserved_article {
                    "已停止后续步骤并保留当前初稿"
                } else {
                    "已停止当前运行中的任务"
                }
            }))
        }
        other => match crate::actions_ext::execute_ext_tool(st, actor, other, args, default_run_id).await {
            Some(res) => res,
            None => Err(format!("未注册的 MCP 工具：{other}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_tool_guard_blocks_approval_and_publish_actions() {
        assert!(is_forbidden_tool("approve_draft"));
        assert!(is_forbidden_tool("intel_push_wechat"));
        assert!(is_forbidden_tool("freepublish_all"));
        assert!(is_forbidden_tool("sign_ed25519_token"));
        assert!(!is_forbidden_tool("intel_command_overview"));
        assert!(!is_forbidden_tool("intel_generate_cover"));
        assert!(!is_forbidden_tool("intel_generate_illustration"));
        assert!(!is_forbidden_tool("intel_revise_article"));
        assert!(!is_forbidden_tool("intel_start_image_batch"));
        assert!(!is_forbidden_tool("intel_cancel_run"));
        assert!(crate::routes_runs::is_active_run_status("collecting"));
        assert!(crate::routes_runs::is_active_run_status("drafting"));
        assert!(!crate::routes_runs::is_active_run_status("completed"));
        assert!(!crate::routes_runs::is_active_run_status("awaiting_human_approval"));
    }
}
