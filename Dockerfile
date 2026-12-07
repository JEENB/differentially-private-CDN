# Build environment matching the paper testbed OS (Ubuntu 22.04, GCC 11.4).
#   docker build -t pcdn-artifact .
#   docker run --rm -it --cap-add NET_ADMIN pcdn-artifact ./artifact.sh test
# --cap-add NET_ADMIN is only needed for the tc/netem delay used by the
# retrieval-latency experiments.
FROM ubuntu:22.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential cmake git curl ca-certificates pkg-config \
        python3 python3-pip iproute2 psmisc procps netcat-openbsd sudo \
    && rm -rf /var/lib/apt/lists/*

# Rust toolchain pinned by rust-toolchain.toml (1.90.0).
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.90.0

WORKDIR /artifact
COPY requirements.txt .
RUN pip3 install --no-cache-dir -r requirements.txt

COPY . .
ENV CMAKE_PREFIX_PATH=/artifact/.local/seal
RUN ./setup.sh

CMD ["./artifact.sh", "help"]
