# syntax=docker/dockerfile:1

# ---- Stage 1: build frontend (Vite output -> embedded web assets) ----
FROM node:22-alpine AS frontend
WORKDIR /build
COPY frontend-react/package.json frontend-react/package-lock.json ./frontend-react/
RUN cd frontend-react && npm ci --no-audit --no-fund
COPY frontend-react/ ./frontend-react/
RUN cd frontend-react && npm run build

# ---- Stage 2: build Rust backend (release-optimized, embedded frontend) ----
FROM rust:1-bookworm AS backend
WORKDIR /src
COPY server-rs/Cargo.toml server-rs/Cargo.lock ./server-rs/
COPY server-rs/src ./server-rs/src
COPY --from=frontend /build/server/internal/app/webdist ./server/internal/app/webdist
RUN cargo build --release --manifest-path server-rs/Cargo.toml

# ---- Stage 3: runtime (minimal image, ca-certs + tzdata, non-root) ----
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tzdata curl && \
    rm -rf /var/lib/apt/lists/* && \
    useradd -u 10001 -m app
WORKDIR /app
COPY --from=backend /src/server-rs/target/release/jmaura-rs ./jmaura
RUN mkdir -p /data && chown -R app:app /app /data
VOLUME ["/data"]
USER app
ENV JM_AURA_HOST=0.0.0.0 \
    JM_AURA_DATA_DIR=/data \
    MIMALLOC_PURGE_DELAY=0
EXPOSE 8000
ENTRYPOINT ["/app/jmaura"]
