CREATE INDEX IF NOT EXISTS idx_embeddings_item_lookup
  ON public.embeddings_mp_default (space_id, model_profile_id, source_item_kind, source_item_id)
  WHERE source_item_id IS NOT NULL;
