use async_trait::async_trait;
use domain_core::{
    AgentCheckpoint, CleanedDocument, DocumentChunk, OutboxEvent, RawSnapshot, Topic, WorkflowRun,
};
use ports::{ExtractionBatch, KnowledgeStorePort, PortError};
use shared_kernel::AuditLogEntry;
use sqlx::{postgres::PgPoolOptions, PgPool, Row};
use uuid::Uuid;

/// Real PostgreSQL 18 Silver OLTP repository powered by sqlx.
/// Enforces ACID writes combining domain tables + `outbox_events` in the exact same transaction.
#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    pub async fn connect(database_url: &str) -> Result<Self, PortError> {
        let pool = PgPoolOptions::new()
            .max_connections(12)
            .acquire_timeout(std::time::Duration::from_secs(10))
            .connect(database_url)
            .await
            .map_err(|e| PortError::Storage(format!("连接 PostgreSQL 18 失败：{e}")))?;
        let store = Self { pool };
        store.ensure_runtime_tables().await?;
        Ok(store)
    }

    /// Idempotently creates additive P0 tables so existing PG18 volumes upgrade smoothly on boot.
    pub async fn ensure_runtime_tables(&self) -> Result<(), PortError> {
        const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS chat_messages (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    session_key TEXT NOT NULL,
    run_id UUID REFERENCES workflow_runs(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant')),
    content TEXT NOT NULL,
    meta_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_chat_messages_session ON chat_messages (tenant_id, session_key, created_at ASC);
CREATE INDEX IF NOT EXISTS idx_chat_messages_run ON chat_messages (tenant_id, run_id, created_at ASC);
CREATE TABLE IF NOT EXISTS article_revisions (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    run_id UUID NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    markdown TEXT NOT NULL,
    article_sha256 TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_article_revisions_run ON article_revisions (tenant_id, run_id, created_at DESC);
"#;
        self.run_migration_sql(DDL).await
    }

    pub async fn insert_chat_message(
        &self,
        tenant_id: Uuid,
        session_key: &str,
        run_id: Option<Uuid>,
        role: &str,
        content: &str,
        meta_json: serde_json::Value,
    ) -> Result<Uuid, PortError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO chat_messages (id, tenant_id, session_key, run_id, role, content, meta_json)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(tenant_id)
        .bind(session_key)
        .bind(run_id)
        .bind(role)
        .bind(content)
        .bind(meta_json)
        .execute(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("写入对话记录失败：{e}")))?;
        Ok(id)
    }

    pub async fn list_chat_messages_for_run(
        &self,
        tenant_id: Uuid,
        run_id: Uuid,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, PortError> {
        let rows = sqlx::query(
            "SELECT id, role, content, meta_json, created_at
             FROM chat_messages
             WHERE tenant_id = $1 AND run_id = $2
             ORDER BY created_at ASC
             LIMIT $3",
        )
        .bind(tenant_id)
        .bind(run_id)
        .bind(limit.clamp(1, 200))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("读取任务对话记录失败：{e}")))?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let id: Uuid = r.get("id");
                let created_at: chrono::DateTime<chrono::Utc> = r.get("created_at");
                serde_json::json!({
                    "id": id.to_string(),
                    "role": r.get::<String, _>("role"),
                    "content": r.get::<String, _>("content"),
                    "meta": r.get::<serde_json::Value, _>("meta_json"),
                    "created_at": created_at,
                })
            })
            .collect())
    }

    pub async fn push_article_revision(
        &self,
        tenant_id: Uuid,
        run_id: Uuid,
        title: &str,
        markdown: &str,
        article_sha256: &str,
        reason: &str,
    ) -> Result<Uuid, PortError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO article_revisions (id, tenant_id, run_id, title, markdown, article_sha256, reason)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(tenant_id)
        .bind(run_id)
        .bind(title)
        .bind(markdown)
        .bind(article_sha256)
        .bind(reason)
        .execute(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("写入文章历史版本失败：{e}")))?;
        Ok(id)
    }

    pub async fn list_article_revisions(
        &self,
        tenant_id: Uuid,
        run_id: Uuid,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, PortError> {
        let rows = sqlx::query(
            "SELECT id, title, article_sha256, reason, created_at
             FROM article_revisions
             WHERE tenant_id = $1 AND run_id = $2
             ORDER BY created_at DESC
             LIMIT $3",
        )
        .bind(tenant_id)
        .bind(run_id)
        .bind(limit.clamp(1, 50))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("查询文章历史版本失败：{e}")))?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let id: Uuid = r.get("id");
                let created_at: chrono::DateTime<chrono::Utc> = r.get("created_at");
                serde_json::json!({
                    "id": id.to_string(),
                    "title": r.get::<String, _>("title"),
                    "article_sha256": r.get::<String, _>("article_sha256"),
                    "reason": r.get::<String, _>("reason"),
                    "created_at": created_at,
                })
            })
            .collect())
    }

    pub async fn pop_latest_article_revision(
        &self,
        tenant_id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<(Uuid, String, String, String, String)>, PortError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| PortError::Storage(e.to_string()))?;
        let row = sqlx::query(
            "SELECT id, title, markdown, article_sha256, reason
             FROM article_revisions
             WHERE tenant_id = $1 AND run_id = $2
             ORDER BY created_at DESC
             LIMIT 1
             FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| PortError::Storage(format!("读取待撤回版本失败：{e}")))?;
        let Some(r) = row else {
            return Ok(None);
        };
        let id: Uuid = r.get("id");
        let title: String = r.get("title");
        let markdown: String = r.get("markdown");
        let sha: String = r.get("article_sha256");
        let reason: String = r.get("reason");
        sqlx::query("DELETE FROM article_revisions WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| PortError::Storage(format!("移除已撤回版本记录失败：{e}")))?;
        tx.commit().await.map_err(|e| PortError::Storage(e.to_string()))?;
        Ok(Some((id, title, markdown, sha, reason)))
    }

    pub async fn connect_from_env() -> Result<Self, PortError> {
        let url = std::env::var("DATABASE_URL")
            .map_err(|_| PortError::MissingConfig("必须配置 DATABASE_URL（PostgreSQL 18）".into()))?;
        Self::connect(&url).await
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Runs migrations SQL statements idempotently.
    pub async fn run_migration_sql(&self, sql: &str) -> Result<(), PortError> {
        sqlx::raw_sql(sql)
            .execute(&self.pool)
            .await
            .map_err(|e| PortError::Storage(format!("执行 PostgreSQL 迁移失败：{e}")))?;
        Ok(())
    }

    /// Claims up to `limit` unpublished outbox rows atomically using `FOR UPDATE SKIP LOCKED`.
    pub async fn claim_pending_outbox(&self, limit: i64) -> Result<Vec<OutboxEvent>, PortError> {
        let rows = sqlx::query(
            "SELECT id, tenant_id, subject, payload_json, attempts
             FROM outbox_events
             WHERE published_at IS NULL
             ORDER BY created_at ASC
             LIMIT $1
             FOR UPDATE SKIP LOCKED",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("读取 Outbox 失败：{e}")))?;

        Ok(rows
            .into_iter()
            .map(|r| OutboxEvent {
                id: r.get("id"),
                tenant_id: r.get("tenant_id"),
                subject: r.get("subject"),
                payload_json: r.get("payload_json"),
                attempts: r.get("attempts"),
            })
            .collect())
    }

    pub async fn mark_outbox_published(&self, event_id: Uuid) -> Result<(), PortError> {
        sqlx::query("UPDATE outbox_events SET published_at = now() WHERE id = $1")
            .bind(event_id)
            .execute(&self.pool)
            .await
            .map_err(|e| PortError::Storage(format!("更新 Outbox 状态失败：{e}")))?;
        Ok(())
    }

    pub async fn increment_outbox_attempt(&self, event_id: Uuid) -> Result<(), PortError> {
        sqlx::query("UPDATE outbox_events SET attempts = attempts + 1 WHERE id = $1")
            .bind(event_id)
            .execute(&self.pool)
            .await
            .map_err(|e| PortError::Storage(format!("更新 Outbox 重试计数失败：{e}")))?;
        Ok(())
    }

    /// Checks whether an event was already successfully processed by a consumer.
    pub async fn is_event_processed(&self, event_id: Uuid, consumer_name: &str) -> Result<bool, PortError> {
        let cnt: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM processed_events WHERE event_id = $1 AND consumer_name = $2",
        )
        .bind(event_id)
        .bind(consumer_name)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("查询消费幂等键失败：{e}")))?;
        Ok(cnt > 0)
    }

    /// Records idempotent consumer execution; returns `false` if already processed.
    pub async fn mark_event_processed(&self, event_id: Uuid, consumer_name: &str) -> Result<bool, PortError> {
        let res = sqlx::query(
            "INSERT INTO processed_events (event_id, consumer_name)
             VALUES ($1, $2)
             ON CONFLICT (event_id, consumer_name) DO NOTHING",
        )
        .bind(event_id)
        .bind(consumer_name)
        .execute(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("记录消费幂等键失败：{e}")))?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn insert_checkpoint(&self, cp: &AgentCheckpoint) -> Result<(), PortError> {
        sqlx::query(
            "INSERT INTO agent_checkpoints
             (id, tenant_id, run_id, branch_id, parent_checkpoint_id, node_name, idempotency_key,
              status, summary, input_tokens, cached_input_tokens, output_tokens, cost_usd, latency_ms)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)
             ON CONFLICT (idempotency_key) DO NOTHING",
        )
        .bind(cp.id)
        .bind(cp.tenant_id)
        .bind(cp.run_id)
        .bind(cp.branch_id)
        .bind(cp.parent_checkpoint_id)
        .bind(&cp.node_name)
        .bind(&cp.idempotency_key)
        .bind(&cp.status)
        .bind(&cp.summary)
        .bind(cp.input_tokens)
        .bind(cp.cached_input_tokens)
        .bind(cp.output_tokens)
        .bind(cp.cost_usd)
        .bind(cp.latency_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("写入检查点失败：{e}")))?;
        Ok(())
    }

    /// Appends a tamper-evident SHA-256 hash chain record inside a transaction.
    pub async fn append_audit_chain(
        &self,
        tenant_id: Uuid,
        actor_id: &str,
        action: &str,
        resource_id: Uuid,
        payload_json: serde_json::Value,
    ) -> Result<AuditLogEntry, PortError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| PortError::Storage(e.to_string()))?;
        let prev_row = sqlx::query(
            "SELECT seq_id, entry_hash FROM audit_log_chain ORDER BY seq_id DESC LIMIT 1 FOR UPDATE",
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| PortError::Storage(e.to_string()))?;

        let (prev_seq, prev_hash) = match prev_row {
            Some(r) => (r.get::<i64, _>("seq_id") as u64, r.get::<String, _>("entry_hash")),
            None => (0u64, "GENESIS".to_string()),
        };
        let sealed = AuditLogEntry::seal(prev_seq + 1, tenant_id, actor_id, action, resource_id, payload_json, prev_hash);
        sqlx::query(
            "INSERT INTO audit_log_chain (tenant_id, actor_id, action, resource_id, payload_json, prev_entry_hash, entry_hash)
             VALUES ($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(sealed.tenant_id)
        .bind(&sealed.actor_id)
        .bind(&sealed.action)
        .bind(sealed.resource_id)
        .bind(&sealed.payload_json)
        .bind(&sealed.prev_entry_hash)
        .bind(&sealed.entry_hash)
        .execute(&mut *tx)
        .await
        .map_err(|e| PortError::Storage(format!("写入审计链失败：{e}")))?;

        tx.commit().await.map_err(|e| PortError::Storage(e.to_string()))?;
        Ok(sealed)
    }

    pub async fn fetch_dashboard_counts(&self, tenant_id: Uuid) -> Result<serde_json::Value, PortError> {
        let row = sqlx::query(
            "SELECT
                (SELECT count(*) FROM raw_snapshots WHERE tenant_id = $1) AS snapshots,
                (SELECT count(*) FROM documents WHERE tenant_id = $1) AS documents,
                (SELECT count(*) FROM documents WHERE tenant_id = $1 AND is_duplicate = true) AS duplicates,
                (SELECT COALESCE(avg(noise_ratio), 0)::float8 FROM documents WHERE tenant_id = $1) AS avg_noise_ratio,
                (SELECT count(*) FROM claims WHERE tenant_id = $1 AND quote_verified = true) AS verified_claims,
                (SELECT count(*) FROM contradictions WHERE tenant_id = $1) AS contradictions,
                (SELECT count(*) FROM workflow_runs WHERE tenant_id = $1) AS total_runs,
                (SELECT count(*) FROM workflow_runs WHERE tenant_id = $1 AND status = 'awaiting_human_approval') AS awaiting_approval",
        )
        .bind(tenant_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("查询大屏汇总失败：{e}")))?;

        Ok(serde_json::json!({
            "snapshots": row.get::<i64, _>("snapshots"),
            "documents": row.get::<i64, _>("documents"),
            "duplicates": row.get::<i64, _>("duplicates"),
            "avg_noise_ratio": row.get::<f64, _>("avg_noise_ratio"),
            "verified_claims": row.get::<i64, _>("verified_claims"),
            "contradictions": row.get::<i64, _>("contradictions"),
            "total_runs": row.get::<i64, _>("total_runs"),
            "awaiting_approval": row.get::<i64, _>("awaiting_approval"),
        }))
    }

    pub async fn get_snapshot_uri(
        &self,
        tenant_id: Uuid,
        snapshot_id: Uuid,
    ) -> Result<Option<(String, String, String, i16)>, PortError> {
        let row = sqlx::query(
            "SELECT canonical_url, s3_bronze_uri, content_sha256, authority_tier
             FROM raw_snapshots
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(snapshot_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("查询快照 URI 失败：{e}")))?;
        Ok(row.map(|r| {
            (
                r.get("canonical_url"),
                r.get("s3_bronze_uri"),
                r.get("content_sha256"),
                r.get("authority_tier"),
            )
        }))
    }

    pub async fn count_documents_for_topic(&self, tenant_id: Uuid, topic_id: Uuid) -> Result<i64, PortError> {
        let row = sqlx::query("SELECT count(*) AS cnt FROM documents WHERE tenant_id = $1 AND topic_id = $2")
            .bind(tenant_id)
            .bind(topic_id)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| PortError::Storage(format!("查询文档数失败：{e}")))?;
        Ok(row.get::<i64, _>("cnt"))
    }

    pub async fn list_verified_claims_for_topic(
        &self,
        tenant_id: Uuid,
        topic_id: Uuid,
        limit: i64,
    ) -> Result<Vec<(Uuid, String, String, i16, String)>, PortError> {
        let rows = sqlx::query(
            "SELECT c.id, d.title, d.canonical_url, d.authority_tier, c.verbatim_quote
             FROM claims c
             JOIN documents d ON d.id = c.document_id
             WHERE c.tenant_id = $1 AND c.topic_id = $2 AND c.quote_verified = true
             ORDER BY d.authority_tier ASC, c.confidence DESC, c.created_at ASC
             LIMIT $3",
        )
        .bind(tenant_id)
        .bind(topic_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("查询核验断言失败：{e}")))?;

        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    r.get("id"),
                    r.get("title"),
                    r.get("canonical_url"),
                    r.get("authority_tier"),
                    r.get("verbatim_quote"),
                )
            })
            .collect())
    }

    pub async fn list_checkpoints_for_run(&self, run_id: Uuid) -> Result<Vec<AgentCheckpoint>, PortError> {
        let rows = sqlx::query(
            "SELECT id, tenant_id, run_id, branch_id, parent_checkpoint_id, node_name, idempotency_key,
                    status, summary, input_tokens, cached_input_tokens, output_tokens, cost_usd, latency_ms, created_at
             FROM agent_checkpoints WHERE run_id = $1 ORDER BY created_at ASC",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("读取检查点失败：{e}")))?;

        Ok(rows
            .into_iter()
            .map(|r| AgentCheckpoint {
                id: r.get("id"),
                tenant_id: r.get("tenant_id"),
                run_id: r.get("run_id"),
                branch_id: r.get("branch_id"),
                parent_checkpoint_id: r.get("parent_checkpoint_id"),
                node_name: r.get("node_name"),
                idempotency_key: r.get("idempotency_key"),
                status: r.get("status"),
                summary: r.get("summary"),
                input_tokens: r.get("input_tokens"),
                cached_input_tokens: r.get("cached_input_tokens"),
                output_tokens: r.get("output_tokens"),
                cost_usd: r.get("cost_usd"),
                latency_ms: r.get("latency_ms"),
                created_at: r.get("created_at"),
            })
            .collect())
    }

    /// Marks in-flight runs orphaned by a process restart as `interrupted` so they never stay
    /// stuck in active states forever. Assumes a single `intel-orchestrator` replica; multi-replica
    /// deployments should replace this with an owner lease/heartbeat column.
    pub async fn mark_stale_active_runs_interrupted(&self, reason: &str) -> Result<Vec<Uuid>, PortError> {
        let rows = sqlx::query(
            "UPDATE workflow_runs
             SET status = 'interrupted', error = $1, updated_at = now()
             WHERE status IN ('planned', 'collecting', 'decomposing', 'freezing', 'drafting', 'expanding_prompt', 'planning_cards', 'generating_images')
             RETURNING id",
        )
        .bind(reason)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("恢复扫描更新 workflow_runs 失败：{e}")))?;
        Ok(rows.into_iter().map(|r| r.get("id")).collect())
    }

    /// Returns `(title, query)` for a topic so interrupted/failed runs without a frozen bundle
    /// can be cleanly restarted via `start_workflow`.
    pub async fn get_topic_by_id(&self, topic_id: Uuid) -> Result<Option<(String, String)>, PortError> {
        let row = sqlx::query("SELECT title, query FROM topics WHERE id = $1")
            .bind(topic_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| PortError::Storage(format!("读取 topics 失败：{e}")))?;
        Ok(row.map(|r| (r.get("title"), r.get("query"))))
    }

    pub async fn fetch_full_dashboard_overview(&self, tenant_id: Uuid) -> Result<serde_json::Value, PortError> {
        let counts = self.fetch_dashboard_counts(tenant_id).await?;

        let tier_rows = sqlx::query(
            "SELECT authority_tier, count(*) AS cnt FROM documents WHERE tenant_id = $1 GROUP BY authority_tier ORDER BY authority_tier",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(e.to_string()))?;
        let mut tier_map = std::collections::HashMap::new();
        for r in tier_rows {
            tier_map.insert(r.get::<i16, _>("authority_tier"), r.get::<i64, _>("cnt"));
        }
        let tier_distribution = serde_json::json!([
            { "tier": "T1 官方/论文", "count": tier_map.get(&1).copied().unwrap_or(0) },
            { "tier": "T2 主流权威", "count": tier_map.get(&2).copied().unwrap_or(0) },
            { "tier": "T3 垂直机构", "count": tier_map.get(&3).copied().unwrap_or(0) },
            { "tier": "T4 社区舆情", "count": tier_map.get(&4).copied().unwrap_or(0) },
        ]);

        let ent_rows = sqlx::query(
            "SELECT id, canonical_name, entity_type, mention_count FROM entities WHERE tenant_id = $1 ORDER BY mention_count DESC LIMIT 24",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(e.to_string()))?;
        let top_entities: Vec<serde_json::Value> = ent_rows
            .into_iter()
            .map(|r| serde_json::json!({
                "id": r.get::<Uuid, _>("id"),
                "canonical_name": r.get::<String, _>("canonical_name"),
                "entity_type": r.get::<String, _>("entity_type"),
                "mention_count": r.get::<i32, _>("mention_count"),
            }))
            .collect();

        let metric_rows = sqlx::query(
            "SELECT id, entity_name, metric_key, raw_value_text, unit_canonical, reporting_period
             FROM extracted_metrics WHERE tenant_id = $1 ORDER BY created_at DESC LIMIT 24",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(e.to_string()))?;
        let recent_metrics: Vec<serde_json::Value> = metric_rows
            .into_iter()
            .map(|r| serde_json::json!({
                "id": r.get::<Uuid, _>("id"),
                "entity_name": r.get::<String, _>("entity_name"),
                "metric_key": r.get::<String, _>("metric_key"),
                "raw_value_text": r.get::<String, _>("raw_value_text"),
                "unit_canonical": r.get::<String, _>("unit_canonical"),
                "reporting_period": r.get::<String, _>("reporting_period"),
            }))
            .collect();

        let rel_rows = sqlx::query(
            "SELECT id, source_entity, target_entity, relation_type, confidence FROM entity_relations WHERE tenant_id = $1 ORDER BY created_at DESC LIMIT 50",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(e.to_string()))?;
        let relations: Vec<serde_json::Value> = rel_rows
            .into_iter()
            .map(|r| serde_json::json!({
                "id": r.get::<Uuid, _>("id"),
                "source_entity": r.get::<String, _>("source_entity"),
                "target_entity": r.get::<String, _>("target_entity"),
                "relation_type": r.get::<String, _>("relation_type"),
                "confidence": r.get::<f32, _>("confidence"),
            }))
            .collect();

        let ct_rows = sqlx::query(
            "SELECT id, entity_name, metric_key, reporting_period, reason FROM contradictions WHERE tenant_id = $1 ORDER BY detected_at DESC LIMIT 20",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(e.to_string()))?;
        let contradictions: Vec<serde_json::Value> = ct_rows
            .into_iter()
            .map(|r| serde_json::json!({
                "id": r.get::<Uuid, _>("id"),
                "entity_name": r.get::<String, _>("entity_name"),
                "metric_key": r.get::<String, _>("metric_key"),
                "reporting_period": r.get::<String, _>("reporting_period"),
                "reason": r.get::<String, _>("reason"),
            }))
            .collect();

        let run_rows = sqlx::query(
            "SELECT id, topic_id, workflow_kind, objective, status, evidence_bundle_json, article_json, input_json, artifact_json,
                    input_tokens, cached_input_tokens, output_tokens, cost_usd, turns_used, tool_calls_used, error, created_at, updated_at
             FROM workflow_runs WHERE tenant_id = $1 ORDER BY created_at DESC LIMIT 30",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(e.to_string()))?;
        let mut runs = Vec::new();
        let mut total_in = 0i64;
        let mut total_cached = 0i64;
        let mut total_out = 0i64;
        let mut total_cost = 0.0f64;
        for r in run_rows {
            let rid: Uuid = r.get("id");
            let i_tok: i64 = r.get("input_tokens");
            let c_tok: i64 = r.get("cached_input_tokens");
            let o_tok: i64 = r.get("output_tokens");
            let cost: f64 = r.get("cost_usd");
            total_in += i_tok;
            total_cached += c_tok;
            total_out += o_tok;
            total_cost += cost;
            let cps = self.list_checkpoints_for_run(rid).await.unwrap_or_default();
            runs.push(serde_json::json!({
                "id": rid,
                "topic_id": r.get::<Uuid, _>("topic_id"),
                "workflow_kind": r.get::<String, _>("workflow_kind"),
                "objective": r.get::<String, _>("objective"),
                "status": r.get::<String, _>("status"),
                "evidence_bundle": r.get::<Option<serde_json::Value>, _>("evidence_bundle_json"),
                "article": r.get::<Option<serde_json::Value>, _>("article_json"),
                "input_json": r.get::<Option<serde_json::Value>, _>("input_json"),
                "artifact_json": r.get::<Option<serde_json::Value>, _>("artifact_json"),
                "input_tokens": i_tok,
                "cached_input_tokens": c_tok,
                "output_tokens": o_tok,
                "cost_usd": cost,
                "turns_used": r.get::<i32, _>("turns_used"),
                "tool_calls_used": r.get::<i32, _>("tool_calls_used"),
                "error": r.get::<Option<String>, _>("error"),
                "checkpoints": cps,
                "created_at": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
                "updated_at": r.get::<chrono::DateTime<chrono::Utc>, _>("updated_at"),
            }));
        }

        let audit_rows = sqlx::query(
            "SELECT seq_id, actor_id, action, entry_hash, created_at FROM audit_log_chain WHERE tenant_id = $1 ORDER BY seq_id DESC LIMIT 20",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(e.to_string()))?;
        let recent_audits: Vec<serde_json::Value> = audit_rows
            .into_iter()
            .map(|r| serde_json::json!({
                "seq_id": r.get::<i64, _>("seq_id"),
                "actor_id": r.get::<String, _>("actor_id"),
                "action": r.get::<String, _>("action"),
                "entry_hash": r.get::<String, _>("entry_hash"),
                "created_at": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
            }))
            .collect();

        let pending_outbox = sqlx::query("SELECT count(*) AS cnt FROM outbox_events WHERE published_at IS NULL")
            .fetch_one(&self.pool)
            .await
            .map(|r| r.get::<i64, _>("cnt"))
            .unwrap_or(0);

        let cache_hit_rate = if total_in == 0 { 0.0 } else { total_cached as f64 / total_in as f64 };

        Ok(serde_json::json!({
            "counts": counts,
            "pending_outbox": pending_outbox,
            "tier_distribution": tier_distribution,
            "top_entities": top_entities,
            "recent_metrics": recent_metrics,
            "relations": relations,
            "contradictions": contradictions,
            "agents": {
                "total_runs": counts["total_runs"],
                "awaiting_approval": counts["awaiting_approval"],
                "total_input_tokens": total_in,
                "cached_input_tokens": total_cached,
                "cache_hit_rate": cache_hit_rate,
                "total_output_tokens": total_out,
                "total_cost_usd": total_cost,
            },
            "runs": runs,
            "recent_audits": recent_audits,
        }))
    }

    /// Returns detailed real execution evidence across PG18 tables for one workflow run.
    pub async fn fetch_run_trace(&self, tenant_id: Uuid, run_id: Uuid) -> Result<Option<serde_json::Value>, PortError> {
        let Some(run) = self.get_run(run_id).await? else {
            return Ok(None);
        };
        if run.tenant_id != tenant_id {
            return Ok(None);
        }
        let topic_id = run.topic_id;
        let topic_id_str = topic_id.to_string();

        let checkpoints = self.list_checkpoints_for_run(run_id).await.unwrap_or_default();

        let outbox_rows = sqlx::query(
            "SELECT id, subject, payload_json, attempts, published_at, created_at
             FROM outbox_events
             WHERE tenant_id = $1 AND payload_json->>'topic_id' = $2
             ORDER BY created_at ASC",
        )
        .bind(tenant_id)
        .bind(&topic_id_str)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("查询 outbox 追踪失败：{e}")))?;

        let mut outbox_ids: Vec<Uuid> = Vec::new();
        let mut snapshot_ids: Vec<Uuid> = Vec::new();
        let outbox_events: Vec<serde_json::Value> = outbox_rows
            .into_iter()
            .map(|r| {
                let id: Uuid = r.get("id");
                let payload: serde_json::Value = r.get("payload_json");
                outbox_ids.push(id);
                if let Some(sid) = payload.get("snapshot_id").and_then(|v| v.as_str()).and_then(|s| Uuid::parse_str(s).ok()) {
                    snapshot_ids.push(sid);
                }
                serde_json::json!({
                    "id": id,
                    "subject": r.get::<String, _>("subject"),
                    "attempts": r.get::<i32, _>("attempts"),
                    "published_at": r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("published_at"),
                    "created_at": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
                    "payload": payload,
                })
            })
            .collect();

        let doc_rows = sqlx::query(
            "SELECT d.id, d.snapshot_id, d.title, d.canonical_url, d.site_name, d.authority_tier,
                    d.noise_ratio, d.is_duplicate, d.language, d.created_at,
                    char_length(d.clean_text) AS char_len,
                    (SELECT count(*) FROM document_chunks c WHERE c.document_id = d.id) AS chunk_count
             FROM documents d
             WHERE d.tenant_id = $1 AND d.topic_id = $2
             ORDER BY d.authority_tier ASC, d.created_at ASC",
        )
        .bind(tenant_id)
        .bind(topic_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("查询文档追踪失败：{e}")))?;

        let documents: Vec<serde_json::Value> = doc_rows
            .into_iter()
            .map(|r| {
                let sid: Uuid = r.get("snapshot_id");
                if !snapshot_ids.contains(&sid) {
                    snapshot_ids.push(sid);
                }
                serde_json::json!({
                    "id": r.get::<Uuid, _>("id"),
                    "snapshot_id": sid,
                    "title": r.get::<String, _>("title"),
                    "canonical_url": r.get::<String, _>("canonical_url"),
                    "site_name": r.get::<String, _>("site_name"),
                    "authority_tier": r.get::<i16, _>("authority_tier"),
                    "noise_ratio": r.get::<f32, _>("noise_ratio"),
                    "is_duplicate": r.get::<bool, _>("is_duplicate"),
                    "language": r.get::<String, _>("language"),
                    "char_len": r.get::<i32, _>("char_len"),
                    "chunk_count": r.get::<i64, _>("chunk_count"),
                    "created_at": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
                })
            })
            .collect();

        let snapshots: Vec<serde_json::Value> = if snapshot_ids.is_empty() {
            Vec::new()
        } else {
            let snap_rows = sqlx::query(
                "SELECT id, canonical_url, content_sha256, s3_bronze_uri, source_provider, authority_tier, fetched_at
                 FROM raw_snapshots
                 WHERE tenant_id = $1 AND id = ANY($2)
                 ORDER BY fetched_at ASC",
            )
            .bind(tenant_id)
            .bind(&snapshot_ids)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| PortError::Storage(format!("查询快照追踪失败：{e}")))?;
            snap_rows
                .into_iter()
                .map(|r| serde_json::json!({
                    "id": r.get::<Uuid, _>("id"),
                    "canonical_url": r.get::<String, _>("canonical_url"),
                    "content_sha256": r.get::<String, _>("content_sha256"),
                    "s3_bronze_uri": r.get::<String, _>("s3_bronze_uri"),
                    "source_provider": r.get::<String, _>("source_provider"),
                    "authority_tier": r.get::<i16, _>("authority_tier"),
                    "fetched_at": r.get::<chrono::DateTime<chrono::Utc>, _>("fetched_at"),
                }))
                .collect()
        };

        let processed_events_count: i64 = if snapshot_ids.is_empty() && outbox_ids.is_empty() {
            0
        } else {
            let mut ids = snapshot_ids.clone();
            ids.extend(outbox_ids.iter().copied());
            sqlx::query("SELECT count(*) AS cnt FROM processed_events WHERE event_id = ANY($1)")
                .bind(&ids)
                .fetch_one(&self.pool)
                .await
                .map(|r| r.get::<i64, _>("cnt"))
                .unwrap_or(0)
        };

        let claim_rows = sqlx::query(
            "SELECT c.id, c.subject_entity, c.statement, c.stance, c.confidence, c.verification_state,
                    c.verbatim_quote, c.quote_verified, d.title AS source_title, d.canonical_url, d.authority_tier
             FROM claims c
             JOIN documents d ON d.id = c.document_id
             WHERE c.tenant_id = $1 AND c.topic_id = $2
             ORDER BY c.quote_verified DESC, d.authority_tier ASC, c.confidence DESC
             LIMIT 40",
        )
        .bind(tenant_id)
        .bind(topic_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("查询断言追踪失败：{e}")))?;
        let claims: Vec<serde_json::Value> = claim_rows
            .into_iter()
            .map(|r| serde_json::json!({
                "id": r.get::<Uuid, _>("id"),
                "subject_entity": r.get::<String, _>("subject_entity"),
                "statement": r.get::<String, _>("statement"),
                "stance": r.get::<String, _>("stance"),
                "confidence": r.get::<f32, _>("confidence"),
                "verification_state": r.get::<String, _>("verification_state"),
                "verbatim_quote": r.get::<String, _>("verbatim_quote"),
                "quote_verified": r.get::<bool, _>("quote_verified"),
                "source_title": r.get::<String, _>("source_title"),
                "canonical_url": r.get::<String, _>("canonical_url"),
                "authority_tier": r.get::<i16, _>("authority_tier"),
            }))
            .collect();

        let metric_rows = sqlx::query(
            "SELECT id, entity_name, metric_key, raw_value_text, unit_canonical, reporting_period, quote_verified, verbatim_quote
             FROM extracted_metrics
             WHERE tenant_id = $1 AND topic_id = $2
             ORDER BY created_at DESC LIMIT 30",
        )
        .bind(tenant_id)
        .bind(topic_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("查询指标追踪失败：{e}")))?;
        let metrics: Vec<serde_json::Value> = metric_rows
            .into_iter()
            .map(|r| serde_json::json!({
                "id": r.get::<Uuid, _>("id"),
                "entity_name": r.get::<String, _>("entity_name"),
                "metric_key": r.get::<String, _>("metric_key"),
                "raw_value_text": r.get::<String, _>("raw_value_text"),
                "unit_canonical": r.get::<String, _>("unit_canonical"),
                "reporting_period": r.get::<String, _>("reporting_period"),
                "quote_verified": r.get::<bool, _>("quote_verified"),
                "verbatim_quote": r.get::<String, _>("verbatim_quote"),
            }))
            .collect();

        let entity_count: i64 = sqlx::query("SELECT count(*) AS cnt FROM entities WHERE tenant_id = $1 AND topic_id = $2")
            .bind(tenant_id)
            .bind(topic_id)
            .fetch_one(&self.pool)
            .await
            .map(|r| r.get::<i64, _>("cnt"))
            .unwrap_or(0);
        let relation_count: i64 = sqlx::query("SELECT count(*) AS cnt FROM entity_relations WHERE tenant_id = $1 AND topic_id = $2")
            .bind(tenant_id)
            .bind(topic_id)
            .fetch_one(&self.pool)
            .await
            .map(|r| r.get::<i64, _>("cnt"))
            .unwrap_or(0);
        let contradiction_count: i64 = sqlx::query("SELECT count(*) AS cnt FROM contradictions WHERE tenant_id = $1 AND topic_id = $2")
            .bind(tenant_id)
            .bind(topic_id)
            .fetch_one(&self.pool)
            .await
            .map(|r| r.get::<i64, _>("cnt"))
            .unwrap_or(0);

        let audit_rows = sqlx::query(
            "SELECT seq_id, actor_id, action, resource_id, payload_json, prev_entry_hash, entry_hash, created_at
             FROM audit_log_chain
             WHERE tenant_id = $1
             ORDER BY seq_id DESC LIMIT 30",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("查询审计链追踪失败：{e}")))?;
        let audits: Vec<serde_json::Value> = audit_rows
            .into_iter()
            .map(|r| serde_json::json!({
                "seq_id": r.get::<i64, _>("seq_id"),
                "actor_id": r.get::<String, _>("actor_id"),
                "action": r.get::<String, _>("action"),
                "resource_id": r.get::<Uuid, _>("resource_id"),
                "payload": r.get::<serde_json::Value, _>("payload_json"),
                "prev_entry_hash": r.get::<String, _>("prev_entry_hash"),
                "entry_hash": r.get::<String, _>("entry_hash"),
                "created_at": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
            }))
            .collect();

        Ok(Some(serde_json::json!({
            "run": run,
            "checkpoints": checkpoints,
            "snapshots": snapshots,
            "outbox_events": outbox_events,
            "processed_events_count": processed_events_count,
            "documents": documents,
            "claims": claims,
            "metrics": metrics,
            "counts": {
                "snapshots": snapshots.len(),
                "outbox_total": outbox_events.len(),
                "outbox_published": outbox_events.iter().filter(|e| !e["published_at"].is_null()).count(),
                "documents": documents.len(),
                "chunks": documents.iter().filter_map(|d| d["chunk_count"].as_i64()).sum::<i64>(),
                "entities": entity_count,
                "relations": relation_count,
                "metrics": metrics.len(),
                "claims": claims.len(),
                "verified_claims": claims.iter().filter(|c| c["quote_verified"].as_bool() == Some(true)).count(),
                "contradictions": contradiction_count,
            },
            "audits": audits,
        })))
    }
}

