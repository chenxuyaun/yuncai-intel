use chrono::Utc;
use contracts_proto::intel::v1::{
    ingestion_service_server::{IngestionService, IngestionServiceServer},
    FetchUrlRequest, FetchUrlResponse, IngestedSnapshotRef, SearchAndIngestRequest,
    SearchAndIngestResponse,
};
use domain_core::{canonicalize_url, RawSnapshot, SourceAuthorityTier, Topic};
use infra_deepseek::DeepSeekClient;
use infra_model_router::ModelRouter;
use infra_nats::NatsBus;
use infra_postgres::PostgresStore;
use infra_seaweedfs::SeaweedFsStore;
use ports::{FetchPort, KnowledgeStorePort, SearchPort, SnapshotStorePort};
use shared_kernel::sha256_hex;
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tonic::{transport::Server, Request, Response, Status};
use uuid::Uuid;

struct IngestorSvc {
    router: ModelRouter,
    fallback_deepseek: Option<Arc<DeepSeekClient>>,
    seaweed: Arc<SeaweedFsStore>,
    pg: Arc<PostgresStore>,
}

impl IngestorSvc {
    async fn current_search_client(&self) -> Result<Arc<DeepSeekClient>, Status> {
        if let Some((spec, key)) = self.router.active_provider_spec("deepseek").await
            && let Ok(c) = DeepSeekClient::from_parts(
                spec.base_url,
                key,
                spec.models
                    .iter()
                    .find(|m| m.enabled && m.purpose == "chat")
                    .map(|m| m.id.clone())
                    .unwrap_or_else(|| "deepseek-chat".into()),
                "deepseek-chat".into(),
            )
        {
            return Ok(Arc::new(c));
        }
        self.fallback_deepseek
            .clone()
            .ok_or_else(|| Status::unavailable("未配置可用 DeepSeek Search/Fetch 凭证"))
    }
}

#[tonic::async_trait]
impl IngestionService for IngestorSvc {
    async fn search_and_ingest(
        &self,
        request: Request<SearchAndIngestRequest>,
    ) -> Result<Response<SearchAndIngestResponse>, Status> {
        let req = request.into_inner();
        let tenant_id = Uuid::parse_str(&req.tenant_id)
            .map_err(|e| Status::invalid_argument(format!("tenant_id 无效：{e}")))?;
        let topic_id = Uuid::parse_str(&req.topic_id)
            .map_err(|e| Status::invalid_argument(format!("topic_id 无效：{e}")))?;

        self.pg
            .upsert_topic(&Topic {
                id: topic_id,
                tenant_id,
                title: req.query.clone(),
                query: req.query.clone(),
                created_at: Utc::now(),
            })
            .await
            .map_err(|e| Status::internal(e.to_string()))?;

        let search_client = self.current_search_client().await?;
        let hits = search_client
            .search(&req.query, req.max_sources.clamp(1, 20) as usize)
            .await
            .map_err(|e| Status::unavailable(e.to_string()))?;

        let mut seen_urls = HashSet::new();
        let mut out = Vec::new();
        let mut duplicates = 0u32;

        for hit in hits {
            let canon = canonicalize_url(&hit.url);
            if !seen_urls.insert(canon.clone()) {
                duplicates += 1;
                continue;
            }
            let body = hit.content.unwrap_or_else(|| hit.snippet.clone());
            if body.trim().chars().count() < 20 {
                continue;
            }
            let hash = sha256_hex(body.as_bytes());
            let s3_uri = self
                .seaweed
                .put_zstd(tenant_id, &hash, body.as_bytes())
                .await
                .map_err(|e| Status::internal(e.to_string()))?;
            let tier = SourceAuthorityTier::classify_url(&canon);
            let snap = RawSnapshot {
                id: Uuid::now_v7(),
                tenant_id,
                canonical_url: canon.clone(),
                content_sha256: hash.clone(),
                s3_bronze_uri: s3_uri.clone(),
                source_provider: hit.provider.clone(),
                authority_tier: tier,
                published_at: None,
                fetched_at: Utc::now(),
            };
            let site_name = hit.site_name.clone().unwrap_or_else(|| "网页来源".into());
            let (saved, is_dup) = self
                .pg
                .insert_snapshot_with_outbox(&snap, topic_id, &hit.title, &site_name)
                .await
                .map_err(|e| Status::internal(e.to_string()))?;
            if is_dup {
                duplicates += 1;
            }
            out.push(IngestedSnapshotRef {
                snapshot_id: saved.id.to_string(),
                canonical_url: canon,
                title: hit.title,
                site_name,
                content_sha256: hash,
                s3_bronze_uri: s3_uri,
                authority_tier: tier as u32,
                source_provider: hit.provider,
            });
        }

        Ok(Response::new(SearchAndIngestResponse {
            snapshots: out,
            duplicate_count: duplicates,
        }))
    }

