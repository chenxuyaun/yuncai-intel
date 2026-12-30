mod manifest;
mod redaction;
mod settings;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, State,
    },
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Json,
    },
    routing::{get, post, put},
    Router,
};
use chrono::Utc;
use contracts_proto::intel::v1::{
    orchestrator_service_client::OrchestratorServiceClient, BudgetPolicy as ProtoBudget,
    ForkFromBundleRequest, GetWorkflowRequest, HumanApprovalRequest, StartWorkflowRequest,
    StreamRunEventsRequest,
};
use domain_core::{audit_article_citations, clean_raw_text, ArticleDraft};
use infra_clickhouse::ClickHouseClient;
use infra_deepseek::DeepSeekClient;
use infra_model_router::{ConfigUpdatedEvent, ModelRouter};
use infra_nats::{NatsBus, SUBJECT_MODELS_CONFIG_UPDATED};
use infra_postgres::PostgresStore;
use infra_seaweedfs::SeaweedFsStore;
use obs_telemetry::new_traceparent;
use ports::{ImageGenPort, ImageGenRequest, KnowledgeStorePort, LlmPort, LlmRequest, ModelRole, SearchPort};
use serde::{Deserialize, Serialize};
use shared_kernel::{default_tenant_id, sha256_hex};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_stream::{wrappers::UnboundedReceiverStream, Stream, StreamExt};
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

