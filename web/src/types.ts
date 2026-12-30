export interface RunSummary {
  id: string;
  topic_id?: string;
  workflow_kind?: string;
  objective: string;
  status: string;
  cost_usd: number;
  created_at?: string;
  checkpoints: { id: string; node_name: string; status: string; summary: string; latency_ms: number }[];
  evidence_bundle?: { bundle_sha256: string; items: EvidenceItem[] } | null;
  article?: ArticleDraft | null;
  artifact_json?: Record<string, unknown> | null;
}

export interface EvidenceItem {
  ref_code: string;
  source_title: string;
  canonical_url: string;
  authority_tier?: string;
  verbatim_quote: string;
}

export interface ArticleDraft {
  id: string;
  title: string;
  markdown: string;
  article_sha256: string;
  valid_citations: string[];
  invalid_citations: string[];
  citation_coverage: number;
}

export interface TraceCheckpoint {
  id: string;
  branch_id: string;
  parent_checkpoint_id?: string | null;
  node_name: string;
  idempotency_key: string;
  status: string;
  summary: string;
  input_tokens: number;
  cached_input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  latency_ms: number;
  created_at: string;
}

export interface TraceSnapshot {
  id: string;
  canonical_url: string;
  content_sha256: string;
  s3_bronze_uri: string;
  source_provider: string;
  authority_tier: number;
  fetched_at: string;
}

export interface TraceOutbox {
  id: string;
  subject: string;
  attempts: number;
  published_at?: string | null;
  created_at: string;
  payload: Record<string, unknown>;
}

export interface TraceDocument {
  id: string;
  snapshot_id: string;
  title: string;
  canonical_url: string;
  site_name: string;
  authority_tier: number;
  noise_ratio: number;
  is_duplicate: boolean;
  language: string;
  char_len: number;
  chunk_count: number;
}

export interface TraceClaim {
  id: string;
  subject_entity: string;
  statement: string;
  stance: string;
  confidence: number;
  verification_state: string;
  verbatim_quote: string;
  quote_verified: boolean;
  source_title: string;
  canonical_url: string;
  authority_tier: number;
}

export interface TraceMetric {
  id: string;
  entity_name: string;
  metric_key: string;
  raw_value_text: string;
  unit_canonical: string;
  reporting_period: string;
  quote_verified: boolean;
  verbatim_quote: string;
}

export interface TraceAudit {
  seq_id: number;
  actor_id: string;
  action: string;
  resource_id: string;
  payload: Record<string, unknown>;
  prev_entry_hash: string;
  entry_hash: string;
  created_at: string;
}

export interface NatsStreamInfo {
  name: string;
  messages: number;
  bytes: number;
  consumers: {
    name: string;
    delivered: number;
    ack_floor: number;
    num_ack_pending: number;
    num_redelivered: number;
    num_pending: number;
  }[];
}

export interface RunTraceData {
  run: {
    id: string;
    topic_id: string;
    workflow_kind?: string;
    objective: string;
    status: string;
    budget: { max_turns: number; max_tool_calls: number; max_total_tokens: number; max_cost_usd: number };
    usage: { turns_used: number; tool_calls_used: number; input_tokens: number; cached_input_tokens: number; output_tokens: number; cost_usd: number };
    evidence_bundle?: { bundle_sha256: string; frozen_at?: string; items: EvidenceItem[] } | null;
    article?: ArticleDraft | null;
    input_json?: Record<string, unknown> | null;
    artifact_json?: Record<string, unknown> | null;
    error?: string | null;
    created_at: string;
    updated_at: string;
  };
  checkpoints: TraceCheckpoint[];
  snapshots: TraceSnapshot[];
  outbox_events: TraceOutbox[];
  processed_events_count: number;
  documents: TraceDocument[];
  claims: TraceClaim[];
  metrics: TraceMetric[];
  counts: {
    snapshots: number;
    outbox_total: number;
    outbox_published: number;
    documents: number;
    chunks: number;
    entities: number;
    relations: number;
    metrics: number;
    claims: number;
    verified_claims: number;
    contradictions: number;
  };
  audits: TraceAudit[];
  redaction_summary?: {
    masked_count: number;
    categories: string[];
    mode: string;
  };
  nats?: {
    available: boolean;
    error?: string;
    total_messages?: number;
    total_bytes?: number;
    streams?: NatsStreamInfo[];
  };
  gateway?: {
    service: string;
    postgres_connected: boolean;
    clickhouse_enabled: boolean;
    deepseek_configured: boolean;
    muse2api_configured?: boolean;
    freepublish_blocked: boolean;
    orchestrator_grpc_url: string;
  };
}

export interface CrateManifest {
  workspace: string;
  crate_count: number;
  edge_count: number;
  crates: {
    name: string;
    path: string;
    layer: 'service' | 'core' | 'contract' | 'adapter' | 'infra';
    deps: string[];
    zero_io: boolean;
    loc: number;
    files: number;
    description: string;
  }[];
  fitness: {
    domain_core_zero_io: boolean;
    freepublish_absent: boolean;
    forbidden_domain_deps: string[];
    freepublish_hits: string[];
  };
}

export interface EventFrameLite {
  seq: number;
  event_type: string;
  node_id?: string;
  message: string;
  payload?: { delta?: string };
}

export interface HealthDto {
  ok: boolean;
  service: string;
  postgres_connected: boolean;
  clickhouse_enabled: boolean;
  deepseek_configured: boolean;
  muse2api_configured?: boolean;
  freepublish_blocked: boolean;
}
