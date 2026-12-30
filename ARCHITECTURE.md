# yuncai-intel Architecture

Distributed Rust DDD intelligence & grounded publishing platform with a live Swiss-blueprint architecture viewer (`@xyflow/react` + ECharts Flame timeline).

## Topology & Ports

| Component | Port | Responsibility |
| :--- | :--- | :--- |
| `intel-gateway` | `127.0.0.1:8088` | Axum BFF, OpenAPI 3.1 (`/openapi.json`), SSE bridge, WebSocket (`/ws/command`), read-only MCP (`/mcp`), server-side redaction, live workspace manifest (`/api/v1/architecture/manifest`), static SPA (`web/dist`) |
| `intel-orchestrator` | `127.0.0.1:50052` | tonic gRPC DAG scheduler, 4D budget enforcement, `FrozenEvidenceBundle` freezing, fork rewriting, Ed25519 approval verification, WeChat draft-only push |
| `intel-ingestor` | `127.0.0.1:50051` | tonic gRPC search & fetch, SSRF custom DNS guard (blocks private/loopback/CGNAT/metadata), SeaweedFS Zstd writes, ACID PG18 Outbox + relay |
| `intel-decomposer` | worker | Durable pull consumer (`decomposer_v1`) on NATS `STREAM_RAW`, cleaning/SimHash/UTF-8 chunking, verbatim-quote verification, contradiction detection, idempotent `processed_events` |
| PostgreSQL 18 (`pgvector`) | `127.0.0.1:5439` | Silver OLTP source of truth (14 tables, `uuidv7()`, Transactional Outbox, append-only SHA-256 `audit_log_chain`) |
| NATS JetStream | `127.0.0.1:4222` / `8222` | `STREAM_RAW`, `STREAM_KNOWLEDGE`, `STREAM_AGUI`, `STREAM_DLQ` + monitor `/jsz` |
| SeaweedFS S3 | `127.0.0.1:8333` / `9333` | Bronze content-addressed `.zst` raw snapshot storage (`intel-bronze`) |

## Workspace Layout (17 Crates)

- **Services (4)**: `intel-gateway`, `intel-orchestrator`, `intel-ingestor`, `intel-decomposer`
- **Core & Contracts (4)**: `domain-core` (zero I/O), `shared-kernel`, `ports`, `contracts-proto` (`protox` pure-Rust compilation)
- **Adapters & Telemetry (9)**: `infra-postgres`, `infra-nats`, `infra-seaweedfs`, `infra-deepseek`, `infra-model-router`, `infra-wechat`, `infra-clickhouse` (optional), `infra-ssrf`, `obs-telemetry`

## Hard Invariants

1. **`domain-core` zero I/O**: verified live by `GET /api/v1/architecture/manifest` (`forbidden_domain_deps: []`).
2. **Draft-only WeChat adapter**: physically contains no `/cgi-bin/freepublish` or mass-send endpoint; uploads default `900×383` cover via `/cgi-bin/material/add_material?type=image` when `WECHAT_DEFAULT_THUMB_MEDIA_ID` is unset.
3. **Immutable evidence & cryptographic approval**: `FrozenEvidenceBundle` locks `bundle_sha256` before drafting and supports zero-scrape fork rewrites; Ed25519 `HumanApprovalToken` binds `article_sha256`, and any edit rehashes the article and invalidates prior approvals.
4. **Transactional Outbox + append-only audit chain**: domain rows and outbox events commit in one transaction; edits, approvals, rejections, and draft pushes chain via `prev_entry_hash → entry_hash`.
5. **Server-side redaction**: `intel-gateway` scrubs URL secrets, auth headers/cookies, API keys, DSN passwords, and metadata IPs before returning inspector payloads.
6. **Honest runtime states**: UI distinguishes `LIVE`, `DORMANT` (ClickHouse adapter, multi-tenant RLS), and `PLANNED` (OTLP Collector, `rmcp` SDK) and never fabricates metrics.

## Architecture Decision Records

- [ADR-001：模型中心与跨服务热路由架构](docs/model-center-adr.md)（Implemented P0+P1+P2 — 能力角色路由 UI、Anthropic 协议、`infra-model-router` 与 NATS 热重载契约）
