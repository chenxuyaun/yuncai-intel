# yuncai-intel — 分布式 Rust DDD 情报采集、数字大屏与多智能体内容平台

独立工程（不修改现有 `apps/yunshuo` 或根 `Cargo.toml`）。

## 1. 数据平面（Docker Compose）
```powershell
# 核心 3 容器（PG 18 + pgvector / NATS JetStream / SeaweedFS S3）
docker compose up -d

# 可选 OLAP 扩展（ClickHouse + Meilisearch）
docker compose --profile olap up -d
```

## 2. 4 个独立微服务（tonic gRPC + NATS JetStream + Transactional Outbox）
1. `cargo run --bin intel-ingestor`（`:50051` gRPC + Outbox Relay → NATS `STREAM_RAW`）
2. `cargo run --bin intel-decomposer`（消费 NATS `STREAM_RAW` → 清洗/拆解/逐字回查/矛盾检测 → PG 18 + 可选 ClickHouse）
3. `cargo run --bin intel-orchestrator`（`:50052` gRPC → 调 `ingestor` gRPC + 4 维预算拦截 + 读真 `claims` 冻结 + 流式写作 + Ed25519 审批 + 微信草稿箱）
4. `cargo run --bin intel-gateway`（`:8088` Axum BFF + OpenAPI 3.1 `/openapi.json` + AG-UI SSE + `/ws/command` + 只读 `/mcp` + 托管 `web/dist`）

## 3. 前端数字大屏
```powershell
cd web && npm install --registry=https://registry.npmmirror.com && npm run build
```
打开 `http://127.0.0.1:8088`。
