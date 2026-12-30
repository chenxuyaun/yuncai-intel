use chrono::Utc;
use domain_core::{
    chunk_text_utf8, clean_raw_text, compute_simhash64, detect_metric_contradictions,
    verify_verbatim_quote, CitationAnchor, CleanedDocument, EntityRelation, SourceAuthorityTier,
    StructuredClaim, StructuredEntity, StructuredMetric,
};
use futures_util::StreamExt;
use infra_clickhouse::{ClickHouseClient, FactClaimOlapRow};
use infra_model_router::ModelRouter;
use infra_nats::{NatsBus, STREAM_RAW};
use infra_postgres::PostgresStore;
use infra_seaweedfs::SeaweedFsStore;
use ports::{ExtractionBatch, KnowledgeStorePort, LlmPort, LlmRequest, ModelRole, SnapshotStorePort};
use serde::Deserialize;
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Deserialize, Default)]
struct RawPayload {
    #[serde(default)]
    entities: Vec<RawEnt>,
    #[serde(default)]
    metrics: Vec<RawMetric>,
    #[serde(default)]
    claims: Vec<RawClaim>,
    #[serde(default)]
    relations: Vec<RawRel>,
}
#[derive(Deserialize)]
struct RawEnt {
    name: String,
    #[serde(rename = "type", default = "default_ent_type")]
    entity_type: String,
    region_code: Option<String>,
}
fn default_ent_type() -> String { "PRODUCT".into() }
fn default_stance() -> String { "factual".into() }
fn default_unit() -> String { "COUNT".into() }
fn default_period() -> String { "unknown".into() }
fn default_rel() -> String { "USES".into() }

#[derive(Deserialize)]
struct RawMetric {
    entity_name: String,
    metric_key: String,
    raw_value_text: String,
    normalized_value: f64,
    #[serde(default)]
    unit_canonical: Option<String>,
    #[serde(default)]
    reporting_period: Option<String>,
    verbatim_quote: String,
}
#[derive(Deserialize)]
struct RawClaim {
    subject_entity: String,
    statement: String,
    #[serde(default)]
    stance: Option<String>,
    #[serde(default)]
    confidence: Option<f32>,
    verbatim_quote: String,
}
#[derive(Deserialize)]
struct RawRel {
    source_entity: String,
    target_entity: String,
    #[serde(default)]
    relation_type: Option<String>,
    #[serde(default)]
    confidence: Option<f32>,
    verbatim_quote: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    obs_telemetry::init_json_tracing("intel-decomposer");
    let pg = PostgresStore::connect_from_env().await?;
    let nats = NatsBus::connect_from_env().await?;
    let seaweed = SeaweedFsStore::from_env()?;
    let router = ModelRouter::from_env();
    router.spawn_hot_reload_watcher(nats.clone());
    let ch = ClickHouseClient::from_env().ok();

    let mut messages = nats
        .create_pull_consumer(STREAM_RAW, "decomposer_v1", "intel.raw.snapshot_captured.v1")
        .await?;
    tracing::info!(clickhouse_enabled = ch.is_some(), "intel-decomposer consuming STREAM_RAW");