#[async_trait]
impl KnowledgeStorePort for PostgresStore {
    async fn upsert_topic(&self, topic: &Topic) -> Result<(), PortError> {
        sqlx::query(
            "INSERT INTO topics (id, tenant_id, title, query, created_at)
             VALUES ($1,$2,$3,$4,$5)
             ON CONFLICT (id) DO UPDATE SET title = EXCLUDED.title, query = EXCLUDED.query",
        )
        .bind(topic.id)
        .bind(topic.tenant_id)
        .bind(&topic.title)
        .bind(&topic.query)
        .bind(topic.created_at)
        .execute(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("写入 topic 失败：{e}")))?;
        Ok(())
    }

    async fn insert_snapshot_with_outbox(
        &self,
        snap: &RawSnapshot,
        topic_id: Uuid,
        title: &str,
        site_name: &str,
    ) -> Result<(RawSnapshot, bool), PortError> {
        let mut tx = self.pool.begin().await.map_err(|e| PortError::Storage(e.to_string()))?;
        let inserted = sqlx::query(
            "INSERT INTO raw_snapshots (id, tenant_id, canonical_url, content_sha256, s3_bronze_uri, source_provider, authority_tier, published_at, fetched_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
             ON CONFLICT (tenant_id, content_sha256) DO NOTHING
             RETURNING id",
        )
        .bind(snap.id)
        .bind(snap.tenant_id)
        .bind(&snap.canonical_url)
        .bind(&snap.content_sha256)
        .bind(&snap.s3_bronze_uri)
        .bind(&snap.source_provider)
        .bind(snap.authority_tier as i16)
        .bind(snap.published_at)
        .bind(snap.fetched_at)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| PortError::Storage(format!("写入 raw_snapshots 失败：{e}")))?;

        let is_duplicate = inserted.is_none();
        if !is_duplicate {
            let payload = serde_json::json!({
                "snapshot_id": snap.id,
                "tenant_id": snap.tenant_id,
                "topic_id": topic_id,
                "canonical_url": snap.canonical_url,
                "s3_bronze_uri": snap.s3_bronze_uri,
                "title": title,
                "site_name": site_name,
                "authority_tier": snap.authority_tier as u8,
            });
            sqlx::query(
                "INSERT INTO outbox_events (id, tenant_id, subject, payload_json)
                 VALUES ($1, $2, 'intel.raw.snapshot_captured.v1', $3)",
            )
            .bind(Uuid::now_v7())
            .bind(snap.tenant_id)
            .bind(payload)
            .execute(&mut *tx)
            .await
            .map_err(|e| PortError::Storage(format!("写入 outbox_events 失败：{e}")))?;
        }
        tx.commit().await.map_err(|e| PortError::Storage(e.to_string()))?;
        Ok((snap.clone(), is_duplicate))
    }

    async fn insert_document_with_chunks(&self, doc: &CleanedDocument, chunks: &[DocumentChunk]) -> Result<(), PortError> {
        let mut tx = self.pool.begin().await.map_err(|e| PortError::Storage(e.to_string()))?;
        sqlx::query(
            "INSERT INTO documents (id, tenant_id, topic_id, snapshot_id, title, canonical_url, site_name, authority_tier, simhash64, noise_ratio, is_duplicate, clean_text, language, published_at, created_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)",
        )
        .bind(doc.id)
        .bind(doc.tenant_id)
        .bind(doc.topic_id)
        .bind(doc.snapshot_id)
        .bind(&doc.title)
        .bind(&doc.canonical_url)
        .bind(&doc.site_name)
        .bind(doc.authority_tier as i16)
        .bind(doc.simhash64 as i64)
        .bind(doc.noise_ratio)
        .bind(doc.is_duplicate)
        .bind(&doc.clean_text)
        .bind(&doc.language)
        .bind(doc.published_at)
        .bind(doc.created_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| PortError::Storage(format!("写入 documents 失败：{e}")))?;

        for c in chunks {
            sqlx::query(
                "INSERT INTO document_chunks (id, tenant_id, document_id, chunk_index, byte_start, byte_end, text, text_sha256)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(c.id)
            .bind(c.tenant_id)
            .bind(c.document_id)
            .bind(c.chunk_index)
            .bind(c.byte_start)
            .bind(c.byte_end)
            .bind(&c.text)
            .bind(&c.text_sha256)
            .execute(&mut *tx)
            .await
            .map_err(|e| PortError::Storage(format!("写入 document_chunks 失败：{e}")))?;
        }
        tx.commit().await.map_err(|e| PortError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn insert_extractions_with_outbox(
        &self,
        tenant_id: Uuid,
        topic_id: Uuid,
        batch: &ExtractionBatch,
    ) -> Result<(), PortError> {
        let mut tx = self.pool.begin().await.map_err(|e| PortError::Storage(e.to_string()))?;
        for e in &batch.entities {
            sqlx::query(
                "INSERT INTO entities (id, tenant_id, topic_id, canonical_name, entity_type, region_code, mention_count)
                 VALUES ($1,$2,$3,$4,$5,$6,$7)
                 ON CONFLICT (tenant_id, topic_id, canonical_name, entity_type)
                 DO UPDATE SET mention_count = entities.mention_count + EXCLUDED.mention_count",
            )
            .bind(e.id)
            .bind(e.tenant_id)
            .bind(e.topic_id)
            .bind(&e.canonical_name)
            .bind(&e.entity_type)
            .bind(&e.region_code)
            .bind(e.mention_count)
            .execute(&mut *tx)
            .await
            .map_err(|err| PortError::Storage(format!("写入 entities 失败：{err}")))?;
        }
        for m in &batch.metrics {
            sqlx::query(
                "INSERT INTO extracted_metrics (id, tenant_id, topic_id, entity_name, metric_key, raw_value_text, normalized_value, unit_canonical, reporting_period, snapshot_id, document_id, chunk_id, char_start, char_end, verbatim_quote, quote_verified, authority_tier, extractor_version)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)",
            )
            .bind(m.id)
            .bind(m.tenant_id)
            .bind(m.topic_id)
            .bind(&m.entity_name)
            .bind(&m.metric_key)
            .bind(&m.raw_value_text)
            .bind(m.normalized_value)
            .bind(&m.unit_canonical)
            .bind(&m.reporting_period)
            .bind(m.citation.snapshot_id)
            .bind(m.citation.document_id)
            .bind(m.citation.chunk_id)
            .bind(m.citation.char_start)
            .bind(m.citation.char_end)
            .bind(&m.citation.verbatim_quote)
            .bind(m.citation.quote_verified)
            .bind(m.authority_tier as i16)
            .bind(&m.extractor_version)
            .execute(&mut *tx)
            .await
            .map_err(|err| PortError::Storage(format!("写入 extracted_metrics 失败：{err}")))?;
        }
        for c in &batch.claims {
            sqlx::query(
                "INSERT INTO claims (id, tenant_id, topic_id, subject_entity, statement, stance, confidence, verification_state, snapshot_id, document_id, chunk_id, char_start, char_end, verbatim_quote, quote_verified, extractor_version, created_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)",
            )
            .bind(c.id)
            .bind(c.tenant_id)
            .bind(c.topic_id)
            .bind(&c.subject_entity)
            .bind(&c.statement)
            .bind(&c.stance)
            .bind(c.confidence)
            .bind(&c.verification_state)
            .bind(c.citation.snapshot_id)
            .bind(c.citation.document_id)
            .bind(c.citation.chunk_id)
            .bind(c.citation.char_start)
            .bind(c.citation.char_end)
            .bind(&c.citation.verbatim_quote)
            .bind(c.citation.quote_verified)
            .bind(&c.extractor_version)
            .bind(c.created_at)
            .execute(&mut *tx)
            .await
            .map_err(|err| PortError::Storage(format!("写入 claims 失败：{err}")))?;
        }
        for r in &batch.relations {
            sqlx::query(
                "INSERT INTO entity_relations (id, tenant_id, topic_id, source_entity, target_entity, relation_type, confidence, verbatim_quote)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(r.id)
            .bind(r.tenant_id)
            .bind(r.topic_id)
            .bind(&r.source_entity)
            .bind(&r.target_entity)
            .bind(&r.relation_type)
            .bind(r.confidence)
            .bind(&r.verbatim_quote)
            .execute(&mut *tx)
            .await
            .map_err(|err| PortError::Storage(format!("写入 entity_relations 失败：{err}")))?;
        }
        for ct in &batch.contradictions {
            sqlx::query(
                "INSERT INTO contradictions (id, tenant_id, topic_id, entity_name, metric_key, reporting_period, value_a, value_b, reason, detected_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            )
            .bind(ct.id)
            .bind(ct.tenant_id)
            .bind(ct.topic_id)
            .bind(&ct.entity_name)
            .bind(&ct.metric_key)
            .bind(&ct.reporting_period)
            .bind(&ct.value_a)
            .bind(&ct.value_b)
            .bind(&ct.reason)
            .bind(ct.detected_at)
            .execute(&mut *tx)
            .await
            .map_err(|err| PortError::Storage(format!("写入 contradictions 失败：{err}")))?;
        }

        // Emit projection event atomically inside the same ACID transaction.
        let payload = serde_json::json!({
            "tenant_id": tenant_id,
            "topic_id": topic_id,
            "claims_count": batch.claims.len(),
            "metrics_count": batch.metrics.len(),
            "contradictions_count": batch.contradictions.len(),
        });
        sqlx::query(
            "INSERT INTO outbox_events (id, tenant_id, subject, payload_json)
             VALUES ($1, $2, 'intel.knowledge.fact_extracted.v1', $3)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(payload)
        .execute(&mut *tx)
        .await
        .map_err(|e| PortError::Storage(format!("写入 outbox_events 失败：{e}")))?;

        tx.commit().await.map_err(|e| PortError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn upsert_run(&self, run: &WorkflowRun) -> Result<(), PortError> {
        sqlx::query(
            "INSERT INTO workflow_runs (id, tenant_id, topic_id, workflow_kind, objective, status, budget_json, evidence_bundle_json, article_json, input_json, artifact_json, input_tokens, cached_input_tokens, output_tokens, cost_usd, turns_used, tool_calls_used, error, created_at, updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20)
             ON CONFLICT (id) DO UPDATE SET
               workflow_kind = EXCLUDED.workflow_kind,
               status = EXCLUDED.status,
               evidence_bundle_json = EXCLUDED.evidence_bundle_json,
               article_json = EXCLUDED.article_json,
               input_json = EXCLUDED.input_json,
               artifact_json = EXCLUDED.artifact_json,
               input_tokens = EXCLUDED.input_tokens,
               cached_input_tokens = EXCLUDED.cached_input_tokens,
               output_tokens = EXCLUDED.output_tokens,
               cost_usd = EXCLUDED.cost_usd,
               turns_used = EXCLUDED.turns_used,
               tool_calls_used = EXCLUDED.tool_calls_used,
               error = EXCLUDED.error,
               updated_at = EXCLUDED.updated_at",
        )
        .bind(run.id)
        .bind(run.tenant_id)
        .bind(run.topic_id)
        .bind(&run.workflow_kind)
        .bind(&run.objective)
        .bind(&run.status)
        .bind(serde_json::to_value(&run.budget).map_err(|e| PortError::Storage(e.to_string()))?)
        .bind(run.evidence_bundle.as_ref().map(|b| serde_json::to_value(b).ok()).flatten())
        .bind(run.article.as_ref().map(|a| serde_json::to_value(a).ok()).flatten())
        .bind(&run.input_json)
        .bind(&run.artifact_json)
        .bind(run.usage.input_tokens as i64)
        .bind(run.usage.cached_input_tokens as i64)
        .bind(run.usage.output_tokens as i64)
        .bind(run.usage.cost_usd)
        .bind(run.usage.turns_used as i32)
        .bind(run.usage.tool_calls_used as i32)
        .bind(&run.error)
        .bind(run.created_at)
        .bind(run.updated_at)
        .execute(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("写入 workflow_runs 失败：{e}")))?;
        Ok(())
    }

    async fn get_run(&self, run_id: Uuid) -> Result<Option<WorkflowRun>, PortError> {
        let row = sqlx::query(
            "SELECT id, tenant_id, topic_id, workflow_kind, objective, status, budget_json, evidence_bundle_json, article_json, input_json, artifact_json,
                    input_tokens, cached_input_tokens, output_tokens, cost_usd, turns_used, tool_calls_used, error, created_at, updated_at
             FROM workflow_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| PortError::Storage(format!("读取 workflow_runs 失败：{e}")))?;
        let Some(r) = row else { return Ok(None) };
        let budget = serde_json::from_value(r.get("budget_json")).unwrap_or_default();
        let evidence_bundle = r
            .get::<Option<serde_json::Value>, _>("evidence_bundle_json")
            .and_then(|v| serde_json::from_value(v).ok());
        let article = r
            .get::<Option<serde_json::Value>, _>("article_json")
            .and_then(|v| serde_json::from_value(v).ok());
        Ok(Some(WorkflowRun {
            id: r.get("id"),
            tenant_id: r.get("tenant_id"),
            topic_id: r.get("topic_id"),
            workflow_kind: r.get("workflow_kind"),
            objective: r.get("objective"),
            status: r.get("status"),
            budget,
            usage: shared_kernel::BudgetUsage {
                turns_used: r.get::<i32, _>("turns_used") as u32,
                tool_calls_used: r.get::<i32, _>("tool_calls_used") as u32,
                input_tokens: r.get::<i64, _>("input_tokens") as u64,
                cached_input_tokens: r.get::<i64, _>("cached_input_tokens") as u64,
                output_tokens: r.get::<i64, _>("output_tokens") as u64,
                cost_usd: r.get::<f64, _>("cost_usd"),
            },
            evidence_bundle,
            article,
            input_json: r.get("input_json"),
            artifact_json: r.get("artifact_json"),
            error: r.get("error"),
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
        }))
    }
}
