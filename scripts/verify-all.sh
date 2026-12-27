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


echo "=== 3b. Personal standalone workspace clippy & tests (isolated from sqlx libsqlite3-sys links) ==="
if [ -f crates/memtrace-personal/Cargo.toml ]; then
  cargo clippy --manifest-path crates/memtrace-personal/Cargo.toml --all-targets --locked -- -D warnings
  cargo test --manifest-path crates/memtrace-personal/Cargo.toml --locked --no-fail-fast -- --test-threads="${TEST_THREADS:-4}"
fi

echo "=== 4. CLI migrate (auto-create DB) / doctor / keygen smoke ==="
SMOKE_DB="mt_verify_cli_$(date +%s)_$RANDOM"
export DATABASE_URL="postgres://postgres:postgres@${PG17_HOST}:5432/${SMOKE_DB}"
./target/release/memtrace migrate
./target/release/memtrace doctor
rm -rf "/tmp/memtrace-verify-keys-${SMOKE_DB}"
./target/release/memtrace keygen --out-dir "/tmp/memtrace-verify-keys-${SMOKE_DB}"

if [ "${SKIP_DEPLOY_VALIDATE:-0}" = "1" ]; then
  echo "=== 5. Deployment static/syntax validation SKIPPED (SKIP_DEPLOY_VALIDATE=1) ==="
else
  echo "=== 5. Deployment static/syntax validation (requires python3-yaml & docker compose on host) ==="
  python3 scripts/validate-deployments.py
fi

echo "ALL LOCAL VERIFICATION STEPS PASSED"