    async fn fetch_url(
        &self,
        request: Request<FetchUrlRequest>,
    ) -> Result<Response<FetchUrlResponse>, Status> {
        let req = request.into_inner();
        let tenant_id = Uuid::parse_str(&req.tenant_id)
            .map_err(|e| Status::invalid_argument(format!("tenant_id 无效：{e}")))?;
        let topic_id = Uuid::parse_str(&req.topic_id)
            .map_err(|e| Status::invalid_argument(format!("topic_id 无效：{e}")))?;
        let fetch_client = self.current_search_client().await?;
        let fetched = fetch_client
            .fetch(&req.url)
            .await
            .map_err(|e| Status::permission_denied(e.to_string()))?;
        let hash = sha256_hex(&fetched.raw_bytes);
        let s3_uri = self
            .seaweed
            .put_zstd(tenant_id, &hash, &fetched.raw_bytes)
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        let tier = SourceAuthorityTier::classify_url(&fetched.canonical_url);
        let title = fetched.title.unwrap_or_else(|| fetched.canonical_url.clone());
        let snap = RawSnapshot {
            id: Uuid::now_v7(),
            tenant_id,
            canonical_url: fetched.canonical_url.clone(),
            content_sha256: hash.clone(),
            s3_bronze_uri: s3_uri.clone(),
            source_provider: fetched.provider.clone(),
            authority_tier: tier,
            published_at: None,
            fetched_at: Utc::now(),
        };
        let (saved, _) = self
            .pg
            .insert_snapshot_with_outbox(&snap, topic_id, &title, "direct")
            .await
            .map_err(|e| Status::internal(e.to_string()))?;

        Ok(Response::new(FetchUrlResponse {
            snapshot: Some(IngestedSnapshotRef {
                snapshot_id: saved.id.to_string(),
                canonical_url: fetched.canonical_url,
                title,
                site_name: "direct".into(),
                content_sha256: hash,
                s3_bronze_uri: s3_uri,
                authority_tier: tier as u32,
                source_provider: fetched.provider,
            }),
            content_type: fetched.content_type,
            raw_bytes: fetched.raw_bytes.len() as u64,
        }))
    }
}

/// Real Transactional Outbox Relay: PostgreSQL `FOR UPDATE SKIP LOCKED` -> NATS JetStream with `Nats-Msg-Id` dedup.
async fn run_outbox_relay(pg: Arc<PostgresStore>, nats: Arc<NatsBus>) {
    loop {
        match pg.claim_pending_outbox(32).await {
            Ok(events) => {
                for ev in events {
                    match nats.publish_dedup(&ev.subject, ev.id, &ev.payload_json).await {
                        Ok(()) => {
                            if let Err(e) = pg.mark_outbox_published(ev.id).await {
                                tracing::error!(event_id = %ev.id, error = %e, "mark_outbox_published failed");
                            }
                        }
                        Err(e) => {
                            tracing::warn!(event_id = %ev.id, attempts = ev.attempts, error = %e, "outbox publish retry");
                            if let Err(ie) = pg.increment_outbox_attempt(ev.id).await {
                                tracing::error!(event_id = %ev.id, error = %ie, "increment_outbox_attempt failed");
                            }
                        }
                    }
                }
            }
            Err(e) => tracing::error!(error = %e, "outbox relay poll error"),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    obs_telemetry::init_json_tracing("intel-ingestor");
    let fallback_deepseek = DeepSeekClient::from_env().ok().map(Arc::new);
    let router = ModelRouter::from_env();
    let seaweed = Arc::new(SeaweedFsStore::from_env()?);
    seaweed.ensure_bucket().await?;
    let pg = Arc::new(PostgresStore::connect_from_env().await?);
    let nats = Arc::new(NatsBus::connect_from_env().await?);
    router.spawn_hot_reload_watcher((*nats).clone());

    tokio::spawn(run_outbox_relay(pg.clone(), nats));

    let addr: SocketAddr = std::env::var("INGESTOR_BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:50051".into())
        .parse()?;
    tracing::info!(%addr, "intel-ingestor gRPC server starting");
    Server::builder()
        .add_service(IngestionServiceServer::new(IngestorSvc {
            router,
            fallback_deepseek,
            seaweed,
            pg,
        }))
        .serve(addr)
        .await?;
    Ok(())
}
