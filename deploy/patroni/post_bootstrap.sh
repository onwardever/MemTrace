#!/usr/bin/env bash
# Runs once on the bootstrap primary after Patroni initdb completes.
# Uses the local unix socket (/tmp) which matches `local all all trust` in pg_hba
# during bootstrap (superuser password over TCP is not relied upon at this stage).
set -euo pipefail

PSQL_BASE=(psql -h /tmp -p 5432 -U postgres -v ON_ERROR_STOP=1)

"${PSQL_BASE[@]}" --dbname=postgres -c "CREATE DATABASE memtrace"

"${PSQL_BASE[@]}" --dbname=memtrace <<'SQL'
CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public;
CREATE EXTENSION IF NOT EXISTS pgcrypto WITH SCHEMA public;
CREATE EXTENSION IF NOT EXISTS btree_gist WITH SCHEMA public;
CREATE EXTENSION IF NOT EXISTS pg_textsearch;
DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='memtrace_app') THEN
    CREATE ROLE memtrace_app NOLOGIN NOBYPASSRLS;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='memtrace_migrator') THEN
    CREATE ROLE memtrace_migrator NOLOGIN BYPASSRLS;
  END IF;
END
$$;
SQL