const ASSISTANT_SYSTEM_PREFIX: &str = r#"你是「云说助手」，直接连接 PostgreSQL 18 真实情报库。
原则：
1. 说人话、抓重点、直接给结论与可拿走的成品。
2. 事实与数据严格基于上下文里的冻结证据包 [E#]、真实指标与本次联网补充；没有证据支撑就坦诚说明。
3. 当用户要求拟标题、改写开头、提炼观点、转小红书文案或润色全文时，直接输出成品。"#;

#[derive(Clone)]
struct GatewayState {
    pg: Arc<PostgresStore>,
    seaweed: Option<Arc<SeaweedFsStore>>,
    ch: Option<Arc<ClickHouseClient>>,
    nats: Option<NatsBus>,
    router: ModelRouter,
    deepseek: Arc<tokio::sync::RwLock<Option<Arc<DeepSeekClient>>>>,
    http: reqwest::Client,
    nats_monitor_url: String,
    orchestrator_grpc_url: String,
}

impl GatewayState {
    async fn reload_deepseek_search(&self) {
        let next = self
            .router
            .active_provider_spec("deepseek")
            .await
            .and_then(|(spec, key)| {
                let model = spec
                    .models
                    .iter()
                    .find(|m| m.enabled && m.purpose == "chat")
                    .map(|m| m.id.clone())
                    .unwrap_or_else(|| "deepseek-chat".into());
                DeepSeekClient::from_parts(spec.base_url, key, model, "deepseek-chat".into())
                    .ok()
                    .map(Arc::new)
            });
        *self.deepseek.write().await = next;
    }

    async fn broadcast_config_updated(&self, version: u64, provider_id: Option<String>, action: &str) {
        if let Some(nats) = &self.nats {
            let ev = ConfigUpdatedEvent::new(version, provider_id, action);
            if let Ok(val) = serde_json::to_value(&ev)
                && let Err(e) = nats.publish_core_json(SUBJECT_MODELS_CONFIG_UPDATED, &val).await
            {
                tracing::warn!(error = %e, "failed to broadcast models config update via NATS");
            }
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
struct HealthDto {
    ok: bool,
    service: String,
    postgres_connected: bool,
    clickhouse_enabled: bool,
    deepseek_configured: bool,
    muse2api_configured: bool,
    freepublish_blocked: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
struct CreateRunDto {
    title: String,
    query: Option<String>,
    objective: Option<String>,
    max_sources: Option<u32>,
}

#[derive(Debug, Deserialize, ToSchema)]
struct ApprovalDto {
    approver_user_id: String,
    approved: bool,
    comment: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
struct ForkDto {
    editorial_feedback: String,
}

#[derive(Debug, Deserialize, ToSchema)]
struct UpdateArticleDto {
    title: Option<String>,
    markdown: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
struct AssistantMsgDto {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize, ToSchema)]
struct AssistantChatDto {
    run_id: Option<Uuid>,
    message: String,
    #[serde(default)]
    history: Vec<AssistantMsgDto>,
    #[serde(default)]
    search_web: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
struct DeriveDto {
    platform: String, // "xiaohongshu" | "x_thread"
    tone: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
struct CoverDto {
    prompt: Option<String>,
    size: Option<String>,
}

#[derive(OpenApi)]
#[openapi(
    info(title = "Yuncai Intel Distributed OpenAPI", version = "2.0.0"),
    paths(health, command_overview, architecture_manifest, preview_snapshot, derive_platform, generate_cover, start_run, get_run, get_run_trace, fork_run, update_article, decide_approval),
    components(schemas(HealthDto, CreateRunDto, DeriveDto, CoverDto, ApprovalDto, ForkDto, UpdateArticleDto, AssistantChatDto, AssistantMsgDto))
)]
struct ApiDoc;

async fn save_provider_handler(
    State(st): State<GatewayState>,
    Json(body): Json<settings::SaveProviderDto>,
) -> impl IntoResponse {
    let changed_id = body.provider.id.clone();
    match settings::upsert_provider(body) {
        Ok((providers, config_version, message)) => {
            st.router.reload_from_disk().await;
            st.reload_deepseek_search().await;
            st.broadcast_config_updated(config_version, Some(changed_id), "upsert").await;
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "config_version": config_version,
                    "message": message,
                    "providers": providers,
                    "settings": settings::build_settings_view()
                })),
            )
                .into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn delete_provider_handler(
    State(st): State<GatewayState>,
    Json(body): Json<settings::DeleteProviderDto>,
) -> impl IntoResponse {
    let removed_id = body.id.clone();
    match settings::delete_provider(&body.id) {
        Ok((providers, config_version)) => {
            st.router.reload_from_disk().await;
            st.reload_deepseek_search().await;
            st.broadcast_config_updated(config_version, Some(removed_id), "delete").await;
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "config_version": config_version,
                    "providers": providers,
                    "settings": settings::build_settings_view()
                })),
            )
                .into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn get_roles_handler() -> impl IntoResponse {
    let cat = settings::load_catalog();
    Json(serde_json::json!({
        "config_version": cat.config_version,
        "role_bindings": cat.role_bindings,
    }))
}

async fn update_roles_handler(
    State(st): State<GatewayState>,
    Json(body): Json<settings::UpdateRolesDto>,
) -> impl IntoResponse {
    match settings::update_role_bindings(body.role_bindings) {
        Ok((cat, config_version)) => {
            st.router.reload_from_disk().await;
            st.broadcast_config_updated(config_version, None, "role_bindings").await;
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "config_version": config_version,
                    "role_bindings": cat.role_bindings,
                    "settings": settings::build_settings_view()
                })),
            )
                .into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

/// Server-side provider probe (bypasses browser CORS and never leaks stored keys).
async fn probe_provider_handler(
    State(st): State<GatewayState>,
    Json(body): Json<settings::ProbeProviderDto>,
) -> impl IntoResponse {
    let base = body.base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": "Base URL 不能为空" }))).into_response();
    }
    let stored_key = body.id.as_deref().and_then(|id| {
        settings::load_providers()
            .into_iter()
            .find(|p| p.id == id)
            .and_then(|p| settings::get_provider_secret(&p))
    });
    let effective_key = body
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or(stored_key);

    let url = if body.protocol == "local-workflow" {
        format!("{base}/system_stats")
    } else {
        format!("{base}/models")
    };
    let mut req = st.http.get(&url).timeout(Duration::from_secs(10));
    if body.protocol == "anthropic" {
        req = req.header("anthropic-version", "2023-06-01");
        if let Some(k) = effective_key {
            req = req.header("x-api-key", k);
        }
    } else if let Some(k) = effective_key {
        req = req.bearer_auth(k);
    }
    match req.send().await {
        Ok(r) if r.status().is_success() => {
            let v: serde_json::Value = r.json().await.unwrap_or_default();
            let models: Vec<String> = v
                .get("data")
                .and_then(|d| d.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.get("id").and_then(|i| i.as_str()).map(String::from))
                        .take(30)
                        .collect()
                })
                .unwrap_or_default();
            let msg = if models.is_empty() {
                "端点连通正常".to_string()
            } else {
                format!("连通正常，拉取到 {} 个模型", models.len())
            };
            (StatusCode::OK, Json(serde_json::json!({ "ok": true, "message": msg, "models": models }))).into_response()
        }
        Ok(r) => (StatusCode::OK, Json(serde_json::json!({ "ok": false, "message": format!("端点返回 HTTP {}", r.status()), "models": [] }))).into_response(),
        Err(e) => (StatusCode::OK, Json(serde_json::json!({ "ok": false, "message": format!("连接失败：{e}"), "models": [] }))).into_response(),
    }
}

async fn get_settings() -> Json<settings::SettingsView> {
    Json(settings::build_settings_view())
}

