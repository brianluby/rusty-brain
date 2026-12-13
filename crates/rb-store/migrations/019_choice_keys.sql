ALTER TABLE memories ADD COLUMN choice_key TEXT;

-- Historical holders keep their key without reserving it.
CREATE UNIQUE INDEX idx_mem_active_choice_key ON memories(namespace, choice_key)
  WHERE choice_key IS NOT NULL AND archived_at IS NULL AND superseded_by IS NULL;
