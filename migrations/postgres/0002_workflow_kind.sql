-- Pluggable multi-workflow support: backward-compatible extension of workflow_runs.
-- Existing rows default to 'intel_article' and retain evidence_bundle_json / article_json.
ALTER TABLE workflow_runs
    ADD COLUMN IF NOT EXISTS workflow_kind TEXT NOT NULL DEFAULT 'intel_article',
    ADD COLUMN IF NOT EXISTS input_json JSONB,
    ADD COLUMN IF NOT EXISTS artifact_json JSONB;

CREATE INDEX IF NOT EXISTS idx_workflow_runs_kind
    ON workflow_runs (tenant_id, workflow_kind, created_at DESC);