async fn put_settings(
    State(st): State<GatewayState>,
    Json(body): Json<settings::SettingsUpdateDto>,
) -> impl IntoResponse {
    let mut restart_needed = false;
    let res: Result<String, String> = match body.group.as_str() {
        "deepseek" => {
            let mut updates: Vec<(&str, Option<&str>)> = Vec::new();
            let base = body.base_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let model = body.model.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let key = body.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty());
            if let Some(b) = base {
                updates.push(("DEEPSEEK_API_BASE", Some(b)));
            }
            if let Some(m) = model {
                updates.push(("DEEPSEEK_MODEL", Some(m)));
            }
            if body.clear_key == Some(true) {
                updates.push(("DEEPSEEK_API_KEY", None));
            } else if let Some(k) = key {
                updates.push(("DEEPSEEK_API_KEY", Some(k)));
            }
            settings::merge_write_dotenv(&updates).map(|_| {
                "已保存 DeepSeek 配置至本机 .env（已广播跨服务热更新）".to_string()
            })
        }
        "muse2api" => {
            let mut updates: Vec<(&str, Option<&str>)> = Vec::new();
            let base = body.base_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let model = body.model.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let key = body.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty());
            if let Some(b) = base {
                updates.push(("MUSE2API_BASE_URL", Some(b.trim_end_matches('/'))));
            }
            if let Some(m) = model {
                updates.push(("MUSE2API_MODEL", Some(m)));
            }
            if body.clear_key == Some(true) {
                updates.push(("MUSE2API_API_KEY", None));
            } else if let Some(k) = key {
                updates.push(("MUSE2API_API_KEY", Some(k)));
            }
            settings::merge_write_dotenv(&updates).map(|_| "Muse2API 已保存并热生效（无需重启）".to_string())
        }
        "wechat" => {
            let mut updates: Vec<(&str, Option<&str>)> = Vec::new();
            let aid = body.app_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let sec = body.app_secret.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let thumb = body.default_thumb_media_id.as_deref().map(str::trim);
            if let Some(a) = aid {
                updates.push(("WECHAT_APP_ID", Some(a)));
            }
            if body.clear_key == Some(true) {
                updates.push(("WECHAT_APP_SECRET", None));
            } else if let Some(s) = sec {
                updates.push(("WECHAT_APP_SECRET", Some(s)));
            }
            if let Some(t) = thumb {
                updates.push(("WECHAT_DEFAULT_THUMB_MEDIA_ID", if t.is_empty() { None } else { Some(t) }));
            }
            restart_needed = true;
            settings::merge_write_dotenv(&updates).map(|_| "已保存微信草稿箱配置至 .env（重启 intel-orchestrator 后生效）".to_string())
        }
        _ => Err("未知配置组".into()),
    };

    if let Err(e) = res {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response();
    }
    let msg = res.unwrap();

    // Hot-reload ModelRouter & DeepSeek search client across services (no restart, no global env mutation)
    let cfg_ver = settings::bump_catalog_version().unwrap_or(0);
    st.router.reload_from_disk().await;
    st.reload_deepseek_search().await;
    if cfg_ver > 0 {
        let action = if body.clear_key == Some(true) { "delete" } else { "upsert" };
        st.broadcast_config_updated(cfg_ver, None, action).await;
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "message": msg,
            "restart_needed": restart_needed,
            "settings": settings::build_settings_view()
        })),
    )
        .into_response()
}

async fn test_settings(
    State(st): State<GatewayState>,
    Json(body): Json<settings::SettingsTestDto>,
) -> impl IntoResponse {
    match body.target.as_str() {
        "deepseek" => {
            let Some(key) = settings::read_env_value("DEEPSEEK_API_KEY") else {
                return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": "未配置 DEEPSEEK_API_KEY" }))).into_response();
            };
            let base = settings::read_env_value("DEEPSEEK_API_BASE").unwrap_or_else(|| "https://api.deepseek.com".into());
            let url = format!("{}/models", base.trim_end_matches('/'));
            match st.http.get(&url).bearer_auth(&key).timeout(Duration::from_secs(10)).send().await {
                Ok(r) if r.status().is_success() => {
                    let count = r.json::<serde_json::Value>().await.ok().and_then(|v| v.get("data")?.as_array().map(|a| a.len())).unwrap_or(0);
                    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "message": format!("连通正常（返回 {count} 个可用模型）") }))).into_response()
                }
                Ok(r) => (StatusCode::OK, Json(serde_json::json!({ "ok": false, "message": format!("上游返回 HTTP {}", r.status()) }))).into_response(),
                Err(e) => (StatusCode::OK, Json(serde_json::json!({ "ok": false, "message": format!("连接失败：{e}") }))).into_response(),
            }
        }
        "muse2api" => {
            let Some(base) = settings::read_env_value("MUSE2API_BASE_URL") else {
                return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": "未配置 MUSE2API_BASE_URL" }))).into_response();
            };
            let Some(key) = settings::read_env_value("MUSE2API_API_KEY") else {
                return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": "未配置 MUSE2API_API_KEY" }))).into_response();
            };
            let url = format!("{}/models", base.trim_end_matches('/'));
            match st.http.get(&url).bearer_auth(&key).timeout(Duration::from_secs(10)).send().await {
                Ok(r) if r.status().is_success() => {
                    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "message": "Muse2API 鉴权与 /models 连通正常" }))).into_response()
                }
                Ok(r) if r.status().as_u16() == 404 => {
                    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "message": "服务可达（/models 返回 404，可直接在主笔节点点生成封面测试）" }))).into_response()
                }
                Ok(r) => (StatusCode::OK, Json(serde_json::json!({ "ok": false, "message": format!("Muse2API 返回 HTTP {}", r.status()) }))).into_response(),
                Err(e) => (StatusCode::OK, Json(serde_json::json!({ "ok": false, "message": format!("连接失败：{e}") }))).into_response(),
            }
        }
        "wechat" => {
            let Some(aid) = settings::read_env_value("WECHAT_APP_ID") else {
                return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": "未配置 WECHAT_APP_ID" }))).into_response();
            };
            let Some(sec) = settings::read_env_value("WECHAT_APP_SECRET") else {
                return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": "未配置 WECHAT_APP_SECRET" }))).into_response();
            };
            match st
                .http
                .get("https://api.weixin.qq.com/cgi-bin/token")
                .query(&[("grant_type", "client_credential"), ("appid", aid.as_str()), ("secret", sec.as_str())])
                .timeout(Duration::from_secs(10))
                .send()
                .await
            {
                Ok(r) => {
                    let v = r.json::<serde_json::Value>().await.unwrap_or_default();
                    if v.get("access_token").is_some() {
                        (StatusCode::OK, Json(serde_json::json!({ "ok": true, "message": "微信 token 获取成功（未触发任何草稿/发布操作）" }))).into_response()
                    } else {
                        let code = v.get("errcode").and_then(|x| x.as_i64()).unwrap_or(-1);
                        let msg = v.get("errmsg").and_then(|x| x.as_str()).unwrap_or("unknown");
                        (StatusCode::OK, Json(serde_json::json!({ "ok": false, "message": format!("errcode {code}: {msg}") }))).into_response()
                    }
                }
                Err(e) => (StatusCode::OK, Json(serde_json::json!({ "ok": false, "message": format!("连接失败：{e}") }))).into_response(),
            }
        }
        _ => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "message": "未知检测目标" }))).into_response(),
    }
}

