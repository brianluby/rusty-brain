-- A reason is not an origin. Historical rows and portable imports are
-- protected; only the linker and trusted snapshot recovery carry this bit.
ALTER TABLE memory_links ADD COLUMN is_similarity_hint INTEGER NOT NULL DEFAULT 0
  CHECK (is_similarity_hint = 0 OR
         (is_similarity_hint = 1 AND link_type = 'references' AND reason = 'similar'));

-- An archived predecessor protects the live tip too.
CREATE INDEX idx_memories_superseded_by ON memories(superseded_by)
  WHERE superseded_by IS NOT NULL;
