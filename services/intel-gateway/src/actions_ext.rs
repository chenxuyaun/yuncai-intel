use crate::settings;
use crate::state::GatewayState;
use crate::redaction;
use chrono::Utc;
use contracts_proto::intel::v1::{
    orchestrator_service_client::OrchestratorServiceClient, HumanApprovalRequest,
};
use domain_core::{audit_article_citations, ArticleDraft};
use infra_model_router::RoleTarget;
use ports::{KnowledgeStorePort, LlmPort, LlmRequest, ModelRole};
use shared_kernel::{default_tenant_id, sha256_hex};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

pub fn ext_tool_catalog_json() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "name": "intel_get_run_trace",
            "description": "读取指定/当前任务的完整运行轨迹、正文、证据包、检查点、产物与审计记录（只读）",
            "inputSchema": { "type": "object", "properties": { "run_id": { "type": "string" } } }
        }),
        serde_json::json!({
            "name": "intel_preview_snapshot",
            "description": "读取并脱敏预览 SeaweedFS Bronze .zst 原始网页快照正文（只读）",
            "inputSchema": {
                "type": "object",
                "properties": { "snapshot_id": { "type": "string" } },
                "required": ["snapshot_id"]
            }
        }),
        serde_json::json!({
            "name": "intel_update_article",
            "description": "直接修改文章 Markdown 并重算 article_sha256（旧 Ed25519 审批自动作废，追加审计链）",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "title": { "type": "string" },
                    "markdown": { "type": "string" }
                },
                "required": ["markdown"]
            }
        }),
        serde_json::json!({
            "name": "intel_edit_block",
            "description": "只局部修改文章中指定的单个段落块（0-based block_index），其余段落字节级原样保留，并保存上一版以便一键撤回",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "block_index": { "type": "integer", "description": "0-based 段落块索引" },
                    "instruction": { "type": "string", "description": "本段的具体修改要求" }
                },
                "required": ["block_index", "instruction"]
            }
        }),
        serde_json::json!({
            "name": "intel_undo_article",
            "description": "将文章撤回到上一版快照（自动重算 SHA-256 并记录审计链）",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" }
                }
            }
        }),
        serde_json::json!({
            "name": "intel_derive_platform",
            "description": "基于当前文章派生小红书（xiaohongshu）或 X 线程（x_thread）文案并校验引用编号",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "platform": { "type": "string", "enum": ["xiaohongshu", "x_thread"] },
                    "tone": { "type": "string" }
                },
                "required": ["platform"]
            }
        }),
        serde_json::json!({
            "name": "intel_reject_draft",
            "description": "驳回待审批草稿（不签发、不推送微信），记录原因至审计链",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "comment": { "type": "string" }
                }
            }
        }),
        serde_json::json!({
            "name": "intel_get_policy",
            "description": "读取当前热配置策略 RuntimePolicy（全部 Prompt、温度、作者名、搜索源、分块、预算、自动修订/封面开关）",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        serde_json::json!({
            "name": "intel_update_policy",
            "description": "按字段局部更新 RuntimePolicy（如 author_name、auto_revise_max_rounds、auto_generate_cover、writer_prompt 等）并立即通过 NATS 热同步 4 个服务",
            "inputSchema": {
                "type": "object",
                "properties": { "patch": { "type": "object", "description": "要修改的策略字段键值" } },
                "required": ["patch"]
            }
        }),
        serde_json::json!({
            "name": "intel_reset_policy",
            "description": "恢复全部默认提示词与运行参数，并立即通过 NATS 热同步 4 个服务",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        serde_json::json!({
            "name": "intel_update_writing_preferences",
            "description": "用大白话记住、删除或查看作者的长期写作与配图习惯（如禁用词、语气风格、视觉偏好），自动在后续写稿与小红书制作中生效",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["add", "remove", "replace", "clear", "list"] },
                    "item": { "type": "string", "description": "单条习惯描述" },
                    "items": { "type": "array", "items": { "type": "string" }, "description": "多条习惯描述" }
                },
                "required": ["action"]
            }
        }),
        serde_json::json!({
            "name": "intel_get_models",
            "description": "读取脱敏后的模型中心配置（供应商元数据、QPS/超时、单价与 5 角色绑定；永不返回明文 API Key）",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        serde_json::json!({
            "name": "intel_update_role_bindings",
            "description": "热更新能力角色路由（extract/draft/verify/assist/image 的主备模型链）并广播 NATS",
            "inputSchema": {
                "type": "object",
                "properties": { "role_bindings": { "type": "object" } },
                "required": ["role_bindings"]
            }
        }),
        serde_json::json!({
            "name": "intel_update_model_config",
            "description": "更新供应商的 qps_limit、timeout_secs 或指定模型的 enabled/单价（USD/1M），不修改 API Key，并广播 NATS 热更新",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "provider_id": { "type": "string" },
                    "qps_limit": { "type": "number" },
                    "timeout_secs": { "type": "integer" },
                    "model_id": { "type": "string" },
                    "enabled": { "type": "boolean" },
                    "input_usd_per_1m": { "type": "number" },
                    "cached_input_usd_per_1m": { "type": "number" },
                    "output_usd_per_1m": { "type": "number" }
                },
                "required": ["provider_id"]
            }
        }),
    ]
}

