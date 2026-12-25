#!/usr/bin/env bash
# Reproducible local verification pipeline for MemTrace (Linux container with PG17/PG18 running pg_textsearch preload).
# Usage inside build container with /work checkout and reachable PG hosts:
#   bash scripts/verify-all.sh
set -euo pipefail

export CARGO_HTTP_MULTIPLEXING=${CARGO_HTTP_MULTIPLEXING:-false}
PG17_HOST="${MEMTRACE_TEST_PG17_HOST:-memtrace-pg17}"
PG18_HOST="${MEMTRACE_TEST_PG18_HOST:-memtrace-pg18}"

echo "=== 1. cargo build --release ==="
cargo build --release --workspace

echo "=== 2. cargo clippy --workspace --all-targets -- -D warnings ==="
cargo clippy --workspace --all-targets -- -D warnings

echo "=== 3. cargo test --workspace ==="
# Tests create fresh databases on memtrace-pg17 and memtrace-pg18 (requires extensions images built from source).
export RUST_LOG=${RUST_LOG:-warn}
cargo test --workspace --no-fail-fast -- --test-threads="${TEST_THREADS:-4}"

echo "=== 4. CLI migrate / doctor / keygen smoke ==="
SMOKE_DB="mt_verify_cli_$(date +%s)"
if command -v psql >/dev/null 2>&1; then
  psql "postgres://postgres:postgres@${PG17_HOST}:5432/postgres" -c "CREATE DATABASE ${SMOKE_DB}"
elif command -v docker >/dev/null 2>&1; then
  docker exec "${PG17_HOST}" psql -U postgres -d postgres -c "CREATE DATABASE ${SMOKE_DB}"
else
  echo "ERROR: neither psql nor docker is available to create the smoke database; set PATH or run step 4 manually." >&2
  exit 1
fi
export DATABASE_URL="postgres://postgres:postgres@${PG17_HOST}:5432/${SMOKE_DB}"
./target/release/memtrace migrate
./target/release/memtrace doctor
./target/release/memtrace keygen --out-dir /tmp/memtrace-verify-keys

echo "=== 5. Deployment static/syntax validation (requires python3-yaml & docker compose on host) ==="
python3 scripts/validate-deployments.py

echo "ALL LOCAL VERIFICATION STEPS PASSED"