#[utoipa::path(post, path = "/api/v1/runs/{run_id}/derive", request_body = DeriveDto, responses((status = 200)))]
async fn derive_platform(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    Json(body): Json<DeriveDto>,
) -> impl IntoResponse {
    if !st.router.has_ready_provider(ModelRole::Assist).await {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "未配置可用对话供应商或 API Key" }))).into_response();
    }
    let run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let Some(article) = &run.article else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "任务尚未生成文章，无法派生" }))).into_response();
    };

    let valid_codes: std::collections::HashSet<String> = run
        .evidence_bundle
        .as_ref()
        .map(|b| b.items.iter().map(|i| i.ref_code.clone()).collect())
        .unwrap_or_default();

    let platform = body.platform.trim().to_lowercase();
    let (sys_prefix, platform_label, compliance_mode) = match platform.as_str() {
        "xiaohongshu" => (
            r#"你是小红书科技内容编辑。只输出合法 JSON 对象：
{ "title": "≤20字抓人标题", "body": "短段分行、有情绪钩子和实用清单，保留 [E#] 引用", "tags": ["标签1", "标签2", "标签3"], "cover_prompt": "适合封面生图的简洁中文画面描述（无文字）", "cited_refs": ["E1"] }
严禁编造不在正文/证据包里的 [E#] 编号或数据。"#,
            "小红书图文",
            "manual-copy",
        ),
        "x_thread" => (
            r#"你是 X (Twitter) 技术专栏作者。只输出合法 JSON 对象：
{ "tweets": ["1/ 首条强钩子 ≤240字", "2/ 核心事实与 [E#]", "3/ 工程权衡与收束"], "cover_prompt": "简洁现代科技插画封面描述（无文字）", "cited_refs": ["E1"] }
生成 3-5 条推文。严禁编造不在证据包里的 [E#] 编号或数据。"#,
            "X 线程",
            "manual-clipboard",
        ),
        _ => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "platform 仅支持 xiaohongshu 或 x_thread" }))).into_response(),
    };

    let tone_note = body.tone.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("克制专业、有信息密度");
    let user_prompt = format!(
        "派生平台：{platform_label}\n语气：{tone_note}\n允许引用编号：{:?}\n\n【原文章】\n{}",
        valid_codes, article.markdown
    );

    let llm_resp = match st
        .router
        .complete(LlmRequest {
            role: ModelRole::Assist,
            static_system_prefix: sys_prefix.into(),
            user_prompt,
            temperature: 0.65,
            json_mode: true,
            prefer_pro: false,
        })
        .await
    {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let mut derived: serde_json::Value = match serde_json::from_str(&llm_resp.content) {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": format!("派生 JSON 解析失败：{e}") }))).into_response(),
    };

    let raw_refs: Vec<String> = derived
        .get("cited_refs")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let kept_refs: Vec<String> = raw_refs.iter().filter(|c| valid_codes.contains(*c)).cloned().collect();
    let dropped_refs: Vec<String> = raw_refs.iter().filter(|c| !valid_codes.contains(*c)).cloned().collect();

    if let Some(obj) = derived.as_object_mut() {
        obj.insert("platform".into(), serde_json::json!(platform));
        obj.insert("compliance_mode".into(), serde_json::json!(compliance_mode));
        obj.insert("valid_refs".into(), serde_json::json!(kept_refs));
        obj.insert("dropped_refs".into(), serde_json::json!(dropped_refs));
        obj.insert("cost_usd".into(), serde_json::json!(llm_resp.cost_usd));
        obj.insert("source_article_sha256".into(), serde_json::json!(article.article_sha256));
    }

    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            "editor_assistant",
            "platform_derived",
            article.id,
            serde_json::json!({ "platform": platform, "compliance_mode": compliance_mode, "valid_refs": kept_refs }),
        )
        .await;

    (StatusCode::OK, Json(derived)).into_response()
}

