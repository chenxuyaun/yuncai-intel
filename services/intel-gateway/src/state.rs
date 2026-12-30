use infra_clickhouse::ClickHouseClient;
use infra_deepseek::DeepSeekClient;
use infra_model_router::{ConfigUpdatedEvent, ModelRouter};
use infra_nats::{NatsBus, SUBJECT_MODELS_CONFIG_UPDATED};
use infra_postgres::PostgresStore;
use infra_seaweedfs::SeaweedFsStore;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone)]
pub struct GatewayState {
    pub pg: Arc<PostgresStore>,
    pub seaweed: Option<Arc<SeaweedFsStore>>,
    pub ch: Option<Arc<ClickHouseClient>>,
    pub nats: Option<NatsBus>,
    pub router: ModelRouter,
    pub deepseek: Arc<tokio::sync::RwLock<Option<Arc<DeepSeekClient>>>>,
    pub http: reqwest::Client,
    pub nats_monitor_url: String,
    pub orchestrator_grpc_url: String,
}

impl GatewayState {
    pub async fn reload_deepseek_search(&self) {
        let next = self
            .router
            .active_search_provider_spec(None)
            .await
            .and_then(|(spec, key)| DeepSeekClient::from_parts(spec.base_url, key).ok().map(Arc::new));
        *self.deepseek.write().await = next;
    }

    pub async fn broadcast_config_updated(&self, version: u64, provider_id: Option<String>, action: &str) {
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
pub struct HealthDto {
    pub ok: bool,
    pub service: String,
    pub postgres_connected: bool,
    pub clickhouse_enabled: bool,
    pub deepseek_configured: bool,
    pub muse2api_configured: bool,
    pub freepublish_blocked: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateRunDto {
    pub title: String,
    pub query: Option<String>,
    pub objective: Option<String>,
    pub max_sources: Option<u32>,
    #[serde(default)]
    pub workflow_kind: Option<String>,
    #[serde(default)]
    pub input: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ApprovalDto {
    pub approver_user_id: String,
    pub approved: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ForkDto {
    pub editorial_feedback: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateArticleDto {
    pub title: Option<String>,
    pub markdown: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct AssistantMsgDto {
    pub role: String,
    pub content: String,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AssistantChatDto {
    pub run_id: Option<Uuid>,
    pub message: String,
    #[serde(default)]
    pub history: Vec<AssistantMsgDto>,
    #[serde(default)]
    pub search_web: bool,
    #[serde(default = "default_true")]
    pub execute_tools: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DeriveDto {
    pub platform: String, // "xiaohongshu" | "x_thread"
    pub tone: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CoverDto {
    pub prompt: Option<String>,
    pub size: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReviseDto {
    pub extra_note: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct IllustrationDto {
    pub prompt: Option<String>,
    pub alt: Option<String>,
    pub size: Option<String>,
    pub append_to_article: Option<bool>,
    pub insert_after_section: Option<usize>,
}
