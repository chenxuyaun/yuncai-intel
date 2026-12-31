use async_nats::jetstream::{
    self,
    consumer::{pull, AckPolicy},
    stream::{Config as StreamConfig, StorageType},
    Context as JetStreamContext,
};
use async_nats::HeaderMap;
use ports::PortError;
use std::time::Duration;
use uuid::Uuid;

pub const STREAM_RAW: &str = "STREAM_RAW";
pub const STREAM_KNOWLEDGE: &str = "STREAM_KNOWLEDGE";
pub const STREAM_AGUI: &str = "STREAM_AGUI";
pub const STREAM_DLQ: &str = "STREAM_DLQ";
/// Core NATS pub/sub subject (ephemeral, no secret payloads) for live model config reload.
pub const SUBJECT_MODELS_CONFIG_UPDATED: &str = "intel.config.models.updated.v1";
/// Core NATS control subject for cooperative run cancellation from gateway -> orchestrator.
pub const SUBJECT_RUN_CANCEL: &str = "intel.control.run.cancel.v1";

/// Real NATS JetStream bus with durable streams, `Nats-Msg-Id` deduplication,
/// Pull consumers, explicit DLQ routing after `MaxDeliver = 5`, and core pub/sub helpers.
#[derive(Clone)]
pub struct NatsBus {
    client: async_nats::Client,
    js: JetStreamContext,
}

impl NatsBus {
    pub async fn connect(nats_url: &str) -> Result<Self, PortError> {
        let client = async_nats::connect(nats_url)
            .await
            .map_err(|e| PortError::Upstream(format!("连接 NATS 失败：{e}")))?;
        let js = jetstream::new(client.clone());
        let bus = Self { client, js };
        bus.ensure_streams().await?;
        Ok(bus)
    }

    pub fn client(&self) -> &async_nats::Client {
        &self.client
    }

    pub async fn publish_core_json(
        &self,
        subject: &str,
        payload_json: &serde_json::Value,
    ) -> Result<(), PortError> {
        let bytes = serde_json::to_vec(payload_json).map_err(|e| PortError::Upstream(e.to_string()))?;
        self.client
            .publish(subject.to_string(), bytes.into())
            .await
            .map_err(|e| PortError::Upstream(format!("NATS core publish {subject} 失败：{e}")))?;
        let _ = self.client.flush().await;
        Ok(())
    }

    pub async fn subscribe_core(
        &self,
        subject: &str,
    ) -> Result<async_nats::Subscriber, PortError> {
        self.client
            .subscribe(subject.to_string())
            .await
            .map_err(|e| PortError::Upstream(format!("NATS core subscribe {subject} 失败：{e}")))
    }

    pub async fn connect_from_env() -> Result<Self, PortError> {
        let url = std::env::var("NATS_URL")
            .map_err(|_| PortError::MissingConfig("必须配置 NATS_URL（例如 nats://127.0.0.1:4222）".into()))?;
        Self::connect(&url).await
    }

    async fn ensure_streams(&self) -> Result<(), PortError> {
        let specs = [
            (STREAM_RAW, vec!["intel.raw.>".into()], Duration::from_secs(14 * 86400)),
            (STREAM_KNOWLEDGE, vec!["intel.knowledge.>".into()], Duration::from_secs(30 * 86400)),
            (STREAM_AGUI, vec!["agui.run.>".into()], Duration::from_secs(86400)),
            (STREAM_DLQ, vec!["dlq.>".into()], Duration::from_secs(90 * 86400)),
        ];
        for (name, subjects, max_age) in specs {
            self.js
                .get_or_create_stream(StreamConfig {
                    name: name.to_string(),
                    subjects,
                    storage: StorageType::File,
                    max_age,
                    duplicate_window: Duration::from_secs(120),
                    ..Default::default()
                })
                .await
                .map_err(|e| PortError::Upstream(format!("创建 JetStream 流 {name} 失败：{e}")))?;
        }
        Ok(())
    }

    pub async fn publish_dedup(
        &self,
        subject: &str,
        msg_id: Uuid,
        payload_json: &serde_json::Value,
    ) -> Result<(), PortError> {
        let bytes = serde_json::to_vec(payload_json).map_err(|e| PortError::Upstream(e.to_string()))?;
        let mut headers = HeaderMap::new();
        headers.insert("Nats-Msg-Id", msg_id.to_string());
        self.js
            .publish_with_headers(subject.to_string(), headers, bytes.into())
            .await
            .map_err(|e| PortError::Upstream(format!("JetStream publish {subject} 失败：{e}")))?
            .await
            .map_err(|e| PortError::Upstream(format!("JetStream ack {subject} 失败：{e}")))?;
        Ok(())
    }

    pub async fn create_pull_consumer(
        &self,
        stream_name: &str,
        durable_name: &str,
        filter_subject: &str,
    ) -> Result<pull::Stream, PortError> {
        let stream = self
            .js
            .get_stream(stream_name)
            .await
            .map_err(|e| PortError::Upstream(format!("获取流 {stream_name} 失败：{e}")))?;
        let consumer = stream
            .get_or_create_consumer(
                durable_name,
                pull::Config {
                    durable_name: Some(durable_name.to_string()),
                    filter_subject: filter_subject.to_string(),
                    ack_policy: AckPolicy::Explicit,
                    max_deliver: 5,
                    ack_wait: Duration::from_secs(60),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| PortError::Upstream(format!("创建 Pull Consumer {durable_name} 失败：{e}")))?;
        consumer
            .messages()
            .await
            .map_err(|e| PortError::Upstream(format!("打开 Consumer 消息流失败：{e}")))
    }

    pub async fn route_to_dlq(&self, original_subject: &str, msg_id: Uuid, reason: &str, raw_payload: &[u8]) -> Result<(), PortError> {
        let dlq_subject = format!("dlq.{original_subject}");
        let body = serde_json::json!({
            "original_subject": original_subject,
            "reason": reason,
            "raw_payload_utf8": String::from_utf8_lossy(raw_payload),
        });
        self.publish_dedup(&dlq_subject, msg_id, &body).await
    }
}
