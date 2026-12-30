# syntax=docker/dockerfile:1
# Multi-stage Dockerfile for yuncai-intel (4 Rust microservices + React SPA)

FROM node:22-bookworm-slim AS web-builder
WORKDIR /app/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM rust:1.88-bookworm AS rust-builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY proto/ ./proto/
COPY crates/ ./crates/
COPY services/ ./services/
RUN cargo build --release -j 2 \
    -p intel-ingestor \
    -p intel-decomposer \
    -p intel-orchestrator \
    -p intel-gateway

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=rust-builder /app/target/release/intel-ingestor /usr/local/bin/
COPY --from=rust-builder /app/target/release/intel-decomposer /usr/local/bin/
COPY --from=rust-builder /app/target/release/intel-orchestrator /usr/local/bin/
COPY --from=rust-builder /app/target/release/intel-gateway /usr/local/bin/
COPY --from=web-builder /app/web/dist /app/web/dist
EXPOSE 8088 50051 50052
CMD ["intel-gateway"]