#[utoipa::path(post, path = "/api/v1/runs/{run_id}/cover", request_body = CoverDto, responses((status = 200)))]
async fn generate_cover(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    Json(body): Json<CoverDto>,
) -> impl IntoResponse {
    if !st.router.has_ready_provider(ModelRole::Image).await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "未配置可用生图服务：请在模型中心配置默认生图通道与 API Key（不伪造假封面）",
                "required_env": ["MUSE2API_BASE_URL", "MUSE2API_API_KEY"]
            })),
        )
            .into_response();
    }
    let Some(seaweed) = &st.seaweed else {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "未配置 SEAWEEDFS_S3_URL" }))).into_response();
    };
    let run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let prompt = body
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            let t = run.article.as_ref().map(|a| a.title.as_str()).unwrap_or(&run.objective);
            format!("极简瑞士工程美学插画封面，无任何文字，主题：{t}，浅灰白与靛蓝青绿点缀，留白克制，专业出版质感")
        });
    let size = body.size.as_deref().unwrap_or("1280x544");
    let img = match st
        .router
        .generate(ImageGenRequest {
            prompt,
            size: size.to_string(),
            style_hint: None,
        })
        .await
    {
        Ok(res) => res,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let png_bytes = img.bytes;
    let key = format!("{}/covers/{run_id}.png", run.tenant_id);
    let s3_uri = match seaweed.put_raw_object(&key, &img.content_type, &png_bytes).await {
        Ok(u) => u,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            &img.provider_id,
            "cover_generated",
            run.article.as_ref().map(|a| a.id).unwrap_or(run.id),
            serde_json::json!({
                "s3_uri": s3_uri,
                "bytes": png_bytes.len(),
                "size": size,
                "provider_id": img.provider_id,
                "model": img.model,
                "latency_ms": img.latency_ms,
                "pricing_unknown": img.pricing_unknown,
            }),
        )
        .await;
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "run_id": run_id,
            "s3_uri": s3_uri,
            "bytes": png_bytes.len(),
            "provider_id": img.provider_id,
            "model": img.model,
            "latency_ms": img.latency_ms,
            "preview_url": format!("/api/v1/runs/{run_id}/cover")
        })),
    )
        .into_response()
}

async fn get_cover(State(st): State<GatewayState>, Path(run_id): Path<Uuid>) -> impl IntoResponse {
    let Some(seaweed) = &st.seaweed else {
        return (StatusCode::SERVICE_UNAVAILABLE, "seaweedfs not configured").into_response();
    };
    let key = format!("{}/covers/{run_id}.png", default_tenant_id());
    match seaweed.get_raw_object(&key).await {
        Ok(bytes) => {
            let ct = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
                "image/jpeg"
            } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
                "image/webp"
            } else {
                "image/png"
            };
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, ct)],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "cover not generated").into_response(),
    }
}

#[utoipa::path(get, path = "/api/v1/snapshots/{snapshot_id}/preview", responses((status = 200)))]
async fn preview_snapshot(State(st): State<GatewayState>, Path(snapshot_id): Path<Uuid>) -> impl IntoResponse {
    let Some(seaweed) = &st.seaweed else {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({ "error": "未配置 SEAWEEDFS_S3_URL" }))).into_response();
    };
    let Some((canonical_url, s3_uri, sha256, tier)) = st
        .pg
        .get_snapshot_uri(default_tenant_id(), snapshot_id)
        .await
        .ok()
        .flatten()
    else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "快照不存在" }))).into_response();
    };

    const MAX_PREVIEW_BYTES: usize = 256 * 1024;
    match seaweed.get_zstd_bounded(&s3_uri, MAX_PREVIEW_BYTES).await {
        Ok((bytes, truncated)) => {
            let mut body_val = serde_json::json!({
                "snapshot_id": snapshot_id,
                "canonical_url": canonical_url,
                "s3_bronze_uri": s3_uri,
                "content_sha256": sha256,
                "authority_tier": tier,
                "truncated": truncated,
                "byte_len": bytes.len(),
                "text": String::from_utf8_lossy(&bytes).chars().take(12_000).collect::<String>(),
            });
            let redaction = redaction::redact_json_value(&mut body_val);
            if let Some(obj) = body_val.as_object_mut() {
                obj.insert("redaction_summary".into(), serde_json::to_value(redaction).unwrap_or_default());
            }
            (StatusCode::OK, Json(body_val)).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[utoipa::path(get, path = "/api/v1/architecture/manifest", responses((status = 200)))]
async fn architecture_manifest() -> impl IntoResponse {
    let m = manifest::build_live_manifest();
    (StatusCode::OK, Json(m)).into_response()
}

#[utoipa::path(get, path = "/api/v1/health", responses((status = 200, body = HealthDto)))]
async fn health(State(st): State<GatewayState>) -> Json<HealthDto> {
    let ds_ok = st.router.has_ready_provider(ModelRole::Assist).await;
    let muse_ok = st.router.has_ready_provider(ModelRole::Image).await;
    Json(HealthDto {
        ok: true,
        service: "intel-gateway".into(),
        postgres_connected: true,
        clickhouse_enabled: st.ch.is_some(),
        deepseek_configured: ds_ok,
        muse2api_configured: muse_ok,
        freepublish_blocked: true,
    })
}

async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

#[utoipa::path(get, path = "/api/v1/command/overview", responses((status = 200)))]
async fn command_overview(State(st): State<GatewayState>) -> impl IntoResponse {
    match st.pg.fetch_full_dashboard_overview(default_tenant_id()).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[utoipa::path(post, path = "/api/v1/runs", request_body = CreateRunDto, responses((status = 202)))]
async fn start_run(State(st): State<GatewayState>, Json(body): Json<CreateRunDto>) -> impl IntoResponse {
    let title = body.title.trim().to_string();
    if title.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "选题标题不能为空" }))).into_response();
    }
    let mut client = match OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone()).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": format!("连接 orchestrator gRPC 失败：{e}") }))).into_response(),
    };
    let resp = client
        .start_workflow(StartWorkflowRequest {
            tenant_id: default_tenant_id().to_string(),
            topic_title: title.clone(),
            query: body.query.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| title.clone()),
            objective: body.objective.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| title.clone()),
            max_sources: body.max_sources.unwrap_or(5),
            budget: Some(ProtoBudget {
                max_turns: 16,
                max_tool_calls: 24,
                max_total_tokens: 250_000,
                max_cost_usd: 1.5,
            }),
            idempotency_key: Uuid::now_v7().to_string(),
            traceparent: new_traceparent(),
        })
        .await;
    match resp {
        Ok(r) => {
            let inner = r.into_inner();
            (StatusCode::ACCEPTED, Json(serde_json::json!({
                "run_id": inner.run_id,
                "topic_id": inner.topic_id,
                "status": inner.status
            }))).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.message() }))).into_response(),
    }
}

