FROM rust:1.88-bookworm AS builder

WORKDIR /pouw-project

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    git \
    libssl-dev \
    libzmq3-dev \
    pkg-config \
    protobuf-compiler \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && printf 'fn main() {}\n' > src/main.rs \
    && cargo build \
    && rm -rf src target/debug/deps/pouw_engine*

COPY src ./src
RUN cargo build

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    libzmq5 \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /pouw-project/target/debug/pouw-engine /usr/local/bin/pouw-engine

ENTRYPOINT ["/usr/local/bin/pouw-engine"]
