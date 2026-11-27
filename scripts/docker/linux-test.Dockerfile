# The image scripts/test-linux.sh builds and runs the tests of the Linux-only crates in: the
# pinned Rust toolchain over Ubuntu 24.04, with glibc, the libraries the engine links by name
# (gnutls, c-ares, lz4, hwloc and liburing) and what its battery runs besides: python3 with
# yaml for the two programs a Python driver starts, and openssl for the certificates of the TLS
# tests. The toolchain comes from the official image of its version, with the two components
# rust-toolchain.toml asks for, so that cargo fetches nothing when it runs.
ARG RUST_IMAGE=rust:1.98.0-bookworm

FROM ${RUST_IMAGE} AS rust
RUN rustup component add rustfmt clippy

FROM ubuntu:24.04
ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH \
    CARGO_NET_OFFLINE=true
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates gcc g++ libc6-dev make \
        pkg-config libgnutls28-dev libc-ares-dev liblz4-dev libhwloc-dev liburing-dev \
        python3 python3-yaml openssl iproute2 ethtool procps util-linux \
    && rm -rf /var/lib/apt/lists/*
COPY --from=rust /usr/local/rustup /usr/local/rustup
COPY --from=rust /usr/local/cargo /usr/local/cargo
RUN rustc --version && cargo --version
