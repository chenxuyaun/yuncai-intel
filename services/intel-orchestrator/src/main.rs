mod pipeline;
mod service;
mod workflows;

use contracts_proto::intel::v1::orchestrator_service_server::OrchestratorServiceServer;
use infra_model_router::ModelRouter;
use infra_nats::{NatsBus, SUBJECT_RUN_CANCEL};
use infra_postgres::PostgresStore;
use infra_seaweedfs::SeaweedFsStore;
use infra_wechat::WeChatDraftPublisher;
use service::OrchestratorSvc;
use shared_kernel::ApprovalAuthority;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use tokio::sync::{broadcast, watch, RwLock};
use tokio_stream::StreamExt;
use tonic::transport::Server;
use uuid::Uuid;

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
    let active_cancels: Arc<RwLock<HashMap<Uuid, watch::Sender<bool>>>> =
        Arc::new(RwLock::new(HashMap::new()));

    // Cooperative run cancellation subscriber on Core NATS (`intel.control.run.cancel.v1`).
    {
        let nats_sub = nats.clone();
        let cancels = active_cancels.clone();
        tokio::spawn(async move {
            match nats_sub.subscribe_core(SUBJECT_RUN_CANCEL).await {
                Ok(mut sub) => {
                    tracing::info!(subject = SUBJECT_RUN_CANCEL, "orchestrator run-cancel listener active");
                    while let Some(msg) = sub.next().await {
                        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&msg.payload)
                            && let Some(rid) = val
                                .get("run_id")
                                .and_then(|v| v.as_str())
                                .and_then(|s| Uuid::parse_str(s).ok())
                            && let Some(tx_cancel) = cancels.read().await.get(&rid)
                        {
                            tracing::info!(run_id = %rid, "received user cancel signal via NATS");
                            let _ = tx_cancel.send(true);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "failed to subscribe to run-cancel control subject");
                }
            }
        });
    }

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
            active_cancels,
        }))
        .serve(addr)
        .await?;
    Ok(())
}
