ARG NODE_BASE=public.ecr.aws/docker/library/node:24-alpine
ARG RUST_BASE=public.ecr.aws/docker/library/rust:1-slim-bookworm
ARG RUNTIME_BASE=public.ecr.aws/docker/library/debian:bookworm-slim

FROM ${NODE_BASE} AS ui-builder
ENV npm_config_audit=false
ENV npm_config_fund=false
WORKDIR /ui
COPY web/console/package.json web/console/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --no-audit --no-fund
COPY web/console ./
RUN npm run build

FROM ${RUST_BASE} AS builder
ENV DEBIAN_FRONTEND=noninteractive
ENV CARGO_HTTP_MULTIPLEXING=false
ARG CARGO_BUILD_JOBS=4
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
# Optional sparse index URL mirror for regions with slow direct crates.io access (empty = official crates.io).
ARG RUST_CRATES_SPARSE_MIRROR=""
# Optional Debian mirror root URL (containing /debian and /debian-security); empty keeps image defaults.
ARG DEBIAN_MIRROR=""

RUN set -eux; \
    printf 'Acquire::Retries=4;\nAcquire::http::Timeout=15;\nAcquire::https::Timeout=15;\n' > /etc/apt/apt.conf.d/99memtrace-build; \
    CODENAME="$(. /etc/os-release && echo "${VERSION_CODENAME}")"; \
    if [ -n "${DEBIAN_MIRROR}" ]; then \
      DEB_HOSTPART="${DEBIAN_MIRROR#*://}"; DEB_BASE="http://${DEB_HOSTPART%/}"; \
      echo "deb ${DEB_BASE}/debian ${CODENAME} main" > /etc/apt/sources.list; \
      echo "deb ${DEB_BASE}/debian-security ${CODENAME}-security main" >> /etc/apt/sources.list; \
      echo "deb ${DEB_BASE}/debian ${CODENAME}-updates main" >> /etc/apt/sources.list; \
      rm -f /etc/apt/sources.list.d/debian.sources; \
    fi; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
      build-essential pkg-config ca-certificates curl git perl python3 zlib1g-dev; \
    rm -rf /var/lib/apt/lists/*
WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY migrations ./migrations
COPY spec ./spec
COPY --from=ui-builder /ui/dist ./web/console/dist

RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/build/target,sharing=locked \
    set -eux; \
    if [ -n "${RUST_CRATES_SPARSE_MIRROR}" ]; then \
      mkdir -p /usr/local/cargo; \
      printf '[source.crates-io]\nreplace-with = "memtrace-mirror"\n[source.memtrace-mirror]\nregistry = "sparse+%s"\n' "${RUST_CRATES_SPARSE_MIRROR}" > /usr/local/cargo/config.toml; \
    fi; \
    cargo build --release --locked -p memtrace-server --bin memtrace; \
    cp /build/target/release/memtrace /usr/local/bin/memtrace

FROM ${RUNTIME_BASE}
ENV DEBIAN_FRONTEND=noninteractive
ARG DEBIAN_MIRROR=""
RUN set -eux; \
    printf 'Acquire::Retries=4;\nAcquire::http::Timeout=15;\nAcquire::https::Timeout=15;\n' > /etc/apt/apt.conf.d/99memtrace-build; \
    CODENAME="$(. /etc/os-release && echo "${VERSION_CODENAME}")"; \
    if [ -n "${DEBIAN_MIRROR}" ]; then \
      DEB_HOSTPART="${DEBIAN_MIRROR#*://}"; DEB_BASE="http://${DEB_HOSTPART%/}"; \
      echo "deb ${DEB_BASE}/debian ${CODENAME} main" > /etc/apt/sources.list; \
      echo "deb ${DEB_BASE}/debian-security ${CODENAME}-security main" >> /etc/apt/sources.list; \
      echo "deb ${DEB_BASE}/debian ${CODENAME}-updates main" >> /etc/apt/sources.list; \
      rm -f /etc/apt/sources.list.d/debian.sources; \
    fi; \
    apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates curl libgcc-s1; \
    rm -rf /var/lib/apt/lists/*; \
    groupadd --system --gid 10001 memtrace; \
    useradd --system --uid 10001 --gid memtrace --home-dir /var/lib/memtrace --create-home --shell /usr/sbin/nologin memtrace

COPY --from=builder /usr/local/bin/memtrace /usr/local/bin/memtrace

RUN mkdir -p /var/lib/memtrace/data /etc/memtrace && chown -R memtrace:memtrace /var/lib/memtrace

USER 10001:10001
WORKDIR /var/lib/memtrace
ENV MEMTRACE_LISTEN=0.0.0.0:8765 \
    MEMTRACE_PUBLIC_BASE_URL=http://localhost:8765 \
    MEMTRACE_DATA_DIR=/var/lib/memtrace/data
EXPOSE 8765
VOLUME ["/var/lib/memtrace/data"]

HEALTHCHECK --interval=15s --timeout=3s --start-period=20s --retries=5 \
  CMD curl -fsS http://127.0.0.1:8765/healthz || exit 1

ENTRYPOINT ["/usr/local/bin/memtrace"]
CMD ["serve"]
