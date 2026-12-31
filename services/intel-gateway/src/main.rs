mod actions;
mod actions_ext;
mod auth;
mod manifest;
mod redaction;
mod routes_assistant;
mod routes_edit;
mod routes_runs;
mod routes_settings;
mod settings;
mod state;

use axum::{
    routing::{get, post, put},
    Router,
};
use infra_clickhouse::ClickHouseClient;
use infra_deepseek::DeepSeekClient;
use infra_model_router::ModelRouter;
use infra_nats::NatsBus;
use infra_postgres::PostgresStore;
use infra_seaweedfs::SeaweedFsStore;
use state::GatewayState;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tower_http::services::{ServeDir, ServeFile};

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
            .active_search_provider_spec(None)
            .await
            .and_then(|(spec, key)| DeepSeekClient::from_parts(spec.base_url, key).ok().map(Arc::new))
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
        .route("/api/v1/health", get(routes_runs::health))
        .route("/api/v1/settings", get(routes_settings::get_settings).put(routes_settings::put_settings))
        .route("/api/v1/settings/test", post(routes_settings::test_settings))
        .route("/api/v1/settings/providers", put(routes_settings::save_provider_handler).delete(routes_settings::delete_provider_handler))
        .route("/api/v1/settings/providers/probe", post(routes_settings::probe_provider_handler))
        .route("/api/v1/settings/roles", get(routes_settings::get_roles_handler).put(routes_settings::update_roles_handler))
        .route("/api/v1/settings/policy", get(routes_settings::get_policy_handler).put(routes_settings::update_policy_handler))
        .route("/api/v1/settings/policy/reset", post(routes_settings::reset_policy_handler))
        .route("/openapi.json", get(routes_runs::openapi_json))
        .route("/api/v1/architecture/manifest", get(routes_runs::architecture_manifest))
        .route("/api/v1/workflows", get(routes_runs::list_workflows))
        .route("/api/v1/snapshots/{snapshot_id}/preview", get(routes_runs::preview_snapshot))
        .route("/api/v1/runs/{run_id}/derive", post(routes_runs::derive_platform))
        .route("/api/v1/runs/{run_id}/cover", post(routes_runs::generate_cover).get(routes_runs::get_cover))
        .route("/api/v1/runs/{run_id}/illustrations", post(routes_runs::generate_illustration))
        .route("/api/v1/runs/{run_id}/illustrations/{image_id}", get(routes_runs::get_illustration))
        .route("/api/v1/runs/{run_id}/illustrations/{image_id}/regenerate", post(routes_edit::regenerate_illustration))
        .route("/api/v1/runs/{run_id}/studio-images/{image_id}", get(routes_runs::get_studio_image))
        .route("/api/v1/runs/{run_id}/studio-images/{image_id}/regenerate", post(routes_edit::regenerate_studio_image))
        .route("/api/v1/runs/{run_id}/studio-images/fill-slot", post(routes_edit::fill_studio_slot))
        .route("/api/v1/runs/{run_id}/messages", get(routes_edit::get_run_messages))
        .route("/api/v1/runs/{run_id}/article/revisions", get(routes_edit::list_article_revisions))
        .route("/api/v1/runs/{run_id}/article/patch-block", post(routes_edit::patch_article_block))
        .route("/api/v1/runs/{run_id}/article/undo", post(routes_edit::undo_article))
        .route("/api/v1/command/overview", get(routes_runs::command_overview))
        .route("/api/v1/runs", post(routes_runs::start_run))
        .route("/api/v1/runs/{run_id}", get(routes_runs::get_run))
        .route("/api/v1/runs/{run_id}/trace", get(routes_runs::get_run_trace))
        .route("/api/v1/runs/{run_id}/fork", post(routes_runs::fork_run))
        .route("/api/v1/runs/{run_id}/retry", post(routes_runs::retry_run))
        .route("/api/v1/runs/{run_id}/cancel", post(routes_runs::cancel_run))
        .route("/api/v1/runs/{run_id}/article", put(routes_runs::update_article))
        .route("/api/v1/runs/{run_id}/revise", post(routes_runs::revise_article))
        .route("/api/v1/runs/{run_id}/approval", post(routes_runs::decide_approval))
        .route("/api/v1/runs/{run_id}/stream", get(routes_runs::stream_run_events))
        .route("/api/v1/assistant/chat", post(routes_assistant::assistant_chat))
        .route("/mcp", post(routes_assistant::mcp_endpoint))
        .route("/ws/command", get(routes_assistant::ws_command))
        .with_state(state);

    let auth_layer = axum::middleware::from_fn(auth::gateway_auth_middleware);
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
    let cors = auth::cors_layer_from_env();
    let web_dist = PathBuf::from("web/dist");
    let app = if web_dist.join("index.html").exists() {
        api.fallback_service(
            ServeDir::new(&web_dist).not_found_service(ServeFile::new(web_dist.join("index.html"))),
        )
        .layer(auth_layer)
        .layer(no_cache_html)
        .layer(cors)
    } else {
        api.layer(auth_layer).layer(cors)
    };

    let auth_enabled = settings::read_env_value("GATEWAY_API_TOKEN").is_some();
    let addr: SocketAddr = std::env::var("GATEWAY_BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8088".into())
        .parse()?;
    tracing::info!(%addr, auth_enabled, "intel-gateway BFF starting");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
