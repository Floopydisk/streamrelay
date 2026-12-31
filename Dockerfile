# syntax=docker/dockerfile:1.7

# -----------------------------------------------------------------------------
# Stage 1: Build headless stream-bond-relay only (excludes Slint GUI & Windows crates)
# -----------------------------------------------------------------------------
FROM rust:1-slim-bookworm AS builder

WORKDIR /app

# Copy only workspace root manifest and headless relay crate manifests first
# so Cargo never fetches or compiles Slint GUI / Windows dependencies.
COPY Cargo.toml ./
COPY crates/proto/Cargo.toml crates/proto/Cargo.toml
COPY crates/linux-relay/Cargo.toml crates/linux-relay/Cargo.toml

# Prune workspace members inside the container to headless relay crates only
RUN awk ' \
    /^members = \[/{ print "members = [\"crates/proto\", \"crates/linux-relay\"]"; skip=1; next } \
    skip && /^\]/{ skip=0; next } \
    !skip{ print } \
' Cargo.toml > Cargo.toml.tmp && mv Cargo.toml.tmp Cargo.toml

# Pre-build third-party dependencies for fast Docker layer caching
RUN mkdir -p crates/proto/src crates/linux-relay/src \
    && printf '// stub\n' > crates/proto/src/lib.rs \
    && printf '// stub\n' > crates/linux-relay/src/lib.rs \
    && printf 'fn main() {}\n' > crates/linux-relay/src/main.rs \
    && cargo build --release -p linux-relay --bin stream-bond-relay

# Copy actual crate sources and build final release binary
RUN rm -rf crates/proto/src crates/linux-relay/src
COPY crates/proto/src crates/proto/src
COPY crates/linux-relay/src crates/linux-relay/src

RUN touch crates/proto/src/lib.rs crates/linux-relay/src/lib.rs crates/linux-relay/src/main.rs \
    && cargo build --release -p linux-relay --bin stream-bond-relay \
    && /app/target/release/stream-bond-relay --version

# -----------------------------------------------------------------------------
# Stage 2: Minimal distroless non-root runtime image (~25 MB, zero shell)
# -----------------------------------------------------------------------------
FROM gcr.io/distroless/cc-debian12:nonroot AS runtime

LABEL org.opencontainers.image.title="stream-bond-relay" \
      org.opencontainers.image.description="Headless multi-path UDP channel-bonding cloud relay for Stream.Bond" \
      org.opencontainers.image.licenses="MIT"

COPY --from=builder /app/target/release/stream-bond-relay /usr/local/bin/stream-bond-relay
COPY --chown=nonroot:nonroot config/linux-relay.toml /etc/streambond/linux-relay.toml

# Configure via environment variables without shell or filesystem access:
#   STREAM_BOND_AUTH_TOKEN="<your-secret>"  (or "auto" to generate & print on startup)
#   STREAM_BOND_BIND_ADDR="0.0.0.0:41000"
#   STREAM_BOND_HEALTH_ADDR="0.0.0.0:41001" (HTTP GET /health, /healthz, /readyz; set "disabled" to turn off)
#   STREAM_BOND_MAX_WINDOW="2048"
#   STREAM_BOND_MAX_JITTER_MS="60"
ENV STREAM_BOND_CONFIG="/etc/streambond/linux-relay.toml" \
    STREAM_BOND_BIND_ADDR="0.0.0.0:41000" \
    STREAM_BOND_HEALTH_ADDR="0.0.0.0:41001" \
    STREAM_BOND_AUTH_TOKEN=""

EXPOSE 41000/udp
EXPOSE 41001/tcp

USER nonroot:nonroot

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/stream-bond-relay", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/stream-bond-relay"]
CMD ["--config", "/etc/streambond/linux-relay.toml"]
