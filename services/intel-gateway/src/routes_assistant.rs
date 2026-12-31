use crate::actions;
use crate::settings;
use crate::state::{AssistantChatDto, GatewayState};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Json,
    },
};
use domain_core::clean_raw_text;
use ports::{KnowledgeStorePort, LlmPort, LlmRequest, ModelRole, SearchPort};
use shared_kernel::default_tenant_id;
use std::collections::HashSet;
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::{wrappers::UnboundedReceiverStream, Stream, StreamExt};
use uuid::Uuid;

const MAX_REACT_STEPS: usize = 5;

const REACT_SYSTEM_PREFIX: &str = r#"你是「云说情报」的智能体调度器，运行在多步 ReAct 循环中（思考 → 调工具 → 观察结果 → 下一步）。
严格只输出一个合法 JSON 对象，不要附加 markdown 围栏或多余解释：
{
  "thought": "不超过50字的中文步骤说明（直接展示给用户）",
  "plan": ["可选：仅在第1步且确实需要执行工具时列出简短步骤"],
  "action": { "tool": "工具名", "args": { ... } } | null,
  "requires_human_approval": false
}

可用工具（仅可调用以下 20 个，严禁臆造工具名）：
- intel_command_overview: {}
- intel_get_run_trace: { "run_id": "可选UUID" }
- intel_preview_snapshot: { "snapshot_id": "UUID" }
- intel_start_article: { "title": "选题", "max_sources": 5 }
- intel_start_image_batch: { "prompt": "画面", "count": 1, "size": "1024x576", "style_hint": "可选", "expand_prompt": true }
- intel_start_xhs_card: { "topic": "笔记主题", "source_run_id": "可选：若要把当前文章拆成小红书套图，传当前文章的 run_id", "count": 3, "size": "864x1152", "style_hint": "可选" }
- intel_fork_run: { "run_id": "可选", "editorial_feedback": "新角度" }
- intel_revise_article: { "run_id": "可选", "extra_note": "可选要求" }
- intel_edit_block: { "run_id": "可选", "block_index": 0, "instruction": "只改这一段的要求" } （精准局部改某一段，不碰其他段落，支持撤回）
- intel_undo_article: { "run_id": "可选" } （撤回文章到上一版）
- intel_update_article: { "run_id": "可选", "title": "可选", "markdown": "完整正文" }
- intel_derive_platform: { "run_id": "可选", "platform": "xiaohongshu|x_thread", "tone": "可选" }
- intel_generate_cover: { "run_id": "可选", "prompt": "可选", "size": "1280x544" }
- intel_generate_illustration: { "run_id": "可选", "prompt": "可选", "alt": "配图", "insert_after_section": 0 } （0=第1个##小节，1=第2个##小节，不传=末尾）
- intel_retry_run: { "run_id": "可选" }
- intel_cancel_run: { "run_id": "可选" } （立即停止正在运行的任务，保留已完成阶段）
- intel_reject_draft: { "run_id": "可选", "comment": "驳回原因" }
- intel_update_writing_preferences: { "action": "add|remove|replace|clear|list", "item": "如：禁用综上所述，风格克制锐利" } （当用户说「记住以后…」「不要用某某词」「记住我的写作习惯」时优先用这个工具）
- intel_get_policy: {}
- intel_update_policy: { "patch": { "字段名": 值 } }
- intel_reset_policy: {}
- intel_get_models: {}
- intel_update_role_bindings: { "role_bindings": { "draft": [{ "provider_id": "...", "model_id": "..." }] } }
- intel_update_model_config: { "provider_id": "...", "timeout_secs": 180, "qps_limit": 4.5, "model_id": "可选", "enabled": true, "input_usd_per_1m": 0.27, "cached_input_usd_per_1m": 0.07, "output_usd_per_1m": 1.1 }

铁律：
1. 若纯属聊天/问答/拟标题/分析且无需调用系统工具，直接设 "action": null。
2. 必须参考【系统共享状态】里的真实 run_id / provider_id / model_id / policy 值，不要瞎猜 ID。
3. 若上一步工具报错，分析错误原因并调整参数或换用合适工具，不要原样死循环。
4. 绝无自动签发 Ed25519、推送微信草稿箱或群发工具：一旦用户要求签发/推送/发布，立刻设 "action": null 并将 "requires_human_approval": true。"#;

#[derive(Debug)]
struct ReactStep {
    thought: String,
    plan: Vec<String>,
    action: Option<(String, serde_json::Value)>,
    requires_human_approval: bool,
}

