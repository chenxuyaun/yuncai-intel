mod pipeline;
mod service;
mod workflows;

use contracts_proto::intel::v1::orchestrator_service_server::OrchestratorServiceServer;
use infra_model_router::ModelRouter;
use infra_nats::NatsBus;
use infra_postgres::PostgresStore;
use infra_seaweedfs::SeaweedFsStore;
use infra_wechat::WeChatDraftPublisher;
use service::OrchestratorSvc;
use shared_kernel::ApprovalAuthority;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use tokio::sync::broadcast;
use tonic::transport::Server;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    obs_telemetry::init_json_tracing("intel-orchestrator");
    let pg = Arc::new(PostgresStore::connect_from_env().await?);

    // Startup recovery scan: mark in-flight runs orphaned by a prior restart as `interrupted`.
    match pg
        .mark_stale_active_runs_interrupted("服务重启，执行被中断（可一键重试恢复）")
        .await
    {
        Ok(ids) if !ids.is_empty() => {
            tracing::warn!(
                count = ids.len(),
                run_ids = ?ids,
                "startup recovery marked stale active workflow runs as interrupted"
            );
        }
        Ok(_) => {
            tracing::info!("startup recovery scan clean: no stale active runs found");
        }
        Err(e) => {
            tracing::warn!(error = %e, "startup recovery scan failed; continuing boot");
        }
    }

    let nats = Arc::new(NatsBus::connect_from_env().await?);
    let router = Arc::new(ModelRouter::from_env());
    router.spawn_hot_reload_watcher((*nats).clone());
    let authority = Arc::new(ApprovalAuthority::from_env_or_file(Path::new(".secrets/ed25519.key"))?);
    let seaweed = SeaweedFsStore::from_env().ok().map(Arc::new);
    let wechat = match WeChatDraftPublisher::from_env(authority.clone()) {
        Ok(w) => {
            tracing::info!("WeChat draft-only adapter enabled");
            Some(Arc::new(w))
        }
        Err(e) => {
            tracing::warn!(reason = %e, "WeChat draft-only adapter disabled (approval push will fail honestly until configured)");
            None
        }
    };
    let ingestor_url = std::env::var("INGESTOR_GRPC_URL").unwrap_or_else(|_| "http://127.0.0.1:50051".into());
    let (tx, _) = broadcast::channel(2048);

    let addr: SocketAddr = std::env::var("ORCHESTRATOR_BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:50052".into())
        .parse()?;
    tracing::info!(%addr, %ingestor_url, "intel-orchestrator gRPC server starting");
    Server::builder()
        .add_service(OrchestratorServiceServer::new(OrchestratorSvc {
            pg,
            nats,
            router,
            authority,
            seaweed,
            wechat,
            ingestor_url,
            tx,
            seq: AtomicU64::new(1),
        }))
        .serve(addr)
        .await?;
    Ok(())
}
