-- ClickHouse Gold OLAP Projection Schema
CREATE TABLE IF NOT EXISTS fact_claims_olap (
    tenant_id UUID,
    topic_id UUID,
    claim_id UUID,
    subject_entity String,
    authority_tier UInt8,
    stance LowCardinality(String),
    quote_verified UInt8,
    verification_status LowCardinality(String),
    event_time DateTime64(3, 'UTC'),
    version UInt64
) ENGINE = ReplacingMergeTree(version)
PARTITION BY toYYYYMM(event_time)
ORDER BY (tenant_id, topic_id, event_time, claim_id);

CREATE TABLE IF NOT EXISTS mv_topic_pulse_1m_target (
    tenant_id UUID,
    topic_id UUID,
    bucket_1m DateTime('UTC'),
    authority_tier UInt8,
    claim_count SimpleAggregateFunction(sum, UInt64),
    verified_quote_cnt SimpleAggregateFunction(sum, UInt64),
    contested_cnt SimpleAggregateFunction(sum, UInt64)
) ENGINE = AggregatingMergeTree()
PARTITION BY toYYYYMM(bucket_1m)
ORDER BY (tenant_id, topic_id, bucket_1m, authority_tier);

CREATE MATERIALIZED VIEW IF NOT EXISTS mv_topic_pulse_1m TO mv_topic_pulse_1m_target AS
SELECT
    tenant_id,
    topic_id,
    toStartOfMinute(event_time) AS bucket_1m,
    authority_tier,
    count() AS claim_count,
    sum(quote_verified) AS verified_quote_cnt,
    sum(if(verification_status = 'contested', 1, 0)) AS contested_cnt
FROM fact_claims_olap
GROUP BY tenant_id, topic_id, bucket_1m, authority_tier;