#[utoipa::path(get, path = "/api/v1/runs/{run_id}", responses((status = 200)))]
async fn get_run(State(st): State<GatewayState>, Path(run_id): Path<Uuid>) -> impl IntoResponse {
    let mut client = match OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone()).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    match client
        .get_workflow(GetWorkflowRequest {
            tenant_id: default_tenant_id().to_string(),
            run_id: run_id.to_string(),
        })
        .await
    {
        Ok(r) => {
            let parsed: serde_json::Value = serde_json::from_str(&r.into_inner().run_json).unwrap_or_default();
            (StatusCode::OK, Json(parsed)).into_response()
        }
        Err(e) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": e.message() }))).into_response(),
    }
}

#[utoipa::path(get, path = "/api/v1/runs/{run_id}/trace", responses((status = 200)))]
async fn get_run_trace(State(st): State<GatewayState>, Path(run_id): Path<Uuid>) -> impl IntoResponse {
    let mut trace = match st.pg.fetch_run_trace(default_tenant_id(), run_id).await {
        Ok(Some(v)) => v,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let nats_url = format!("{}/jsz?streams=true&consumers=true", st.nats_monitor_url.trim_end_matches('/'));
    let nats_info = match st.http.get(&nats_url).timeout(Duration::from_millis(1500)).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<serde_json::Value>().await {
            Ok(raw) => {
                let mut streams = Vec::new();
                if let Some(arr) = raw.pointer("/account_details/0/stream_detail").and_then(|v| v.as_array()) {
                    for s in arr {
                        let consumers: Vec<serde_json::Value> = s
                            .get("consumer_detail")
                            .and_then(|v| v.as_array())
                            .map(|cs| {
                                cs.iter()
                                    .map(|c| serde_json::json!({
                                        "name": c["name"],
                                        "delivered": c.pointer("/delivered/stream_seq"),
                                        "ack_floor": c.pointer("/ack_floor/stream_seq"),
                                        "num_ack_pending": c["num_ack_pending"],
                                        "num_redelivered": c["num_redelivered"],
                                        "num_pending": c["num_pending"],
                                    }))
                                    .collect()
                            })
                            .unwrap_or_default();
                        streams.push(serde_json::json!({
                            "name": s["name"],
                            "messages": s.pointer("/state/messages"),
                            "bytes": s.pointer("/state/bytes"),
                            "consumers": consumers,
                        }));
                    }
                }
                serde_json::json!({
                    "available": true,
                    "streams": streams,
                    "total_messages": raw["messages"],
                    "total_bytes": raw["bytes"],
                })
            }
            Err(e) => serde_json::json!({ "available": false, "error": e.to_string() }),
        },
        Ok(resp) => serde_json::json!({ "available": false, "error": format!("HTTP {}", resp.status()) }),
        Err(e) => serde_json::json!({ "available": false, "error": e.to_string() }),
    };

    if let Some(obj) = trace.as_object_mut() {
        let mut total_masked = 0usize;
        let mut cats = std::collections::BTreeSet::new();
        if let Some(arr) = obj.get_mut("outbox_events").and_then(|v| v.as_array_mut()) {
            for item in arr.iter_mut() {
                if let Some(payload) = item.get_mut("payload") {
                    let s = redaction::redact_json_value(payload);
                    total_masked += s.masked_count;
                    cats.extend(s.categories);
                }
            }
        }
        if let Some(arr) = obj.get_mut("audits").and_then(|v| v.as_array_mut()) {
            for item in arr.iter_mut() {
                if let Some(payload) = item.get_mut("payload") {
                    let s = redaction::redact_json_value(payload);
                    total_masked += s.masked_count;
                    cats.extend(s.categories);
                }
            }
        }
        obj.insert(
            "redaction_summary".into(),
            serde_json::json!({
                "masked_count": total_masked,
                "categories": cats.into_iter().collect::<Vec<_>>(),
                "mode": "server_side_regex_and_key_filter",
            }),
        );
        obj.insert("nats".into(), nats_info);
        let ds_ok = st.router.has_ready_provider(ModelRole::Assist).await;
        let muse_ok = st.router.has_ready_provider(ModelRole::Image).await;
        obj.insert(
            "gateway".into(),
            serde_json::json!({
                "service": "intel-gateway",
                "postgres_connected": true,
                "clickhouse_enabled": st.ch.is_some(),
                "deepseek_configured": ds_ok,
                "muse2api_configured": muse_ok,
                "freepublish_blocked": true,
                "orchestrator_grpc_url": st.orchestrator_grpc_url,
            }),
        );
    }
    (StatusCode::OK, Json(trace)).into_response()
}

