# syntax=docker/dockerfile:1

FROM rust:1-slim-bookworm AS builder

WORKDIR /app

# Copy workspace manifests first for dependency caching
COPY Cargo.toml Cargo.lock ./
COPY crates/drive-core/Cargo.toml crates/drive-core/Cargo.toml
COPY crates/drive-server/Cargo.toml crates/drive-server/Cargo.toml
COPY crates/drive-cli/Cargo.toml crates/drive-cli/Cargo.toml

# Copy full workspace source (including embedded SQLx migrations)
COPY crates ./crates

RUN cargo build --release --locked -p drive-server \
    && strip target/release/drive-server

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home --shell /usr/sbin/nologin drive \
    && mkdir -p /data/blobs/tmp \
    && chown -R drive:drive /data

COPY --from=builder /app/target/release/drive-server /usr/local/bin/drive-server

USER drive
WORKDIR /data

ENV DATA_DIR=/data \
    BIND_ADDR=0.0.0.0:8080 \
    MAX_BLOB_BYTES=2097152 \
    GC_INTERVAL_SECS=3600 \
    GC_GRACE_SECS=604800 \
    RUST_LOG=drive_server=info,tower_http=info

EXPOSE 8080
VOLUME ["/data"]

HEALTHCHECK --interval=15s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -sf http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/usr/local/bin/drive-server"]