fn resolve_run(args: &serde_json::Value, default_run_id: Option<Uuid>) -> Result<Uuid, String> {
    if let Some(raw) = args.get("run_id").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
        return Uuid::parse_str(raw.trim()).map_err(|e| format!("run_id 无效：{e}"));
    }
    default_run_id.ok_or_else(|| "缺少 run_id，且当前未选中任何任务".into())
}

pub async fn execute_ext_tool(
    st: &GatewayState,
    actor: &str,
    name: &str,
    args: &serde_json::Value,
    default_run_id: Option<Uuid>,
) -> Option<Result<serde_json::Value, String>> {
    match name {
        "intel_get_run_trace" => Some(async {
            let run_id = resolve_run(args, default_run_id)?;
            let mut trace = st
                .pg
                .fetch_run_trace(default_tenant_id(), run_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("任务不存在")?;
            let _ = redaction::redact_json_value(&mut trace);
            Ok(trace)
        }.await),
        "intel_preview_snapshot" => Some(async {
            let seaweed = st.seaweed.as_ref().ok_or("未配置 SEAWEEDFS_S3_URL")?;
            let raw_id = args.get("snapshot_id").and_then(|v| v.as_str()).ok_or("缺少 snapshot_id")?;
            let snap_id = Uuid::parse_str(raw_id.trim()).map_err(|e| format!("snapshot_id 无效：{e}"))?;
            let (canonical_url, s3_uri, sha256, tier) = st
                .pg
                .get_snapshot_uri(default_tenant_id(), snap_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("快照不存在")?;
            let (bytes, truncated) = seaweed.get_zstd_bounded(&s3_uri, 256 * 1024).await.map_err(|e| e.to_string())?;
            let mut val = serde_json::json!({
                "snapshot_id": snap_id,
                "canonical_url": canonical_url,
                "content_sha256": sha256,
                "authority_tier": tier,
                "truncated": truncated,
                "byte_len": bytes.len(),
                "text": String::from_utf8_lossy(&bytes).chars().take(12_000).collect::<String>(),
                "summary": format!("已读取快照原文（{} B{}）", bytes.len(), if truncated { "，已截断" } else { "" })
            });
            let _ = redaction::redact_json_value(&mut val);
            Ok(val)
        }.await),
        "intel_edit_block" => Some(async {
            let run_id = resolve_run(args, default_run_id)?;
            let block_index = args
                .get("block_index")
                .and_then(|v| v.as_u64())
                .ok_or("缺少整数 block_index")? as usize;
            let instruction = args
                .get("instruction")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("缺少 instruction")?;
            crate::routes_edit::apply_block_patch(st, actor, run_id, block_index, instruction, None, false)
                .await
                .map_err(|(_, m)| m)
        }.await),
        "intel_undo_article" => Some(async {
            let run_id = resolve_run(args, default_run_id)?;
            crate::routes_edit::apply_article_undo(st, actor, run_id)
                .await
                .map_err(|(_, m)| m)
        }.await),
        "intel_update_article" => Some(async {
            let run_id = resolve_run(args, default_run_id)?;
            let clean_md = args
                .get("markdown")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("markdown 不能为空")?
                .to_string();
            let mut run = st.pg.get_run(run_id).await.map_err(|e| e.to_string())?.ok_or("任务不存在")?;
            if let Some(prev_art) = &run.article {
                let _ = st
                    .pg
                    .push_article_revision(
                        run.tenant_id,
                        run.id,
                        &prev_art.title,
                        &prev_art.markdown,
                        &prev_art.article_sha256,
                        "对话更新全文",
                    )
                    .await;
            }
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| clean_md.lines().find(|l| !l.trim().is_empty()).map(|l| l.trim_start_matches('#').trim().to_string()))
                .unwrap_or_else(|| "未命名文章".into());
            let (valid_citations, invalid_citations, citation_coverage) = if let Some(b) = &run.evidence_bundle {
                let a = audit_article_citations(&clean_md, b);
                (a.valid_refs, a.invalid_refs, a.coverage)
            } else {
                (Vec::new(), Vec::new(), 1.0)
            };
            let article_id = run.article.as_ref().map(|a| a.id).unwrap_or_else(Uuid::now_v7);
            let new_hash = sha256_hex(clean_md.as_bytes());
            run.article = Some(ArticleDraft {
                id: article_id,
                run_id: run.id,
                topic_id: run.topic_id,
                title: title.clone(),
                markdown: clean_md,
                article_sha256: new_hash.clone(),
                valid_citations,
                invalid_citations,
                citation_coverage,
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
                    "article_edited_rehash",
                    article_id,
                    serde_json::json!({ "article_sha256": new_hash, "via": "agent_tool" }),
                )
                .await;
            Ok(serde_json::json!({
                "run_id": run_id,
                "title": title,
                "article_sha256": new_hash,
                "citation_coverage": citation_coverage,
                "summary": format!("已保存改稿并重算 SHA-256（旧审批已自动失效）")
            }))
        }.await),
        "intel_derive_platform" => Some(async {
            let run_id = resolve_run(args, default_run_id)?;
            if !st.router.has_ready_provider(ModelRole::Assist).await {
                return Err("未配置可用对话供应商（assist 角色）".into());
            }
            let platform = args
                .get("platform")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_lowercase())
                .unwrap_or_default();
            let policy = st.router.policy().await;
            let (sys, label, mode) = match platform.as_str() {
                "xiaohongshu" => (policy.derive_xhs_prompt.as_str(), "小红书图文", "manual-copy"),
                "x_thread" => (policy.derive_x_prompt.as_str(), "X 线程", "manual-clipboard"),
                _ => return Err("platform 仅支持 xiaohongshu 或 x_thread".into()),
            };
            let run = st.pg.get_run(run_id).await.map_err(|e| e.to_string())?.ok_or("任务不存在")?;
            let article = run.article.as_ref().ok_or("任务尚未生成文章")?;
            let valid_codes: HashSet<String> = run
                .evidence_bundle
                .as_ref()
                .map(|b| b.items.iter().map(|i| i.ref_code.clone()).collect())
                .unwrap_or_default();
            let tone = args.get("tone").and_then(|v| v.as_str()).unwrap_or("克制专业、有信息密度");
            let resp = st
                .router
                .complete(LlmRequest {
                    role: ModelRole::Assist,
                    static_system_prefix: sys.into(),
                    user_prompt: format!("派生平台：{label}\n语气：{tone}\n允许引用：{valid_codes:?}\n\n【原文章】\n{}", article.markdown),
                    temperature: policy.derive_temperature,
                    json_mode: true,
                    prefer_pro: false,
                })
                .await
                .map_err(|e| e.to_string())?;
            let mut derived: serde_json::Value = serde_json::from_str(&resp.content).map_err(|e| format!("派生 JSON 解析失败：{e}"))?;
            if let Some(obj) = derived.as_object_mut() {
                obj.insert("platform".into(), serde_json::json!(platform));
                obj.insert("compliance_mode".into(), serde_json::json!(mode));
                obj.insert("summary".into(), serde_json::json!(format!("已派生{label}文案（{mode}）")));
            }
            let _ = st
                .pg
                .append_audit_chain(
                    run.tenant_id,
                    actor,
                    "platform_derived",
                    article.id,
                    serde_json::json!({ "platform": platform, "via": "agent_tool" }),
                )
                .await;
            Ok(derived)
        }.await),
        "intel_reject_draft" => Some(async {
            let run_id = resolve_run(args, default_run_id)?;
            let comment = args.get("comment").and_then(|v| v.as_str()).unwrap_or("AI 辅助驳回，待修改").to_string();
            let mut client = OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone())
                .await
                .map_err(|e| format!("连接 orchestrator 失败：{e}"))?;
            let resp = client
                .submit_human_approval(HumanApprovalRequest {
                    tenant_id: default_tenant_id().to_string(),
                    run_id: run_id.to_string(),
                    approver_user_id: actor.into(),
                    approved: false,
                    comment: comment.clone(),
                })
                .await
                .map_err(|e| e.message().to_string())?
                .into_inner();
            Ok(serde_json::json!({
                "run_id": run_id,
                "run_status": resp.run_status,
                "audit_entry_hash": resp.audit_entry_hash,
                "summary": format!("已驳回草稿：{comment}")
            }))
        }.await),
        "intel_update_writing_preferences" => Some(async {
            let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("list").trim();
            let mut incoming: Vec<String> = Vec::new();
            if let Some(s) = args.get("item").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                incoming.push(s.to_string());
            }
            if let Some(arr) = args.get("items").and_then(|v| v.as_array()) {
                for x in arr {
                    if let Some(s) = x.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        incoming.push(s.to_string());
                    }
                }
            }
            let cur = settings::load_policy();
            if action == "list" {
                return Ok(serde_json::json!({
                    "writing_preferences": cur.writing_preferences,
                    "summary": format!("当前已记住 {} 条写作习惯", cur.writing_preferences.len())
                }));
            }
            let mut next_prefs = cur.writing_preferences.clone();
            match action {
                "add" => {
                    for it in incoming {
                        if !next_prefs.iter().any(|p| p == &it) {
                            next_prefs.push(it);
                        }
                    }
                }
                "remove" => {
                    next_prefs.retain(|p| !incoming.iter().any(|rm| p.contains(rm) || rm.contains(p)));
                }
                "replace" => {
                    next_prefs = incoming;
                }
                "clear" => {
                    next_prefs.clear();
                }
                _ => return Err("action 仅支持 add / remove / replace / clear / list".into()),
            }
            let mut updated = cur;
            updated.writing_preferences = next_prefs;
            let saved = settings::save_policy(updated)?;
            let cfg_ver = st.router.reload_from_disk().await;
            st.broadcast_config_updated(cfg_ver, None, "policy").await;
            let _ = st
                .pg
                .append_audit_chain(
                    default_tenant_id(),
                    actor,
                    "writing_preferences_updated",
                    Uuid::now_v7(),
                    serde_json::json!({ "action": action, "count": saved.writing_preferences.len() }),
                )
                .await;
            Ok(serde_json::json!({
                "writing_preferences": saved.writing_preferences,
                "policy_version": saved.policy_version,
                "summary": format!("已更新你的写作习惯（当前共 {} 条），后续写稿与配图会自动生效", saved.writing_preferences.len())
            }))
        }.await),
        "intel_get_policy" => Some(async {
            let policy = settings::load_policy();
            Ok(serde_json::json!({
                "policy": policy,
                "summary": format!("已读取策略 v{}（作者：{}，自动修订：{} 轮，自动封面：{}）", policy.policy_version, policy.author_name, policy.auto_revise_max_rounds, policy.auto_generate_cover)
            }))
        }.await),
        "intel_update_policy" => Some(async {
            let patch = args.get("patch").and_then(|v| v.as_object()).ok_or("缺少 patch 对象")?;
            let mut cur_val = serde_json::to_value(settings::load_policy()).map_err(|e| e.to_string())?;
            if let Some(obj) = cur_val.as_object_mut() {
                for (k, v) in patch {
                    if !matches!(k.as_str(), "schema_version" | "policy_version" | "updated_at") {
                        obj.insert(k.clone(), v.clone());
                    }
                }
            }
            let next: infra_model_router::RuntimePolicy = serde_json::from_value(cur_val).map_err(|e| format!("策略字段类型错误：{e}"))?;
            let saved = settings::save_policy(next)?;
            let cfg_ver = st.router.reload_from_disk().await;
            st.reload_deepseek_search().await;
            st.broadcast_config_updated(cfg_ver, None, "policy").await;
            Ok(serde_json::json!({
                "policy": saved,
                "summary": format!("已热更新策略至 v{}（4 服务免重启生效）", saved.policy_version)
            }))
        }.await),
        "intel_reset_policy" => Some(async {
            let saved = settings::reset_policy()?;
            let cfg_ver = st.router.reload_from_disk().await;
            st.reload_deepseek_search().await;
            st.broadcast_config_updated(cfg_ver, None, "policy").await;
            Ok(serde_json::json!({
                "policy": saved,
                "summary": format!("已恢复全部默认策略（v{}）并热同步", saved.policy_version)
            }))
        }.await),
        "intel_get_models" => Some(async {
            let view = settings::build_settings_view();
            Ok(serde_json::json!({
                "config_version": view.config_version,
                "role_bindings": view.role_bindings,
                "providers": view.providers,
                "wechat_configured": view.wechat.configured,
                "summary": format!("已读取模型中心 v{}（{} 家供应商，密钥已脱敏）", view.config_version, view.providers.len())
            }))
        }.await),
        "intel_update_role_bindings" => Some(async {
            let raw = args.get("role_bindings").ok_or("缺少 role_bindings")?;
            let parsed: BTreeMap<String, Vec<RoleTarget>> = serde_json::from_value(raw.clone()).map_err(|e| format!("role_bindings 格式无效：{e}"))?;
            let (cat, ver) = settings::update_role_bindings(parsed)?;
            st.router.reload_from_disk().await;
            st.broadcast_config_updated(ver, None, "role_bindings").await;
            Ok(serde_json::json!({
                "config_version": ver,
                "role_bindings": cat.role_bindings,
                "summary": format!("已热更新能力角色路由（v{ver}）")
            }))
        }.await),
        "intel_update_model_config" => Some(async {
            let provider_id = args.get("provider_id").and_then(|v| v.as_str()).ok_or("缺少 provider_id")?;
            let mut list = settings::load_providers();
            let Some(mut target) = list.drain(..).find(|p| p.id == provider_id) else {
                return Err(format!("未找到供应商：{provider_id}"));
            };
            if let Some(qps) = args.get("qps_limit").and_then(|v| v.as_f64()) {
                target.qps_limit = qps;
            }
            if let Some(to) = args.get("timeout_secs").and_then(|v| v.as_u64()) {
                target.timeout_secs = to;
            }
            if let Some(mid) = args.get("model_id").and_then(|v| v.as_str()) {
                let m = target.models.iter_mut().find(|x| x.id == mid).ok_or_else(|| format!("未找到模型：{mid}"))?;
                if let Some(en) = args.get("enabled").and_then(|v| v.as_bool()) {
                    m.enabled = en;
                }
                if let Some(v) = args.get("input_usd_per_1m").and_then(|x| x.as_f64()) {
                    m.input_usd_per_1m = Some(v.max(0.0));
                }
                if let Some(v) = args.get("cached_input_usd_per_1m").and_then(|x| x.as_f64()) {
                    m.cached_input_usd_per_1m = Some(v.max(0.0));
                }
                if let Some(v) = args.get("output_usd_per_1m").and_then(|x| x.as_f64()) {
                    m.output_usd_per_1m = Some(v.max(0.0));
                }
            }
            let pid = target.id.clone();
            let (_providers, ver, _msg) = settings::upsert_provider(settings::SaveProviderDto {
                provider: target,
                api_key: None,
                clear_key: None,
            })?;
            st.router.reload_from_disk().await;
            st.broadcast_config_updated(ver, Some(pid.clone()), "upsert").await;
            Ok(serde_json::json!({
                "provider_id": pid,
                "config_version": ver,
                "summary": format!("已更新 {pid} 配置/单价（v{ver}，已热同步）")
            }))
        }.await),
        _ => None,
    }
}
