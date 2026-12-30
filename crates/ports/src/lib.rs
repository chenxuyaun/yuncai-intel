use async_trait::async_trait;
use domain_core::{
    CleanedDocument, ContradictionRecord, DocumentChunk, EntityRelation, RawSnapshot, SearchHit,
    StructuredClaim, StructuredEntity, StructuredMetric, Topic, WorkflowRun,
};
use serde::{Deserialize, Serialize};
use shared_kernel::HumanApprovalToken;
use thiserror::Error;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum PortError {
    #[error("上游服务错误：{0}")]
    Upstream(String),
    #[error("安全策略拦截：{0}")]
    SecurityBlocked(String),
    #[error("缺少必要凭证或配置：{0}")]
    MissingConfig(String),
    #[error("数据库/存储错误：{0}")]
    Storage(String),
    #[error("资源不存在：{0}")]
    NotFound(String),
    #[error("预算熔断：{0}")]
    BudgetExceeded(String),
}

#[derive(Debug, Clone)]
pub struct FetchedDocument {
    pub canonical_url: String,
    pub content_type: String,
    pub raw_bytes: Vec<u8>,
    pub title: Option<String>,
    pub provider: String,
}

/// Capability role for model routing, replacing `prefer_pro: bool`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRole {
    /// High-throughput structured extraction (`intel-decomposer`).
    Extract,
    /// Streaming long-form drafting (`intel-orchestrator`).
    Draft,
    /// Claim verification / contradiction checking.
    Verify,
    /// Gateway interactive assistant / derivative rewrites.
    Assist,
    /// Cover & illustration generation (`ImageGenPort`).
    Image,
}

impl Default for ModelRole {
    fn default() -> Self {
        Self::Assist
    }
}

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub role: ModelRole,
    pub static_system_prefix: String,
    pub user_prompt: String,
    pub temperature: f32,
    pub json_mode: bool,
    pub prefer_pro: bool,
}

#[derive(Debug, Clone)]
pub struct LlmResponse {
    pub content: String,
    pub provider_id: String,
    pub model: String,
    pub latency_ms: u64,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub pricing_unknown: bool,
    pub used_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct ImageGenRequest {
    pub prompt: String,
    pub size: String,
    pub style_hint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ImageGenResult {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub provider_id: String,
    pub model: String,
    pub latency_ms: u64,
    pub estimated_cost_usd: f64,
    pub pricing_unknown: bool,
}

#[async_trait]
pub trait ImageGenPort: Send + Sync {
    async fn generate(&self, req: ImageGenRequest) -> Result<ImageGenResult, PortError>;
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DraftReceipt {
    pub channel: String,
    pub media_id: String,
    pub mode: String,
    pub uploaded_images: usize,
    #[serde(default)]
    pub cover_source: Option<String>,
}

#[async_trait]
pub trait SearchPort: Send + Sync {
    async fn search(&self, query: &str, count: usize) -> Result<Vec<SearchHit>, PortError>;
}

#[async_trait]
pub trait FetchPort: Send + Sync {
    async fn fetch(&self, url: &str) -> Result<FetchedDocument, PortError>;
}

#[async_trait]
pub trait LlmPort: Send + Sync {
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, PortError>;
    async fn complete_stream(
        &self,
        req: LlmRequest,
        on_delta: &(dyn Fn(String) + Send + Sync),
    ) -> Result<LlmResponse, PortError>;
}

#[async_trait]
pub trait SnapshotStorePort: Send + Sync {
    async fn put_zstd(&self, tenant_id: Uuid, sha256: &str, raw_bytes: &[u8]) -> Result<String, PortError>;
    async fn get_zstd(&self, uri: &str) -> Result<Vec<u8>, PortError>;
}

#[async_trait]
pub trait PublisherPort: Send + Sync {
    /// Physically restricted to draft box operations ONLY (`/cgi-bin/draft/add` + `/cgi-bin/media/uploadimg`).
    /// Mass-send or `freepublish` endpoints MUST NOT exist anywhere in this port or its adapters.
    async fn push_wechat_draft_only(
        &self,
        title: &str,
        author: &str,
        markdown: &str,
        article_sha256: &str,
        approval: &HumanApprovalToken,
    ) -> Result<DraftReceipt, PortError>;

    /// Draft-only push that uploads a custom generated cover image when supplied,
    /// falling back to the cached default geometric cover otherwise.
    async fn push_wechat_draft_with_cover(
        &self,
        title: &str,
        author: &str,
        markdown: &str,
        article_sha256: &str,
        approval: &HumanApprovalToken,
        _cover_bytes: Option<&[u8]>,
    ) -> Result<DraftReceipt, PortError> {
        self.push_wechat_draft_only(title, author, markdown, article_sha256, approval)
            .await
    }
}

#[derive(Debug, Clone)]
pub struct ExtractionBatch {
    pub entities: Vec<StructuredEntity>,
    pub metrics: Vec<StructuredMetric>,
    pub claims: Vec<StructuredClaim>,
    pub relations: Vec<EntityRelation>,
    pub contradictions: Vec<ContradictionRecord>,
}

#[async_trait]
pub trait KnowledgeStorePort: Send + Sync {
    async fn upsert_topic(&self, topic: &Topic) -> Result<(), PortError>;
    async fn insert_snapshot_with_outbox(&self, snap: &RawSnapshot, topic_id: Uuid, title: &str, site_name: &str) -> Result<(RawSnapshot, bool), PortError>;
    async fn insert_document_with_chunks(&self, doc: &CleanedDocument, chunks: &[DocumentChunk]) -> Result<(), PortError>;
    async fn insert_extractions_with_outbox(&self, tenant_id: Uuid, topic_id: Uuid, batch: &ExtractionBatch) -> Result<(), PortError>;
    async fn upsert_run(&self, run: &WorkflowRun) -> Result<(), PortError>;
    async fn get_run(&self, run_id: Uuid) -> Result<Option<WorkflowRun>, PortError>;
}
