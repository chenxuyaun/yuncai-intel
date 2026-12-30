use crate::actions;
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
use ports::{LlmPort, LlmRequest, ModelRole, SearchPort};
use shared_kernel::default_tenant_id;
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::{wrappers::UnboundedReceiverStream, Stream, StreamExt};

const PLANNER_PREFIX: &str = r#"你是云说情报系统的动作路由器。判断用户消息是否需要调用受控工具来直接执行操作，严格只输出合法 JSON：
{ "actions": [{ "tool": "工具名", "args": { ... } }] }
规则：
1. 若只是聊天、问答、拟标题、分析或润色文本（不要求系统产生新任务/新图/改稿存库），返回 { "actions": [] }。
2. 仅允许调用以下安全工具（最多 3 个）：
   - intel_start_article: { "title": "选题", "max_sources": 5 }
   - intel_start_image_batch: { "prompt": "画面", "count": 1, "size": "1024x576", "style_hint": "可选", "expand_prompt": true }
   - intel_start_xhs_card: { "topic": "笔记主题", "count": 3, "size": "864x1152", "style_hint": "可选" }
   - intel_fork_run: { "editorial_feedback": "新角度" }
   - intel_revise_article: { "extra_note": "可选要求" }
   - intel_generate_cover: { "prompt": "可选描述", "size": "1280x544" }
   - intel_generate_illustration: { "prompt": "可选描述", "alt": "配图", "insert_after_section": 0 } （0=第1个##小节，1=第2个##小节，不传=末尾）
   - intel_retry_run: {}
   - intel_get_run_trace: { "run_id": "可选" }
   - intel_preview_snapshot: { "snapshot_id": "UUID" }
   - intel_update_article: { "title": "可选", "markdown": "完整正文" }
   - intel_derive_platform: { "platform": "xiaohongshu|x_thread", "tone": "可选" }
   - intel_reject_draft: { "comment": "驳回原因" }
   - intel_get_policy: {}
   - intel_update_policy: { "patch": { "author_name": "...", "auto_revise_max_rounds": 2, "auto_generate_cover": true, "writer_prompt": "..." } }
   - intel_reset_policy: {}
   - intel_get_models: {}
   - intel_update_role_bindings: { "role_bindings": { "draft": [{ "provider_id": "...", "model_id": "..." }] } }
   - intel_update_model_config: { "provider_id": "...", "timeout_secs": 180, "qps_limit": 4.5, "model_id": "可选", "input_usd_per_1m": 0.27, "output_usd_per_1m": 1.1 }
3. 严禁调用任何审批签发、推送微信草稿箱或群发接口——这类请求必须返回 { "actions": [] }，由后续回复告知用户亲手点击按钮完成。"#;

fn parse_planned_actions(raw: &str) -> Vec<(String, serde_json::Value)> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(str::trim)
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    let Ok(val) = serde_json::from_str::<serde_json::Value>(stripped) else {
        return Vec::new();
    };
    val.get("actions")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .take(3)
                .filter_map(|item| {
                    let tool = item.get("tool")?.as_str()?.trim().to_string();
                    let args = item
                        .get("args")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({}));
                    Some((tool, args))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Real streaming assistant grounded in PostgreSQL 18 evidence, optional live web search,
/// and optional controlled safe-tool execution (NO approval / WeChat push tools).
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

        // Step 1: Optional safe action planning & execution (never approves/publishes).
        let mut tool_summary_lines = Vec::new();
        if body.execute_tools {
            let plan_prompt = format!(
                "当前选中任务 run_id：{}\n用户请求：{}",
                body.run_id.map(|id| id.to_string()).unwrap_or_else(|| "无".into()),
                body.message.trim()
            );
            if let Ok(plan_resp) = router
                .complete(LlmRequest {
                    role: ModelRole::Assist,
                    static_system_prefix: PLANNER_PREFIX.into(),
                    user_prompt: plan_prompt,
                    temperature: 0.0,
                    json_mode: true,
                    prefer_pro: false,
                })
                .await
            {
                let planned = parse_planned_actions(&plan_resp.content);
                for (tool_name, tool_args) in planned {
                    match actions::execute_safe_tool(&st_clone, "assistant_agent", &tool_name, &tool_args, body.run_id).await {
                        Ok(res) => {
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
                                            "tool": tool_name,
                                            "ok": true,
                                            "summary": summary,
                                            "result": res,
                                        })
                                        .to_string(),
                                    ),
                            );
                            tool_summary_lines.push(format!("- [成功] {tool_name}: {summary}"));
                        }
                        Err(err) => {
                            let _ = tx.send(
                                Event::default()
                                    .event("tool")
                                    .data(
                                        serde_json::json!({
                                            "tool": tool_name,
                                            "ok": false,
                                            "summary": err,
                                        })
                                        .to_string(),
                                    ),
                            );
                            tool_summary_lines.push(format!("- [失败] {tool_name}: {err}"));
                        }
                    }
                }
            }
        }

        let ov = pg.fetch_full_dashboard_overview(default_tenant_id()).await.unwrap_or_default();
        let active_run = body
            .run_id
            .and_then(|id| ov["runs"].as_array().and_then(|arr| arr.iter().find(|r| r["id"].as_str() == Some(&id.to_string())).cloned()))
            .or_else(|| ov["runs"].as_array().and_then(|arr| arr.first().cloned()));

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

        let evidence_text = active_run
            .as_ref()
            .and_then(|r| r.pointer("/evidence_bundle/items").and_then(|v| v.as_array()))
            .map(|items| {
                items
                    .iter()
                    .take(14)
                    .map(|e| format!("[{}] {}：“{}”", e["ref_code"].as_str().unwrap_or("E?"), e["source_title"].as_str().unwrap_or(""), e["verbatim_quote"].as_str().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();

        let article_text = active_run
            .as_ref()
            .and_then(|r| r.pointer("/article/markdown").and_then(|v| v.as_str()))
            .unwrap_or("（当前尚未生成文章）");

        let history_text = body
            .history
            .iter()
            .rev()
            .take(8)
            .rev()
            .map(|m| format!("{}: {}", if m.role == "user" { "用户" } else { "助手" }, m.content))
            .collect::<Vec<_>>()
            .join("\n");

        let tool_block = if tool_summary_lines.is_empty() {
            String::new()
        } else {
            format!("【本次已自动执行的系统操作结果】\n{}\n（提示：如用户要求签发 Ed25519 或推送微信草稿箱，必须提醒用户亲手点击按钮完成。）", tool_summary_lines.join("\n"))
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
            "{}\n\n安全边界：你无法执行 Ed25519 审批签发、推送微信草稿箱或群发操作；若用户要求这些操作，请直接提示用户点击界面按钮完成。",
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
                            "input_tokens": resp.input_tokens,
                            "output_tokens": resp.output_tokens,
                            "cost_usd": resp.cost_usd,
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

/// Stateless Streamable HTTP MCP endpoint exposing read + safe operational tools.
/// SECURITY: Physically forbids approval / Ed25519 sign / WeChat push / freepublish tools.
pub async fn mcp_endpoint(State(st): State<GatewayState>, Json(req): Json<serde_json::Value>) -> Json<serde_json::Value> {
    let id = req.get("id").cloned().unwrap_or(serde_json::Value::Null);
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or_default();
    let result = match method {
        "initialize" => serde_json::json!({
            "protocolVersion": "2026-07-28",
            "serverInfo": { "name": "yuncai-intel-mcp", "version": "2.1.0" },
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
