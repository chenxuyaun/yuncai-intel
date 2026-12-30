use crate::settings;
use crate::state::GatewayState;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json},
};
use std::time::Duration;

pub async fn save_provider_handler(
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

pub async fn delete_provider_handler(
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

pub async fn get_roles_handler() -> impl IntoResponse {
    let cat = settings::load_catalog();
    Json(serde_json::json!({
        "config_version": cat.config_version,
        "role_bindings": cat.role_bindings,
    }))
}

pub async fn get_policy_handler() -> impl IntoResponse {
    let policy = settings::load_policy();
    let providers: Vec<serde_json::Value> = settings::load_providers()
        .into_iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "display_name": p.display_name,
                "provider_key": p.provider_key,
                "has_key": p.has_key,
            })
        })
        .collect();
    Json(serde_json::json!({
        "policy": policy,
        "search_candidates": providers,
    }))
}

pub async fn update_policy_handler(
    State(st): State<GatewayState>,
    Json(body): Json<infra_model_router::RuntimePolicy>,
) -> impl IntoResponse {
    match settings::save_policy(body) {
        Ok(policy) => {
            let cfg_ver = st.router.reload_from_disk().await;
            st.reload_deepseek_search().await;
            st.broadcast_config_updated(cfg_ver, None, "policy").await;
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "policy": policy,
                })),
            )
                .into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

pub async fn reset_policy_handler(State(st): State<GatewayState>) -> impl IntoResponse {
    match settings::reset_policy() {
        Ok(policy) => {
            let cfg_ver = st.router.reload_from_disk().await;
            st.reload_deepseek_search().await;
            st.broadcast_config_updated(cfg_ver, None, "policy").await;
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "policy": policy,
                })),
            )
                .into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

pub async fn update_roles_handler(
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
pub async fn probe_provider_handler(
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

pub async fn get_settings() -> Json<settings::SettingsView> {
    Json(settings::build_settings_view())
}

pub async fn put_settings(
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
            settings::merge_write_dotenv(&updates).map(|_| "已保存 DeepSeek 配置至本机 .env（已广播跨服务热更新）".to_string())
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

pub async fn test_settings(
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
