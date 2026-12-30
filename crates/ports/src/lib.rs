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

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub static_system_prefix: String,
    pub user_prompt: String,
    pub temperature: f32,
    pub json_mode: bool,
    pub prefer_pro: bool,
}

#[derive(Debug, Clone)]
pub struct LlmResponse {
    pub content: String,
    pub model: String,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DraftReceipt {
    pub channel: String,
    pub media_id: String,
    pub mode: String,
    pub uploaded_images: usize,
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
