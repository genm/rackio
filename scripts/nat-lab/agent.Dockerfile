# syntax=docker/dockerfile:1.29
#
# Build `rackio-agent` for linux/arm64 from this repository's source. Cargo
# resolves the whole workspace even though the lab only builds the headless
# agent, so the pinned desktop dependency backport must also be present.

FROM rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS builder

WORKDIR /src
ENV CARGO_TERM_COLOR=never CARGO_INCREMENTAL=0

# Dependency layer. Only manifests, the lock file and the protobuf inputs are
# copied, with stub crate roots standing in for the real sources, so editing
# agent code does not recompile iroh, rusqlite, tokio and the rest of the graph.
# `rackio-desktop` is a workspace member and must exist for resolution, but it
# is never built here: the lab needs the headless daemon, not Tauri or GTK.
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY vendor/glib-0.18.5 vendor/glib-0.18.5
COPY crates/rackio-core/Cargo.toml crates/rackio-core/Cargo.toml
COPY crates/rackio-protocol/Cargo.toml crates/rackio-protocol/Cargo.toml
COPY crates/rackio-protocol/build.rs crates/rackio-protocol/build.rs
COPY crates/rackio-iroh/Cargo.toml crates/rackio-iroh/Cargo.toml
COPY crates/rackio-windows-ipc/Cargo.toml crates/rackio-windows-ipc/Cargo.toml
COPY apps/agent/Cargo.toml apps/agent/Cargo.toml
COPY apps/desktop/src-tauri/Cargo.toml apps/desktop/src-tauri/Cargo.toml
COPY proto proto
RUN set -eu; \
    for crate in crates/rackio-core crates/rackio-protocol crates/rackio-iroh \
                 crates/rackio-windows-ipc apps/desktop/src-tauri; do \
      mkdir -p "$crate/src"; \
      : >"$crate/src/lib.rs"; \
    done; \
    mkdir -p apps/agent/src apps/desktop/src-tauri/src; \
    echo 'fn main() {}' >apps/agent/src/main.rs; \
    echo 'fn main() {}' >apps/desktop/src-tauri/src/main.rs
RUN cargo build --locked -p rackio-agent

# Real sources. `touch` defeats cargo's mtime fingerprint so the workspace
# crates rebuild while the third-party graph above stays cached.
COPY crates crates
COPY apps/agent apps/agent
RUN find crates apps/agent -name '*.rs' -exec touch {} + \
    && cargo build --locked -p rackio-agent \
    && install -m 0755 target/debug/rackio /usr/local/bin/rackio

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c

# iproute2 points the LAN machines at their NAT router, tcpdump captures the
# evidence, iputils-ping measures link loss and procps stops the daemon by name.
# curl is lab tooling, never used by the product: `direct_only_isolation` proves
# from the machine itself that the off-path HTTP server it did not contact was
# in fact reachable. The DNS half of that probe needs no package — glibc's
# `getent hosts` queries the configured resolver.
RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        curl iproute2 iputils-ping procps tcpdump \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /usr/local/bin/rackio /usr/local/bin/rackio
COPY scripts/nat-lab/container/agent-entrypoint.sh /usr/local/bin/agent-entrypoint.sh

ENV RACKIO_CONFIG_DIR=/var/lib/rackio/config \
    RACKIO_DATA_DIR=/var/lib/rackio/data \
    RACKIO_STATE_DIR=/var/lib/rackio/state \
    RACKIO_LOG_DIR=/var/lib/rackio/log \
    RACKIO_SOCKET=/var/lib/rackio/state/agent.sock

ENTRYPOINT ["/usr/local/bin/agent-entrypoint.sh"]
