use clickhouse::{Client, Row};
use ports::PortError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Row, Serialize, Deserialize)]
pub struct FactClaimOlapRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub tenant_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub topic_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub claim_id: Uuid,
    pub subject_entity: String,
    pub authority_tier: u8,
    pub stance: String,
    pub quote_verified: u8,
    pub verification_status: String,
    pub event_time_ms: i64,
    pub version: u64,
}

#[derive(Debug, Clone, Row, Serialize, Deserialize)]
pub struct TopicPulseRow {
    pub authority_tier: u8,
    pub claims: u64,
    pub verified: u64,
    pub contested: u64,
}

/// Real ClickHouse Gold OLAP projector & query adapter (official HTTP RowBinary crate).
#[derive(Clone)]
pub struct ClickHouseClient {
    client: Client,
}

impl ClickHouseClient {
    pub fn from_env() -> Result<Self, PortError> {
        let url = std::env::var("CLICKHOUSE_URL")
            .map_err(|_| PortError::MissingConfig("必须配置 CLICKHOUSE_URL（例如 http://127.0.0.1:8123）".into()))?;
        let db = std::env::var("CLICKHOUSE_DB").unwrap_or_else(|_| "yuncai_olap".into());
        let user = std::env::var("CLICKHOUSE_USER").unwrap_or_else(|_| "intel".into());
        let password = std::env::var("CLICKHOUSE_PASSWORD").unwrap_or_else(|_| "intel_ch_dev".into());
        let client = Client::default()
            .with_url(url)
            .with_database(db)
            .with_user(user)
            .with_password(password);
        Ok(Self { client })
    }

    /// Batched RowBinary insert — never does single-row INSERT spam.
    pub async fn insert_claims_batch(&self, rows: &[FactClaimOlapRow]) -> Result<(), PortError> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut insert = self
            .client
            .insert("fact_claims_olap")
            .map_err(|e| PortError::Storage(format!("ClickHouse 构造 inserter 失败：{e}")))?;
        for r in rows {
            insert
                .write(r)
                .await
                .map_err(|e| PortError::Storage(format!("ClickHouse 写入行失败：{e}")))?;
        }
        insert
            .end()
            .await
            .map_err(|e| PortError::Storage(format!("ClickHouse 提交批次失败：{e}")))?;
        Ok(())
    }

    pub async fn query_topic_pulse(&self, tenant_id: Uuid, topic_id: Uuid) -> Result<Vec<TopicPulseRow>, PortError> {
        let rows = self
            .client
            .query(
                "SELECT authority_tier,
                        sum(claim_count) AS claims,
                        sum(verified_quote_cnt) AS verified,
                        sum(contested_cnt) AS contested
                 FROM mv_topic_pulse_1m_target
                 WHERE tenant_id = ? AND topic_id = ?
                 GROUP BY authority_tier
                 ORDER BY authority_tier",
            )
            .bind(tenant_id.to_string())
            .bind(topic_id.to_string())
            .fetch_all::<TopicPulseRow>()
            .await
            .map_err(|e| PortError::Storage(format!("ClickHouse 聚合查询失败：{e}")))?;
        Ok(rows)
    }
}
