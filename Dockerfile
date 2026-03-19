# Stage 1: Build
FROM rust:1.83-bookworm AS builder

WORKDIR /build

# Cache dependencies by building them first
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs && echo "" > src/lib.rs \
    && cargo build --release \
    && rm -rf src

# Build the actual binary
COPY src/ src/
RUN touch src/main.rs src/lib.rs && cargo build --release

# Stage 2: Runtime
FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/*

# Create non-root user
RUN groupadd -r rhizome && useradd -r -g rhizome -m rhizome

COPY --from=builder /build/target/release/rhizome /usr/local/bin/rhizome

# Data directory — configured via RHIZOME_DATA_DIR env var (12-factor)
RUN mkdir -p /data && chown rhizome:rhizome /data
ENV RHIZOME_DATA_DIR=/data

USER rhizome

ENTRYPOINT ["/usr/local/bin/rhizome"]
CMD ["serve"]