fn strip_json_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(str::trim)
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed)
}

fn parse_react_step(raw: &str) -> Option<ReactStep> {
    let val: serde_json::Value = serde_json::from_str(strip_json_fences(raw)).ok()?;
    let thought = val
        .get("thought")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let plan = val
        .get("plan")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .take(6)
                .collect()
        })
        .unwrap_or_default();
    let action = match val.get("action") {
        Some(a) if a.is_object() => {
            let tool = a.get("tool")?.as_str()?.trim().to_string();
            if tool.is_empty() {
                None
            } else {
                let args = a
                    .get("args")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                Some((tool, args))
            }
        }
        _ => None,
    };
    let requires_human_approval = val
        .get("requires_human_approval")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Some(ReactStep {
        thought,
        plan,
        action,
        requires_human_approval,
    })
}

fn compact_json_excerpt(val: &serde_json::Value, max_chars: usize) -> String {
    let s = val.to_string();
    if s.chars().count() <= max_chars {
        s
    } else {
        format!("{}…", s.chars().take(max_chars).collect::<String>())
    }
}

fn build_diff_summary(
    tool: &str,
    args: &serde_json::Value,
    before_policy: &serde_json::Value,
) -> Option<String> {
    match tool {
        "intel_update_policy" => {
            let patch = args.get("patch")?.as_object()?;
            let diffs: Vec<String> = patch
                .iter()
                .take(5)
                .map(|(k, new_v)| {
                    let old_v = before_policy.get(k).unwrap_or(&serde_json::Value::Null);
                    format!("{k}: {} → {}", compact_json_excerpt(old_v, 36), compact_json_excerpt(new_v, 36))
                })
                .collect();
            if diffs.is_empty() { None } else { Some(diffs.join("；")) }
        }
        "intel_update_model_config" => {
            let pid = args.get("provider_id").and_then(|v| v.as_str()).unwrap_or("");
            let mut parts = Vec::new();
            if let Some(to) = args.get("timeout_secs") { parts.push(format!("timeout={to}s")); }
            if let Some(qps) = args.get("qps_limit") { parts.push(format!("qps={qps}")); }
            if let Some(mid) = args.get("model_id").and_then(|v| v.as_str()) { parts.push(format!("model={mid}")); }
            if let Some(p_in) = args.get("input_usd_per_1m") { parts.push(format!("in=${p_in}")); }
            if let Some(p_out) = args.get("output_usd_per_1m") { parts.push(format!("out=${p_out}")); }
            if parts.is_empty() { None } else { Some(format!("{pid}: {}", parts.join(", "))) }
        }
        "intel_update_role_bindings" => {
            let rb = args.get("role_bindings")?.as_object()?;
            let summary: Vec<String> = rb
                .iter()
                .take(5)
                .map(|(role, chain)| {
                    let first = chain
                        .as_array()
                        .and_then(|a| a.first())
                        .and_then(|t| Some(format!("{}/{}", t.get("provider_id")?.as_str()?, t.get("model_id")?.as_str()?)))
                        .unwrap_or_else(|| "清空".into());
                    format!("{role}→{first}")
                })
                .collect();
            if summary.is_empty() { None } else { Some(summary.join("；")) }
        }
        _ => None,
    }
}

