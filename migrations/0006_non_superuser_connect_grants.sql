DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'memtrace_service') THEN
    EXECUTE format('GRANT CONNECT ON DATABASE %I TO memtrace_service', current_database());
  END IF;
END
$$;
