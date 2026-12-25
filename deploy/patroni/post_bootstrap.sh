#!/usr/bin/env bash
# Runs once as superuser on the bootstrap primary after initdb completes.
set -euo pipefail
psql -v ON_ERROR_STOP=1 --dbname="${2:-postgres}" <<'SQL'
CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public;
CREATE EXTENSION IF NOT EXISTS pgcrypto WITH SCHEMA public;
CREATE EXTENSION IF NOT EXISTS btree_gist WITH SCHEMA public;
CREATE EXTENSION IF NOT EXISTS pg_textsearch;
DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='memtrace_app') THEN
    CREATE ROLE memtrace_app NOLOGIN NOBYPASSRLS;
  END IF;
END
$$;
SQL
