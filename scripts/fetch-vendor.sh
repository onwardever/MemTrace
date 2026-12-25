#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VENDOR="$ROOT/deploy/docker/vendor"
mkdir -p "$VENDOR"

PGVECTOR_VERSION="${PGVECTOR_VERSION:-1.0.0}"
PG_TEXTSEARCH_VERSION="${PG_TEXTSEARCH_VERSION:-1.7.0}"

PGVECTOR_SHA256="4c51677b5620bce4544f06b34e354805ce05662be58927ae6119ce54c4d15952"
PG_TEXTSEARCH_SHA256="bf29d2ae14c0ae44f06ecac0bec03c707fda4e601cde2e295d3426d0ceee7afb"

verify_sha() {
  local dest="$1" expected="$2"
  (cd "$(dirname "$dest")" && printf '%s  %s\n' "$expected" "$(basename "$dest")" | sha256sum -c - >/dev/null 2>&1)
}

fetch_verified() {
  local url="$1" dest="$2" expected="$3"
  if [[ -f "$dest" ]] && verify_sha "$dest" "$expected"; then
    echo "verified cached: $dest"
    return 0
  fi
  echo "downloading $url"
  curl -fsSL --retry 5 --retry-delay 2 --max-time 180 -o "$dest.tmp" "$url"
  mv "$dest.tmp" "$dest"
  verify_sha "$dest" "$expected"
}

fetch_verified \
  "https://codeload.github.com/pgvector/pgvector/tar.gz/refs/tags/v${PGVECTOR_VERSION}" \
  "$VENDOR/pgvector-${PGVECTOR_VERSION}.tar.gz" \
  "$PGVECTOR_SHA256"

fetch_verified \
  "https://codeload.github.com/timescale/pg_textsearch/tar.gz/refs/tags/v${PG_TEXTSEARCH_VERSION}" \
  "$VENDOR/pg_textsearch-${PG_TEXTSEARCH_VERSION}.tar.gz" \
  "$PG_TEXTSEARCH_SHA256"
