# FROM rust:buster as builder

# WORKDIR /pouw-project

# RUN apt-get update && apt-get install -y \
#     pkg-config \
#     libzmq3-dev \
#     protobuf-compiler \
#     curl \
#     unzip \
#     && apt-get clean \
#     && rm -rf /var/lib/apt/lists/* /tmp/* /var/tmp/*

# RUN curl -OL https://github.com/protocolbuffers/protobuf/releases/download/v3.15.6/protoc-3.15.6-linux-x86_64.zip \
#     && unzip protoc-3.15.6-linux-x86_64.zip -d /usr/local \
#     && rm protoc-3.15.6-linux-x86_64.zip

# COPY ./Cargo.toml ./Cargo.lock ./

# RUN mkdir src/ && \
#     echo "fn main() {println!(\"if you see this, the build broke\")}" > src/main.rs

# RUN cargo build && rm -f target/debug/deps/pouw_engine*

# COPY . .

# RUN cargo build

# FROM debian:buster-slim

# RUN apt-get update && apt-get install -y wget libzmq3-dev \
#     && apt-get remove -y wget \
#     && apt-get autoremove -y \
#     && apt-get clean \
#     && rm -rf /var/lib/apt/lists/*

# COPY --from=builder /pouw-project/target/debug/pouw-engine /usr/local/bin/pouw-engine

# COPY start.sh /usr/local/bin/start.sh
# RUN chmod +x /usr/local/bin/start.sh

# ENTRYPOINT ["/usr/local/bin/start.sh"]

# ---------------------------------------------------------------------------------------------
FROM rust:buster as builder

WORKDIR /pouw-project

RUN apt-get update && apt-get install -y \
    pkg-config \
    libzmq3-dev \
    protobuf-compiler \
    curl \
    unzip \
    && curl -OL https://github.com/protocolbuffers/protobuf/releases/download/v3.15.6/protoc-3.15.6-linux-x86_64.zip \
    && unzip protoc-3.15.6-linux-x86_64.zip -d /usr/local \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/* /tmp/* /var/tmp/* /protoc-3.15.6-linux-x86_64.zip

COPY ./Cargo.toml ./Cargo.lock ./
RUN mkdir src/ && echo "fn main() {println!(\"if you see this, the build broke\")}" > src/main.rs
RUN cargo build && rm -f target/debug/deps/pouw_engine*

COPY . .
RUN cargo build

FROM debian:buster-slim
WORKDIR /usr/local/bin

RUN apt-get update && apt-get install -y libzmq3-dev \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /pouw-project/target/debug/pouw-engine pouw-engine

ENTRYPOINT ["/usr/local/bin/pouw-engine"]