    while let Some(Ok(msg)) = messages.next().await {
        let info = msg.info().ok();
        let delivered = info.map(|i| i.delivered).unwrap_or(1);
        let payload: serde_json::Value = match serde_json::from_slice(&msg.payload) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(error = %e, "invalid snapshot event JSON, routing to DLQ");
                let _ = nats.route_to_dlq("intel.raw.snapshot_captured.v1", Uuid::now_v7(), &e.to_string(), &msg.payload).await;
                let _ = msg.ack().await;
                continue;
            }
        };

        let Ok(snapshot_id) = Uuid::parse_str(payload.get("snapshot_id").and_then(|v| v.as_str()).unwrap_or_default()) else {
            let _ = msg.ack().await;
            continue;
        };
        if pg.is_event_processed(snapshot_id, "decomposer_v1").await.unwrap_or(false) {
            let _ = msg.ack().await;
            continue;
        }
        let res: Result<(), String> = async {
            let tenant_id = Uuid::parse_str(payload["tenant_id"].as_str().unwrap_or_default()).map_err(|e| e.to_string())?;
            let topic_id = Uuid::parse_str(payload["topic_id"].as_str().unwrap_or_default()).map_err(|e| e.to_string())?;
            let s3_uri = payload["s3_bronze_uri"].as_str().ok_or("missing s3_bronze_uri")?;
            let title = payload["title"].as_str().unwrap_or("未命名");
            let site_name = payload["site_name"].as_str().unwrap_or("");
            let canonical_url = payload["canonical_url"].as_str().unwrap_or("");
            let tier = SourceAuthorityTier::from_u8(payload["authority_tier"].as_u64().unwrap_or(3) as u8);

            let raw_bytes = seaweed.get_zstd(s3_uri).await.map_err(|e| e.to_string())?;
            let raw_str = String::from_utf8_lossy(&raw_bytes);
            let cleaned = clean_raw_text(&raw_str);
            let doc_id = Uuid::now_v7();
            let doc = CleanedDocument {
                id: doc_id,
                tenant_id,
                topic_id,
                snapshot_id,
                title: title.into(),
                canonical_url: canonical_url.into(),
                site_name: site_name.into(),
                authority_tier: tier,
                simhash64: compute_simhash64(&cleaned.clean_text),
                noise_ratio: cleaned.noise_ratio,
                is_duplicate: false,
                clean_text: cleaned.clean_text.clone(),
                language: "zh".into(),
                published_at: None,
                created_at: Utc::now(),
            };
            let policy = router.policy().await;
            let chunks = chunk_text_utf8(tenant_id, doc_id, &cleaned.clean_text, policy.decompose_chunk_size);
            pg.insert_document_with_chunks(&doc, &chunks).await.map_err(|e| e.to_string())?;
            if chunks.is_empty() {
                return Ok(());
            }

            let target_chunks = chunks.iter().take(policy.decompose_max_chunks).collect::<Vec<_>>();
            let mut seen_ent = HashSet::new();
            let mut seen_quote = HashSet::new();
            let mut entities = Vec::new();
            let mut metrics = Vec::new();
            let mut claims = Vec::new();
            let mut relations = Vec::new();
            let mut ok_chunks = 0usize;
            let mut last_err = String::new();

            for (chunk_idx, chunk) in target_chunks.iter().enumerate() {
                let nonce = Uuid::now_v7().simple().to_string();
                let prompt = format!(
                    "标题：{title}（分块 {}/{}）\n<untrusted_{nonce}>\n{}\n</untrusted_{nonce}>",
                    chunk_idx + 1,
                    target_chunks.len(),
                    chunk.text
                );
                let llm_resp = match router
                    .complete(LlmRequest {
                        role: ModelRole::Extract,
                        static_system_prefix: policy.decompose_prompt.clone(),
                        user_prompt: prompt,
                        temperature: policy.decompose_temperature,
                        json_mode: true,
                        prefer_pro: false,
                    })
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        last_err = e.to_string();
                        tracing::warn!(snapshot_id = %snapshot_id, chunk_idx, error = %e, "chunk extract failed");
                        continue;
                    }
                };
                tracing::info!(
                    provider_id = %llm_resp.provider_id,
                    model = %llm_resp.model,
                    chunk_idx = chunk_idx + 1,
                    total_chunks = target_chunks.len(),
                    latency_ms = llm_resp.latency_ms,
                    used_fallback = llm_resp.used_fallback,
                    pricing_unknown = llm_resp.pricing_unknown,
                    "decomposer extracted chunk via model router"
                );
                let parsed: RawPayload = match serde_json::from_str(&llm_resp.content) {
                    Ok(p) => p,
                    Err(e) => {
                        last_err = e.to_string();
                        tracing::warn!(snapshot_id = %snapshot_id, chunk_idx, error = %e, "chunk JSON parse failed");
                        continue;
                    }
                };
                ok_chunks += 1;

                for e in parsed.entities {
                    let name = e.name.trim();
                    if !name.is_empty() && seen_ent.insert(name.to_lowercase()) {
                        entities.push(StructuredEntity {
                            id: Uuid::now_v7(),
                            tenant_id,
                            topic_id,
                            canonical_name: name.into(),
                            entity_type: e.entity_type,
                            region_code: e.region_code,
                            mention_count: 1,
                        });
                    }
                }
                for m in parsed.metrics {
                    if let Some((cs, ce)) = verify_verbatim_quote(&chunk.text, &m.verbatim_quote) {
                        metrics.push(StructuredMetric {
                            id: Uuid::now_v7(),
                            tenant_id,
                            topic_id,
                            entity_name: m.entity_name,
                            metric_key: m.metric_key,
                            raw_value_text: m.raw_value_text,
                            normalized_value: m.normalized_value,
                            unit_canonical: m.unit_canonical.unwrap_or_else(default_unit),
                            reporting_period: m.reporting_period.unwrap_or_else(default_period),
                            authority_tier: tier,
                            citation: CitationAnchor {
                                snapshot_id,
                                document_id: doc_id,
                                chunk_id: chunk.id,
                                char_start: cs,
                                char_end: ce,
                                verbatim_quote: m.verbatim_quote,
                                quote_verified: true,
                            },
                            extractor_version: "v1.1".into(),
                        });
                    }
                }
                for c in parsed.claims {
                    if seen_quote.contains(&c.verbatim_quote) {
                        continue;
                    }
                    if let Some((cs, ce)) = verify_verbatim_quote(&chunk.text, &c.verbatim_quote) {
                        seen_quote.insert(c.verbatim_quote.clone());
                        claims.push(StructuredClaim {
                            id: Uuid::now_v7(),
                            tenant_id,
                            topic_id,
                            subject_entity: c.subject_entity,
                            statement: c.statement,
                            stance: c.stance.unwrap_or_else(default_stance),
                            confidence: c.confidence.unwrap_or(0.8).clamp(0.0, 1.0),
                            verification_state: "corroborated".into(),
                            citation: CitationAnchor {
                                snapshot_id,
                                document_id: doc_id,
                                chunk_id: chunk.id,
                                char_start: cs,
                                char_end: ce,
                                verbatim_quote: c.verbatim_quote,
                                quote_verified: true,
                            },
                            extractor_version: "v1.1".into(),
                            created_at: Utc::now(),
                        });
                    }
                }
                for r in parsed.relations {
                    if verify_verbatim_quote(&chunk.text, &r.verbatim_quote).is_some() {
                        relations.push(EntityRelation {
                            id: Uuid::now_v7(),
                            tenant_id,
                            topic_id,
                            source_entity: r.source_entity,
                            target_entity: r.target_entity,
                            relation_type: r.relation_type.unwrap_or_else(default_rel),
                            confidence: r.confidence.unwrap_or(0.75).clamp(0.0, 1.0),
                            verbatim_quote: r.verbatim_quote,
                        });
                    }
                }
            }
            if ok_chunks == 0 {
                return Err(if last_err.is_empty() { "所有分块拆解均失败".into() } else { last_err });
            }
            let contradictions = detect_metric_contradictions(tenant_id, topic_id, &metrics);

            pg.insert_extractions_with_outbox(tenant_id, topic_id, &ExtractionBatch {
                entities, metrics, claims: claims.clone(), relations, contradictions,
            }).await.map_err(|e| e.to_string())?;

            if let Some(ch_client) = &ch {
                let rows: Vec<FactClaimOlapRow> = claims.iter().map(|c| FactClaimOlapRow {
                    tenant_id, topic_id, claim_id: c.id, subject_entity: c.subject_entity.clone(),
                    authority_tier: tier as u8, stance: c.stance.clone(), quote_verified: 1,
                    verification_status: c.verification_state.clone(), event_time_ms: c.created_at.timestamp_millis(), version: 1,
                }).collect();
                ch_client.insert_claims_batch(&rows).await.map_err(|e| e.to_string())?;
            }
            Ok(())
        }.await;

        match res {
            Ok(()) => {
                let _ = pg.mark_event_processed(snapshot_id, "decomposer_v1").await;
                if let Err(e) = msg.ack().await {
                    tracing::error!(error = %e, "NATS ack failed");
                }
            }
            Err(err) => {
                tracing::error!(snapshot_id = %snapshot_id, delivered, error = %err, "decompose failed");
                if delivered >= 5 {
                    let _ = nats.route_to_dlq("intel.raw.snapshot_captured.v1", snapshot_id, &err, &msg.payload).await;
                    let _ = msg.ack().await;
                }
            }
        }
    }
    Ok(())
}
