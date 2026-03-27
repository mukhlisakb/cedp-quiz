# ─────────────────────────────────────────────
# Stage 1: Build
# ─────────────────────────────────────────────
FROM rust:1.76-slim AS builder

WORKDIR /app

# Install build deps
RUN apt-get update && apt-get install -y \
    pkg-config \
    libssl-dev \
    && rm -rf /var/lib/apt/lists/*

# Cache dependencies first
COPY Cargo.toml ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs
RUN cargo build --release
RUN rm -f target/release/deps/rust_stress_sim*

# Build the real source
COPY src ./src
RUN cargo build --release

# ─────────────────────────────────────────────
# Stage 2: Runtime
# ─────────────────────────────────────────────
FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y \
    ca-certificates \
    curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY --from=builder /app/target/release/rust-stress-sim /app/rust-stress-sim

# Default env vars (overridable in docker-compose or CLI)
ENV LEAK_THRESHOLD_MB=100
ENV QUERY_TIMEOUT_MS=800
ENV MAX_CONCURRENT_QUERIES=3
ENV RUST_LOG=info

EXPOSE 8080

HEALTHCHECK --interval=5s --timeout=3s --start-period=5s --retries=3 \
    CMD curl -f http://localhost:8080/health || exit 1

CMD ["/app/rust-stress-sim"]