fn build_shared_state_text(
    ov: &serde_json::Value,
    active_run_id: Option<Uuid>,
    models: &settings::SettingsView,
    policy: &infra_model_router::RuntimePolicy,
) -> String {
    let runs_summary = ov
        .get("runs")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .take(10)
                .map(|r| {
                    let id = r["id"].as_str().unwrap_or("");
                    let kind = r["workflow_kind"].as_str().unwrap_or("intel_article");
                    let status = r["status"].as_str().unwrap_or("");
                    let obj: String = r["objective"].as_str().unwrap_or("").chars().take(28).collect();
                    let err = r["error"].as_str().filter(|s| !s.is_empty()).map(|e| format!(" [err:{}]", e.chars().take(30).collect::<String>())).unwrap_or_default();
                    let mark = if active_run_id.is_some_and(|aid| aid.to_string() == id) { "*" } else { " " };
                    format!("{mark} {id} | {kind} | {status} | {obj}{err}")
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();

    let active_detail = ov
        .get("runs")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            active_run_id
                .and_then(|id| arr.iter().find(|r| r["id"].as_str() == Some(&id.to_string())))
                .or_else(|| arr.first())
        })
        .map(|r| {
            let h2s: Vec<String> = r
                .pointer("/article/markdown")
                .and_then(|v| v.as_str())
                .map(|md| {
                    md.lines()
                        .filter(|l| l.trim_start().starts_with("## "))
                        .enumerate()
                        .map(|(i, l)| format!("{i}:{}", l.trim().trim_start_matches("## ").chars().take(18).collect::<String>()))
                        .collect()
                })
                .unwrap_or_default();
            let img_cnt = r
                .pointer("/artifact_json/images")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            format!(
                "选中任务: {} ({} · {})\n有证据包: {} | 有文章: {} | 产物图: {} | H2小节: [{}]",
                r["id"].as_str().unwrap_or("无"),
                r["workflow_kind"].as_str().unwrap_or("intel_article"),
                r["status"].as_str().unwrap_or(""),
                r.get("evidence_bundle").is_some_and(|v| !v.is_null()),
                r.get("article").is_some_and(|v| !v.is_null()),
                img_cnt,
                h2s.join(", ")
            )
        })
        .unwrap_or_else(|| "当前无任何任务".into());

    let providers_summary = models
        .providers
        .iter()
        .map(|p| {
            let ms = p.models.iter().filter(|m| m.enabled).map(|m| m.id.as_str()).collect::<Vec<_>>().join(",");
            format!("{} ({}) qps={} timeout={}s models=[{}]", p.id, p.display_name, p.qps_limit, p.timeout_secs, ms)
        })
        .collect::<Vec<_>>()
        .join("\n");

    let roles_summary = models
        .role_bindings
        .iter()
        .map(|(role, chain)| {
            let targets = chain.iter().map(|t| format!("{}/{}", t.provider_id, t.model_id)).collect::<Vec<_>>().join("→");
            format!("{role}={targets}")
        })
        .collect::<Vec<_>>()
        .join(", ");

    format!(
        "【当前选中任务】\n{active_detail}\n\n【最近任务列表（*为当前选中）】\n{runs_summary}\n\n【模型中心 v{}（密钥已脱敏）】\n{providers_summary}\n角色路由：{roles_summary}\n\n【策略 v{}】\nauthor_name={} | search_provider_id={:?} | auto_revise_max_rounds={} | auto_generate_cover={} | default_max_sources={} | decompose_max_chunks={} | image_max_batch={}\n已记住的作者写作习惯（{}条）：{}",
        models.config_version,
        policy.policy_version,
        policy.author_name,
        policy.search_provider_id,
        policy.auto_revise_max_rounds,
        policy.auto_generate_cover,
        policy.default_max_sources,
        policy.decompose_max_chunks,
        policy.image_max_batch,
        policy.writing_preferences.len(),
        if policy.writing_preferences.is_empty() {
            "暂无".to_string()
        } else {
            policy.writing_preferences.join("；")
        }
    )
}