#[utoipa::path(post, path = "/api/v1/runs/{run_id}/fork", request_body = ForkDto, responses((status = 202)))]
async fn fork_run(State(st): State<GatewayState>, Path(run_id): Path<Uuid>, Json(body): Json<ForkDto>) -> impl IntoResponse {
    let mut client = match OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone()).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    match client
        .fork_from_bundle(ForkFromBundleRequest {
            tenant_id: default_tenant_id().to_string(),
            source_run_id: run_id.to_string(),
            editorial_feedback: body.editorial_feedback,
        })
        .await
    {
        Ok(r) => {
            let i = r.into_inner();
            (StatusCode::ACCEPTED, Json(serde_json::json!({
                "run_id": i.run_id,
                "topic_id": i.topic_id,
                "status": i.status
            }))).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e.message() }))).into_response(),
    }
}

#[utoipa::path(put, path = "/api/v1/runs/{run_id}/article", request_body = UpdateArticleDto, responses((status = 200)))]
async fn update_article(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    Json(body): Json<UpdateArticleDto>,
) -> impl IntoResponse {
    let clean_md = body.markdown.trim().to_string();
    if clean_md.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "正文不能为空" }))).into_response();
    }
    let mut run = match st.pg.get_run(run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "任务不存在" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let title = body
        .title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            clean_md
                .lines()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim_start_matches('#').trim().to_string())
        })
        .unwrap_or_else(|| "未命名文章".into());

    let (valid_citations, invalid_citations, citation_coverage) = if let Some(bundle) = &run.evidence_bundle {
        let audit = audit_article_citations(&clean_md, bundle);
        (audit.valid_refs, audit.invalid_refs, audit.coverage)
    } else {
        (Vec::new(), Vec::new(), 1.0)
    };
    let article_id = run.article.as_ref().map(|a| a.id).unwrap_or_else(Uuid::now_v7);
    let new_hash = sha256_hex(clean_md.as_bytes());
    run.article = Some(ArticleDraft {
        id: article_id,
        run_id: run.id,
        topic_id: run.topic_id,
        title,
        markdown: clean_md,
        article_sha256: new_hash.clone(),
        valid_citations,
        invalid_citations,
        citation_coverage,
        created_at: Utc::now(),
    });
    run.status = "awaiting_human_approval".into();
    run.updated_at = Utc::now();

    if let Err(e) = st.pg.upsert_run(&run).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
    }
    let _ = st
        .pg
        .append_audit_chain(
            run.tenant_id,
            "editor_assistant",
            "article_edited_rehash",
            article_id,
            serde_json::json!({ "article_sha256": new_hash }),
        )
        .await;
    (StatusCode::OK, Json(run)).into_response()
}

#[utoipa::path(post, path = "/api/v1/runs/{run_id}/approval", request_body = ApprovalDto, responses((status = 200)))]
async fn decide_approval(State(st): State<GatewayState>, Path(run_id): Path<Uuid>, Json(body): Json<ApprovalDto>) -> impl IntoResponse {
    let mut client = match OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone()).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    match client
        .submit_human_approval(HumanApprovalRequest {
            tenant_id: default_tenant_id().to_string(),
            run_id: run_id.to_string(),
            approver_user_id: body.approver_user_id,
            approved: body.approved,
            comment: body.comment.unwrap_or_default(),
        })
        .await
    {
        Ok(r) => {
            let i = r.into_inner();
            (StatusCode::OK, Json(serde_json::json!({
                "run_status": i.run_status,
                "draft_id": i.draft_id,
                "publish_mode": i.publish_mode,
                "audit_entry_hash": i.audit_entry_hash,
            }))).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e.message() }))).into_response(),
    }
}

