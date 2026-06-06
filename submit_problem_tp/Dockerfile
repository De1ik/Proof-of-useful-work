FROM ubuntu:bionic as builder

RUN apt-get update && apt-get install -y \
    curl \
    gcc \
    libssl-dev \
    libzmq3-dev \
    pkg-config \
    unzip

RUN curl -OLsS https://github.com/google/protobuf/releases/download/v3.5.1/protoc-3.5.1-linux-x86_64.zip \
 && unzip protoc-3.5.1-linux-x86_64.zip -d /usr/local \
 && rm protoc-3.5.1-linux-x86_64.zip

RUN curl https://sh.rustup.rs -sSf | sh -s -- -y
ENV PATH="/root/.cargo/bin:${PATH}"

COPY . .

RUN cargo build \
 && mv ./target/debug/submit_problem_tp /usr/local/bin/submit_problem_tp \
 && mv ./target/debug/submit_problem_client /usr/local/bin/submit_problem_client

FROM ubuntu:bionic

RUN apt-get update && apt-get install -y libssl1.1 libzmq5 && rm -rf /var/lib/apt/lists/*

COPY --from=builder /usr/local/bin/submit_problem_tp /usr/local/bin/submit_problem_tp
COPY --from=builder /usr/local/bin/submit_problem_client /usr/local/bin/submit_problem_client

ENTRYPOINT ["submit_problem_tp"]