/// Real streaming assistant powered by a state-aware multi-step ReAct loop (up to 5 steps)
/// over the 20 safe operational tools. Physically forbids approval / Ed25519 sign / WeChat push.
pub async fn assistant_chat(
    State(st): State<GatewayState>,
    Json(body): Json<AssistantChatDto>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let st_clone = st.clone();

    tokio::spawn(async move {
        let pg = st_clone.pg.clone();
        let router = st_clone.router.clone();
        let ds = st_clone.deepseek.read().await.clone();

        if !router.has_ready_provider(ModelRole::Assist).await {
            let _ = tx.send(
                Event::default()
                    .event("error")
                    .data(serde_json::json!({ "error": "intel-gateway 未配置可用对话供应商" }).to_string()),
            );
            return;
        }

        let ov = pg.fetch_full_dashboard_overview(default_tenant_id()).await.unwrap_or_default();
        let policy_init = settings::load_policy();
        let models_init = settings::build_settings_view();
        let shared_state = build_shared_state_text(&ov, body.run_id, &models_init, &policy_init);

        let history_text = body
            .history
            .iter()
            .rev()
            .take(8)
            .rev()
            .map(|m| format!("{}: {}", if m.role == "user" { "用户" } else { "助手" }, m.content))
            .collect::<Vec<_>>()
            .join("\n");

        // Multi-step ReAct Loop (Observe -> Think -> Act -> Observe)
        let mut observations = Vec::new();
        let mut tool_summary_lines = Vec::new();
        let mut persisted_tools: Vec<serde_json::Value> = Vec::new();
        let mut seen_calls = HashSet::new();
        let mut total_cost = 0.0f64;
        let mut total_in = 0u64;
        let mut total_out = 0u64;
        let mut need_human_approval = false;
        let mut effective_run_id = body.run_id;

        if body.execute_tools {
            for step_num in 1..=MAX_REACT_STEPS {
                let obs_text = if observations.is_empty() {
                    "（尚未执行任何工具）".to_string()
                } else {
                    observations.join("\n")
                };
                let react_prompt = format!(
                    "{shared_state}\n\n{}\n【用户请求】\n{}\n\n【已完成步骤与工具观察结果（第 {step_num}/{MAX_REACT_STEPS} 步）】\n{obs_text}",
                    if history_text.is_empty() { String::new() } else { format!("【最近对话】\n{history_text}\n") },
                    body.message.trim()
                );

                let Ok(step_resp) = router
                    .complete(LlmRequest {
                        role: ModelRole::Assist,
                        static_system_prefix: REACT_SYSTEM_PREFIX.into(),
                        user_prompt: react_prompt,
                        temperature: 0.0,
                        json_mode: true,
                        prefer_pro: false,
                    })
                    .await
                else {
                    break;
                };
                total_cost += step_resp.cost_usd;
                total_in += step_resp.input_tokens;
                total_out += step_resp.output_tokens;

                let Some(parsed) = parse_react_step(&step_resp.content) else {
                    break;
                };
                if step_num == 1 && !parsed.plan.is_empty() {
                    let _ = tx.send(
                        Event::default()
                            .event("plan")
                            .data(serde_json::json!({ "steps": parsed.plan }).to_string()),
                    );
                }
                if parsed.requires_human_approval {
                    need_human_approval = true;
                }
                let Some((tool_name, tool_args)) = parsed.action else {
                    break;
                };
                if !parsed.thought.is_empty() {
                    let _ = tx.send(
                        Event::default()
                            .event("step")
                            .data(serde_json::json!({ "step": step_num, "thought": parsed.thought }).to_string()),
                    );
                }

                // Prevent identical blind loops.
                let call_sig = format!("{tool_name}|{}", tool_args);
                if !seen_calls.insert(call_sig) {
                    observations.push(format!("第{step_num}步跳过：已执行过完全相同的 {tool_name} 调用，请直接结束或换下一步"));
                    continue;
                }

                let before_policy_val = serde_json::to_value(settings::load_policy()).unwrap_or_default();
                let diff = build_diff_summary(&tool_name, &tool_args, &before_policy_val);

                match actions::execute_safe_tool(&st_clone, "assistant_agent", &tool_name, &tool_args, effective_run_id).await {
                    Ok(res) => {
                        if let Some(new_rid) = res.get("run_id").and_then(|v| v.as_str()).and_then(|s| Uuid::parse_str(s).ok())
                            && matches!(tool_name.as_str(), "intel_start_article" | "intel_start_image_batch" | "intel_start_xhs_card" | "intel_fork_run" | "intel_retry_run")
                        {
                            effective_run_id = Some(new_rid);
                        }
                        let summary = res
                            .get("summary")
                            .and_then(|v| v.as_str())
                            .unwrap_or("执行成功")
                            .to_string();
                        let _ = tx.send(
                            Event::default()
                                .event("tool")
                                .data(
                                    serde_json::json!({
                                        "step": step_num,
                                        "tool": tool_name,
                                        "ok": true,
                                        "summary": summary,
                                        "diff": diff,
                                        "result": res,
                                    })
                                    .to_string(),
                                ),
                        );
                        tool_summary_lines.push(format!("- [成功] {tool_name}: {summary}{}", diff.as_deref().map(|d| format!("（{d}）")).unwrap_or_default()));
                        persisted_tools.push(serde_json::json!({ "tool": tool_name, "ok": true, "summary": summary }));
                        observations.push(format!(
                            "第{step_num}步 {tool_name} 成功：{}",
                            compact_json_excerpt(&res, 900)
                        ));
                    }
                    Err(err) => {
                        if actions::is_forbidden_tool(&tool_name) {
                            need_human_approval = true;
                        }
                        let _ = tx.send(
                            Event::default()
                                .event("tool")
                                .data(
                                    serde_json::json!({
                                        "step": step_num,
                                        "tool": tool_name,
                                        "ok": false,
                                        "summary": err,
                                    })
                                    .to_string(),
                                ),
                        );
                        tool_summary_lines.push(format!("- [失败] {tool_name}: {err}"));
                        persisted_tools.push(serde_json::json!({ "tool": tool_name, "ok": false, "summary": err }));
                        observations.push(format!("第{step_num}步 {tool_name} 失败：{err}"));
                    }
                }
            }
        }

        if need_human_approval {
            let _ = tx.send(
                Event::default()
                    .event("approval_link")
                    .data(
                        serde_json::json!({
                            "run_id": effective_run_id,
                            "label": "打开 Ed25519 审批闸门"
                        })
                        .to_string(),
                    ),
            );
        }

        let mut added_sources = 0usize;
        let mut fresh_block = String::new();
        if body.search_web
            && let Some(deepseek) = &ds
            && let Ok(hits) = deepseek.search(&body.message, 4).await
        {
            added_sources = hits.len();
            fresh_block = hits
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    let body = clean_raw_text(h.content.as_deref().unwrap_or(&h.snippet)).clean_text;
                    let excerpt: String = body.chars().take(240).collect();
                    format!("[新资料{}] {}（{}）：{}", i + 1, h.title, h.site_name.as_deref().unwrap_or("网页"), excerpt)
                })
                .collect::<Vec<_>>()
                .join("\n");
        }

        // Refresh active run context so final answer reflects any tool changes made in the loop.
        let active_run = if let Some(rid) = effective_run_id {
            pg.get_run(rid).await.ok().flatten()
        } else {
            None
        };
        let evidence_text = active_run
            .as_ref()
            .and_then(|r| r.evidence_bundle.as_ref())
            .map(|b| {
                b.items
                    .iter()
                    .take(14)
                    .map(|e| format!("[{}] {}：“{}”", e.ref_code, e.source_title, e.verbatim_quote))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let article_text = active_run
            .as_ref()
            .and_then(|r| r.article.as_ref())
            .map(|a| a.markdown.as_str())
            .unwrap_or("（当前尚未生成文章）");

        let tool_block = if tool_summary_lines.is_empty() {
            String::new()
        } else {
            format!("【本次多步 ReAct 已执行的真实操作】\n{}", tool_summary_lines.join("\n"))
        };

        let prompt = [
            if evidence_text.is_empty() { String::new() } else { format!("【冻结证据包】\n{evidence_text}") },
            if fresh_block.is_empty() { String::new() } else { format!("【本次联网补充资料】\n{fresh_block}") },
            tool_block,
            format!("【当前文章】\n{article_text}"),
            if history_text.is_empty() { String::new() } else { format!("【最近对话】\n{history_text}") },
            format!("【用户请求】\n{}", body.message.trim()),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

        let tx_delta = tx.clone();
        let cb = move |delta: String| {
            let _ = tx_delta.send(Event::default().event("delta").data(serde_json::json!({ "delta": delta }).to_string()));
        };
        let policy = router.policy().await;
        let sys_prompt = format!(
            "{}\n\n表达要求：\n1. 用自然亲切的中文大白话回复，禁止出现「异步的」「ReAct」「工具调用」「当前对话里还没有文章正文」「画布」等技术词或内部机制说明。\n2. 若刚启动了写文章/生图/小红书任务，直接用 1~2 句简短告诉用户已经开始做了、右边会实时显示进度即可，不要长篇解释原理。\n3. 安全边界：存入微信草稿箱必须由用户亲手核对后点击完成。",
            policy.assistant_prompt
        );
        match router
            .complete_stream(
                LlmRequest {
                    role: ModelRole::Assist,
                    static_system_prefix: sys_prompt,
                    user_prompt: prompt,
                    temperature: policy.assistant_temperature,
                    json_mode: false,
                    prefer_pro: false,
                },
                &cb,
            )
            .await
        {
            Ok(resp) => {
                total_cost += resp.cost_usd;
                total_in += resp.input_tokens;
                total_out += resp.output_tokens;
                let tenant_id = default_tenant_id();
                let session_key = effective_run_id
                    .map(|rid| format!("run:{rid}"))
                    .unwrap_or_else(|| "scratch".to_string());
                let _ = pg
                    .insert_chat_message(
                        tenant_id,
                        &session_key,
                        effective_run_id,
                        "user",
                        body.message.trim(),
                        serde_json::json!({}),
                    )
                    .await;
                let _ = pg
                    .insert_chat_message(
                        tenant_id,
                        &session_key,
                        effective_run_id,
                        "assistant",
                        resp.content.trim(),
                        serde_json::json!({
                            "tools": persisted_tools,
                            "approval_run_id": if need_human_approval { effective_run_id.map(|r| r.to_string()) } else { None },
                            "cost_usd": total_cost,
                        }),
                    )
                    .await;
                let _ = tx.send(
                    Event::default().event("done").data(
                        serde_json::json!({
                            "added_sources": added_sources,
                            "tools_executed": tool_summary_lines.len(),
                            "provider_id": resp.provider_id,
                            "model": resp.model,
                            "latency_ms": resp.latency_ms,
                            "used_fallback": resp.used_fallback,
                            "pricing_unknown": resp.pricing_unknown,
                            "input_tokens": total_in,
                            "output_tokens": total_out,
                            "cost_usd": total_cost,
                        })
                        .to_string(),
                    ),
                );
            }
            Err(e) => {
                let _ = tx.send(Event::default().event("error").data(serde_json::json!({ "error": e.to_string() }).to_string()));
            }
        }
    });

    Sse::new(UnboundedReceiverStream::new(rx).map(Ok)).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

/// Stateless Streamable HTTP MCP endpoint exposing all 20 read + safe operational tools.
/// SECURITY: Physically forbids approval / Ed25519 sign / WeChat push / freepublish tools.
pub async fn mcp_endpoint(State(st): State<GatewayState>, Json(req): Json<serde_json::Value>) -> Json<serde_json::Value> {
    let id = req.get("id").cloned().unwrap_or(serde_json::Value::Null);
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or_default();
    let result = match method {
        "initialize" => serde_json::json!({
            "protocolVersion": "2026-07-28",
            "serverInfo": { "name": "yuncai-intel-mcp", "version": "2.2.0" },
            "capabilities": { "tools": {} }
        }),
        "tools/list" => serde_json::json!({
            "tools": actions::safe_tool_catalog_json()
        }),
        "tools/call" => {
            let name = req.pointer("/params/name").and_then(|v| v.as_str()).unwrap_or_default();
            let args = req
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            match actions::execute_safe_tool(&st, "mcp_client", name, &args, None).await {
                Ok(v) => serde_json::json!({ "content": [{ "type": "text", "text": v.to_string() }] }),
                Err(e) => serde_json::json!({ "isError": true, "content": [{ "type": "text", "text": e }] }),
            }
        }
        _ => serde_json::json!({ "error": format!("Unsupported method: {method}") }),
    };
    Json(serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// Real WebSocket telemetry channel pushing PG18 dashboard snapshots every 2s.
pub async fn ws_command(ws: WebSocketUpgrade, State(st): State<GatewayState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, st))
}

async fn handle_ws(mut socket: WebSocket, st: GatewayState) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tick.tick().await;
        match st.pg.fetch_full_dashboard_overview(default_tenant_id()).await {
            Ok(val) => {
                if socket.send(Message::Text(val.to_string().into())).await.is_err() {
                    break;
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "ws telemetry query failed");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_react_steps_with_fences_null_action_and_approval_flag() {
        let s1 = "```json\n{\"thought\":\"先读取模型清单\",\"plan\":[\"查模型\",\"切路由\"],\"action\":{\"tool\":\"intel_get_models\",\"args\":{}},\"requires_human_approval\":false}\n```";
        let p1 = parse_react_step(s1).expect("parse step 1");
        assert_eq!(p1.thought, "先读取模型清单");
        assert_eq!(p1.plan.len(), 2);
        assert_eq!(p1.action.unwrap().0, "intel_get_models");
        assert!(!p1.requires_human_approval);

        let s2 = "{\"thought\":\"需要人工签发\",\"action\":null,\"requires_human_approval\":true}";
        let p2 = parse_react_step(s2).expect("parse step 2");
        assert!(p2.action.is_none());
        assert!(p2.requires_human_approval);
    }

    #[test]
    fn computes_human_readable_policy_diff() {
        let before = serde_json::json!({ "author_name": "云说", "auto_revise_max_rounds": 0 });
        let args = serde_json::json!({ "patch": { "author_name": "新作者", "auto_revise_max_rounds": 2 } });
        let diff = build_diff_summary("intel_update_policy", &args, &before).unwrap();
        assert!(diff.contains("auto_revise_max_rounds: 0 → 2"));
        assert!(diff.contains("author_name: \"云说\" → \"新作者\""));
    }
}
