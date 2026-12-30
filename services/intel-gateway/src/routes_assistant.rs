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

const ASSISTANT_SYSTEM_PREFIX: &str = r#"你是「云说助手」，直接连接 PostgreSQL 18 真实情报库。
原则：
1. 说人话、抓重点、直接给结论与可拿走的成品。
2. 事实与数据严格基于上下文里的冻结证据包 [E#]、真实指标与本次联网补充；没有证据支撑就坦诚说明。
3. 当用户要求拟标题、改写开头、提炼观点、转小红书文案或润色全文时，直接输出成品。"#;

/// Real streaming assistant grounded in PostgreSQL 18 evidence & optional DeepSeek live web search.
pub async fn assistant_chat(
    State(st): State<GatewayState>,
    Json(body): Json<AssistantChatDto>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let pg = st.pg.clone();
    let router = st.router.clone();
    let ds = st.deepseek.read().await.clone();

    tokio::spawn(async move {
        if !router.has_ready_provider(ModelRole::Assist).await {
            let _ = tx.send(Event::default().event("error").data(serde_json::json!({ "error": "intel-gateway 未配置可用对话供应商" }).to_string()));
            return;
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

        let prompt = [
            if evidence_text.is_empty() { String::new() } else { format!("【冻结证据包】\n{evidence_text}") },
            if fresh_block.is_empty() { String::new() } else { format!("【本次联网补充资料】\n{fresh_block}") },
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
        match router
            .complete_stream(
                LlmRequest {
                    role: ModelRole::Assist,
                    static_system_prefix: ASSISTANT_SYSTEM_PREFIX.into(),
                    user_prompt: prompt,
                    temperature: 0.6,
                    json_mode: false,
                    prefer_pro: false,
                },
                &cb,
            )
            .await
        {
            Ok(resp) => {
                let _ = tx.send(Event::default().event("done").data(serde_json::json!({
                    "added_sources": added_sources,
                    "provider_id": resp.provider_id,
                    "model": resp.model,
                    "latency_ms": resp.latency_ms,
                    "used_fallback": resp.used_fallback,
                    "pricing_unknown": resp.pricing_unknown,
                    "input_tokens": resp.input_tokens,
                    "output_tokens": resp.output_tokens,
                    "cost_usd": resp.cost_usd,
                }).to_string()));
            }
            Err(e) => {
                let _ = tx.send(Event::default().event("error").data(serde_json::json!({ "error": e.to_string() }).to_string()));
            }
        }
    });

    Sse::new(UnboundedReceiverStream::new(rx).map(Ok)).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

/// Stateless read-only MCP endpoint (2026-07-28 Streamable HTTP convention).
/// SECURITY: Physically exposes NO draft/publish side-effect tools.
pub async fn mcp_endpoint(State(st): State<GatewayState>, Json(req): Json<serde_json::Value>) -> Json<serde_json::Value> {
    let id = req.get("id").cloned().unwrap_or(serde_json::Value::Null);
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or_default();
    let result = match method {
        "initialize" => serde_json::json!({
            "protocolVersion": "2026-07-28",
            "serverInfo": { "name": "yuncai-intel-mcp", "version": "2.0.0" },
            "capabilities": { "tools": {} }
        }),
        "tools/list" => serde_json::json!({
            "tools": [
                {
                    "name": "intel_command_overview",
                    "description": "从 PostgreSQL 18 读取数字大屏实时态势、实体指标、矛盾候选与审计链（只读）",
                    "inputSchema": { "type": "object", "properties": {} }
                }
            ]
        }),
        "tools/call" => {
            let name = req.pointer("/params/name").and_then(|v| v.as_str()).unwrap_or_default();
            if name == "intel_command_overview" {
                match st.pg.fetch_full_dashboard_overview(default_tenant_id()).await {
                    Ok(v) => serde_json::json!({ "content": [{ "type": "text", "text": v.to_string() }] }),
                    Err(e) => serde_json::json!({ "isError": true, "content": [{ "type": "text", "text": e.to_string() }] }),
                }
            } else {
                serde_json::json!({ "isError": true, "content": [{ "type": "text", "text": format!("未注册或已禁止的 MCP 工具：{name}") }] })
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