/// Real gRPC-to-SSE bridge streaming AG-UI 1.0 frames from `intel-orchestrator`.
async fn stream_run_events(
    State(st): State<GatewayState>,
    Path(run_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    let last_event_seq: u64 = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut client = OrchestratorServiceClient::connect(st.orchestrator_grpc_url.clone())
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let grpc_stream = client
        .stream_run_events(StreamRunEventsRequest {
            tenant_id: default_tenant_id().to_string(),
            run_id: run_id.to_string(),
            last_event_seq,
        })
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .into_inner();

    let sse = grpc_stream.filter_map(|item| match item {
        Ok(frame) => {
            let data = serde_json::json!({
                "seq": frame.seq,
                "run_id": frame.run_id,
                "event_type": frame.event_type,
                "node_id": frame.node_id,
                "message": frame.message,
                "payload": serde_json::from_str::<serde_json::Value>(&frame.payload_json).unwrap_or_default(),
                "emitted_at_ms": frame.emitted_at_ms,
            })
            .to_string();
            Some(Ok(Event::default().id(frame.seq.to_string()).event(frame.event_type).data(data)))
        }
        Err(_) => None,
    });
    Ok(Sse::new(sse).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

/// Real streaming assistant grounded in PostgreSQL 18 evidence & optional DeepSeek live web search.
async fn assistant_chat(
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
async fn mcp_endpoint(State(st): State<GatewayState>, Json(req): Json<serde_json::Value>) -> Json<serde_json::Value> {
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
async fn ws_command(ws: WebSocketUpgrade, State(st): State<GatewayState>) -> impl IntoResponse {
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    settings::load_dotenv_into_process();
    obs_telemetry::init_json_tracing("intel-gateway");
    let pg = Arc::new(PostgresStore::connect_from_env().await?);
    let seaweed = SeaweedFsStore::from_env().ok().map(Arc::new);
    let ch = ClickHouseClient::from_env().ok().map(Arc::new);
    let router = ModelRouter::from_env();
    let nats = match NatsBus::connect_from_env().await {
        Ok(bus) => {
            router.spawn_hot_reload_watcher(bus.clone());
            Some(bus)
        }
        Err(e) => {
            tracing::warn!(error = %e, "intel-gateway NATS connect failed; config broadcast disabled");
            None
        }
    };
    let deepseek = Arc::new(tokio::sync::RwLock::new(
        router
            .active_provider_spec("deepseek")
            .await
            .and_then(|(spec, key)| {
                let m = spec
                    .models
                    .iter()
                    .find(|m| m.enabled && m.purpose == "chat")
                    .map(|m| m.id.clone())
                    .unwrap_or_else(|| "deepseek-chat".into());
                DeepSeekClient::from_parts(spec.base_url, key, m, "deepseek-chat".into())
                    .ok()
                    .map(Arc::new)
            })
            .or_else(|| DeepSeekClient::from_env().ok().map(Arc::new)),
    ));
    let orchestrator_grpc_url = std::env::var("ORCHESTRATOR_GRPC_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:50052".into());
    let nats_monitor_url = std::env::var("NATS_MONITOR_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:8222".into());
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()?;

    let state = GatewayState {
        pg,
        seaweed,
        ch,
        nats,
        router,
        deepseek,
        http,
        nats_monitor_url,
        orchestrator_grpc_url,
    };

    let api = Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/settings", get(get_settings).put(put_settings))
        .route("/api/v1/settings/test", post(test_settings))
        .route("/api/v1/settings/providers", put(save_provider_handler).delete(delete_provider_handler))
        .route("/api/v1/settings/providers/probe", post(probe_provider_handler))
        .route("/api/v1/settings/roles", get(get_roles_handler).put(update_roles_handler))
        .route("/openapi.json", get(openapi_json))
        .route("/api/v1/architecture/manifest", get(architecture_manifest))
        .route("/api/v1/snapshots/{snapshot_id}/preview", get(preview_snapshot))
        .route("/api/v1/runs/{run_id}/derive", post(derive_platform))
        .route("/api/v1/runs/{run_id}/cover", post(generate_cover).get(get_cover))
        .route("/api/v1/command/overview", get(command_overview))
        .route("/api/v1/runs", post(start_run))
        .route("/api/v1/runs/{run_id}", get(get_run))
        .route("/api/v1/runs/{run_id}/trace", get(get_run_trace))
        .route("/api/v1/runs/{run_id}/fork", post(fork_run))
        .route("/api/v1/runs/{run_id}/article", put(update_article))
        .route("/api/v1/runs/{run_id}/approval", post(decide_approval))
        .route("/api/v1/runs/{run_id}/stream", get(stream_run_events))
        .route("/api/v1/assistant/chat", post(assistant_chat))
        .route("/mcp", post(mcp_endpoint))
        .route("/ws/command", get(ws_command))
        .with_state(state);

    let web_dist = PathBuf::from("web/dist");
    let cors = CorsLayer::new().allow_origin(Any).allow_methods(Any).allow_headers(Any);
    let no_cache_html = axum::middleware::from_fn(|req: axum::extract::Request, next: axum::middleware::Next| async move {
        let mut resp = next.run(req).await;
        let is_html = resp
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/html"));
        if is_html {
            resp.headers_mut().insert(
                axum::http::header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("no-cache, no-store, must-revalidate"),
            );
        }
        resp
    });
    let app = if web_dist.join("index.html").exists() {
        api.fallback_service(
            ServeDir::new(&web_dist).not_found_service(ServeFile::new(web_dist.join("index.html"))),
        )
        .layer(no_cache_html)
        .layer(cors)
    } else {
        api.layer(cors)
    };

    let addr: SocketAddr = std::env::var("GATEWAY_BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8088".into())
        .parse()?;
    tracing::info!(%addr, "intel-gateway BFF starting");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
