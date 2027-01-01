# syntax=docker/dockerfile:1

FROM rust:1-slim-trixie AS source

WORKDIR /app

# Copy workspace manifests first for dependency caching
COPY Cargo.toml Cargo.lock ./
COPY crates/drive-core/Cargo.toml crates/drive-core/Cargo.toml
COPY crates/drive-server/Cargo.toml crates/drive-server/Cargo.toml
COPY crates/drive-cli/Cargo.toml crates/drive-cli/Cargo.toml

# Copy full workspace source (including embedded SQLx migrations)
COPY crates ./crates

FROM source AS builder
RUN cargo build --release --locked -p drive-server \
    && strip target/release/drive-server \
    && mkdir -p /empty/data/blobs/tmp

# The setup page, see crates/drive-setup: docker build --target setup .
FROM source AS setup-builder
RUN cargo build --release --locked -p drive-setup \
    && strip target/release/drive-setup

FROM debian:trixie-slim AS setup
# The upgrade brings what was fixed since Debian last made its image.
RUN apt-get update \
    && apt-get upgrade -y \
    && apt-get install -y --no-install-recommends ca-certificates openssl \
    && rm -rf /var/lib/apt/lists/*
# Only the program that talks to Docker, and not Docker itself.
COPY --from=docker:cli /usr/local/bin/docker /usr/local/bin/docker
COPY deploy/install.sh /usr/share/opsdesk-drive/install.sh
COPY --from=setup-builder /app/target/release/drive-setup /usr/local/bin/drive-setup
EXPOSE 8443
ENTRYPOINT ["/usr/local/bin/drive-setup"]

# Last, as this is what is built without a target.
# Debian with nothing but what a program needs to run: no shell, no package manager and no curl. So there is little
# that can have a hole, and nothing to use for somebody who finds one.
FROM gcr.io/distroless/cc-debian13 AS runtime

# The numbers are those of the folders on servers that run already.
COPY --from=builder --chown=10001:999 /empty/ /
COPY --from=builder /app/target/release/drive-server /usr/local/bin/drive-server

USER 10001:999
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
    CMD ["/usr/local/bin/drive-server", "healthy"]

ENTRYPOINT ["/usr/local/bin/drive-server"]
