use uuid::Uuid;

pub fn init_json_tracing(service_name: &'static str) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .json()
        .with_target(true)
        .with_current_span(true)
        .init();
    tracing::info!(service = service_name, "structured telemetry initialized");
}

/// Generates a W3C Trace Context `traceparent` header value for cross-service gRPC/NATS propagation.
pub fn new_traceparent() -> String {
    let trace_id = Uuid::now_v7().simple().to_string();
    let span_id = &Uuid::now_v7().simple().to_string()[..16];
    format!("00-{trace_id}-{span_id}-01")
}
