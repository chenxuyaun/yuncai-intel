-- PostgreSQL 18 Silver OLTP Source of Truth
-- Native UUIDv7, halfvec pgvector, Transactional Outbox, Append-Only SHA-256 Audit Chain
CREATE EXTENSION IF NOT EXISTS vector;

CREATE TABLE IF NOT EXISTS topics (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    title TEXT NOT NULL,
    query TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS raw_snapshots (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    canonical_url TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    s3_bronze_uri TEXT NOT NULL,
    source_provider TEXT NOT NULL,
    authority_tier SMALLINT NOT NULL CHECK (authority_tier BETWEEN 1 AND 4),
    published_at TIMESTAMPTZ,
    fetched_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, content_sha256)
);

CREATE TABLE IF NOT EXISTS documents (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    topic_id UUID NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    snapshot_id UUID NOT NULL REFERENCES raw_snapshots(id),
    title TEXT NOT NULL,
    canonical_url TEXT NOT NULL,
    site_name TEXT NOT NULL DEFAULT '',
    authority_tier SMALLINT NOT NULL,
    simhash64 BIGINT NOT NULL,
    noise_ratio REAL NOT NULL DEFAULT 0.0,
    is_duplicate BOOLEAN NOT NULL DEFAULT false,
    clean_text TEXT NOT NULL,
    language TEXT NOT NULL DEFAULT 'zh',
    published_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_docs_tenant_topic ON documents (tenant_id, topic_id);

CREATE TABLE IF NOT EXISTS document_chunks (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    document_id UUID NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    chunk_index INT NOT NULL,
    byte_start INT NOT NULL,
    byte_end INT NOT NULL,
    text TEXT NOT NULL,
    text_sha256 TEXT NOT NULL,
    embedding HALFVEC(1536),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_chunks_doc ON document_chunks (tenant_id, document_id);

CREATE TABLE IF NOT EXISTS entities (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    topic_id UUID NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    canonical_name TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    region_code TEXT,
    mention_count INT NOT NULL DEFAULT 1,
    UNIQUE (tenant_id, topic_id, canonical_name, entity_type)
);

CREATE TABLE IF NOT EXISTS extracted_metrics (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    topic_id UUID NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    entity_name TEXT NOT NULL,
    metric_key TEXT NOT NULL,
    raw_value_text TEXT NOT NULL,
    normalized_value DOUBLE PRECISION NOT NULL,
    unit_canonical TEXT NOT NULL,
    reporting_period TEXT NOT NULL,
    snapshot_id UUID NOT NULL REFERENCES raw_snapshots(id),
    document_id UUID NOT NULL REFERENCES documents(id),
    chunk_id UUID NOT NULL REFERENCES document_chunks(id),
    char_start INT NOT NULL,
    char_end INT NOT NULL,
    verbatim_quote TEXT NOT NULL,
    quote_verified BOOLEAN NOT NULL DEFAULT false,
    authority_tier SMALLINT NOT NULL,
    extractor_version TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS claims (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    topic_id UUID NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    subject_entity TEXT NOT NULL,
    statement TEXT NOT NULL,
    stance TEXT NOT NULL,
    confidence REAL NOT NULL CHECK (confidence BETWEEN 0 AND 1),
    verification_state TEXT NOT NULL,
    snapshot_id UUID NOT NULL REFERENCES raw_snapshots(id),
    document_id UUID NOT NULL REFERENCES documents(id),
    chunk_id UUID NOT NULL REFERENCES document_chunks(id),
    char_start INT NOT NULL,
    char_end INT NOT NULL,
    verbatim_quote TEXT NOT NULL,
    quote_verified BOOLEAN NOT NULL DEFAULT false,
    extractor_version TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS entity_relations (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    topic_id UUID NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    source_entity TEXT NOT NULL,
    target_entity TEXT NOT NULL,
    relation_type TEXT NOT NULL,
    confidence REAL NOT NULL,
    verbatim_quote TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS contradictions (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    topic_id UUID NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    entity_name TEXT NOT NULL,
    metric_key TEXT NOT NULL,
    reporting_period TEXT NOT NULL,
    value_a TEXT NOT NULL,
    value_b TEXT NOT NULL,
    reason TEXT NOT NULL,
    detected_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS workflow_runs (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    topic_id UUID NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    objective TEXT NOT NULL,
    status TEXT NOT NULL,
    budget_json JSONB NOT NULL,
    evidence_bundle_json JSONB,
    article_json JSONB,
    input_tokens BIGINT NOT NULL DEFAULT 0,
    cached_input_tokens BIGINT NOT NULL DEFAULT 0,
    output_tokens BIGINT NOT NULL DEFAULT 0,
    cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    turns_used INT NOT NULL DEFAULT 0,
    tool_calls_used INT NOT NULL DEFAULT 0,
    error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS agent_checkpoints (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    run_id UUID NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    branch_id UUID NOT NULL,
    parent_checkpoint_id UUID REFERENCES agent_checkpoints(id),
    node_name TEXT NOT NULL,
    idempotency_key TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL,
    summary TEXT NOT NULL,
    input_tokens BIGINT NOT NULL DEFAULT 0,
    cached_input_tokens BIGINT NOT NULL DEFAULT 0,
    output_tokens BIGINT NOT NULL DEFAULT 0,
    cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    latency_ms BIGINT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Transactional Outbox (written in same ACID TX as domain rows, relayed via SKIP LOCKED -> NATS JetStream)
CREATE TABLE IF NOT EXISTS outbox_events (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    tenant_id UUID NOT NULL,
    subject TEXT NOT NULL,
    payload_json JSONB NOT NULL,
    attempts INT NOT NULL DEFAULT 0,
    published_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_outbox_pending ON outbox_events (created_at) WHERE published_at IS NULL;

-- Append-only SHA-256 Hash Chain Audit Log (UPDATE/DELETE prohibited by application role)
CREATE TABLE IF NOT EXISTS audit_log_chain (
    seq_id BIGSERIAL PRIMARY KEY,
    tenant_id UUID NOT NULL,
    actor_id TEXT NOT NULL,
    action TEXT NOT NULL,
    resource_id UUID NOT NULL,
    payload_json JSONB NOT NULL,
    prev_entry_hash TEXT NOT NULL,
    entry_hash TEXT NOT NULL UNIQUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Durable consumer idempotency log for projections
CREATE TABLE IF NOT EXISTS processed_events (
    event_id UUID NOT NULL,
    consumer_name TEXT NOT NULL,
    processed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (event_id, consumer_name)
);
