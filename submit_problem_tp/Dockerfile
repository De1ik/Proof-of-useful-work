FROM rust:1.88-bookworm AS builder

WORKDIR /submit-problem

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    git \
    libssl-dev \
    libzmq3-dev \
    pkg-config \
    protobuf-compiler \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    libzmq5 \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /submit-problem/target/debug/submit_problem_tp /usr/local/bin/submit_problem_tp
COPY --from=builder /submit-problem/target/debug/submit_problem_client /usr/local/bin/submit_problem_client

ENTRYPOINT ["submit_problem_tp"]
