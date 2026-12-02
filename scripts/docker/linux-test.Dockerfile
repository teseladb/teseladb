# The image scripts/test-linux.sh builds and runs the tests of the Linux-only crates in: the
# pinned Rust toolchain over Ubuntu 24.04, with glibc, the libraries the engine links by name
# (gnutls, c-ares, lz4, hwloc and liburing) and what its battery runs besides: python3 with
# yaml for the two programs a Python driver starts, and openssl for the certificates of the TLS
# tests. The toolchain comes from the official image of its version, with the two components
# rust-toolchain.toml asks for, so that cargo fetches nothing when it runs. sccache, pinned by version
# and checksum, compiles every crate through the cache the scripts keep on the Linux volume, so a crate
# one worktree built comes from the cache in another (owner, 02-12-2026: every build goes through sccache).
ARG RUST_IMAGE=rust:1.98.0-bookworm

FROM ${RUST_IMAGE} AS rust
RUN rustup component add rustfmt clippy
ARG SCCACHE_VERSION=0.20.1
RUN arch=$(uname -m) \
    && case "$arch" in \
        aarch64) sum=505324daad5fcbb1a3cab5d57d26ef42baf4d10b236df7de93a008196f1f2230 ;; \
        x86_64) sum=c9f6c5a3ae84d9da0956b28c357a365827bda33f3383647fc0b67484c74a5ea9 ;; \
        *) echo "no sccache for $arch" >&2; exit 1 ;; \
    esac \
    && name=sccache-v$SCCACHE_VERSION-$arch-unknown-linux-musl \
    && curl -fsSLo /tmp/sccache.tar.gz https://github.com/mozilla/sccache/releases/download/v$SCCACHE_VERSION/$name.tar.gz \
    && echo "$sum  /tmp/sccache.tar.gz" | sha256sum -c - \
    && tar -xzf /tmp/sccache.tar.gz -C /tmp \
    && install -m 0755 /tmp/$name/sccache /usr/local/cargo/bin/sccache \
    && rm -rf /tmp/sccache.tar.gz /tmp/$name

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
RUN rustc --version && cargo --version && sccache --version
