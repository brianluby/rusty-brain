-- Content-hashed file anchors and their observations (openspec `anchor-drift`).
--
-- `file_hash` is the SHA-256 of the anchored file's bytes at capture time and
-- `range_hash` the SHA-256 of the anchored line range's text. Both are
-- computed by the capturing client; the daemon never reads project files.
-- NULL means an unhashed anchor, which is every anchor that existed before
-- this migration and any anchor whose file could not be hashed.
ALTER TABLE memory_anchors ADD COLUMN file_hash TEXT
  CHECK (file_hash IS NULL OR length(file_hash) = 64);
ALTER TABLE memory_anchors ADD COLUMN range_hash TEXT
  CHECK (range_hash IS NULL OR length(range_hash) = 64);

-- The latest observation per hashed anchor: what a verifying client found in
-- the working tree, and the repository state it was looking at. Recall trusts
-- an observation for staleness only when `head_commit` and `worktree_clean`
-- match the current state; the review queue uses it regardless.
-- `namespace` and `memory_id` mirror the anchor row (denormalized like
-- memory_anchors.namespace) so the per-namespace and per-memory lookups need
-- no join. Any path that re-keys a memory's namespace re-keys these rows in
-- the same transaction, and a hard purge deletes them with the anchor.
CREATE TABLE anchor_observations (
  anchor_id          INTEGER PRIMARY KEY REFERENCES memory_anchors(id),
  namespace          TEXT NOT NULL,
  memory_id          TEXT NOT NULL,
  status             TEXT NOT NULL CHECK (status IN ('unchanged', 'changed', 'missing')),
  current_hash       TEXT CHECK (current_hash IS NULL OR length(current_hash) = 64),
  current_range_hash TEXT CHECK (current_range_hash IS NULL OR length(current_range_hash) = 64),
  head_commit        TEXT,     -- HEAD at verification time; NULL when unresolved
  worktree_clean     INTEGER NOT NULL CHECK (worktree_clean IN (0, 1)),
  observed_at        INTEGER NOT NULL,  -- unix seconds
  CHECK ((status = 'missing') = (current_hash IS NULL))
);

-- Review-queue scan: drifted anchors per namespace.
CREATE INDEX idx_anchor_observations_ns ON anchor_observations(namespace, status);
CREATE INDEX idx_anchor_observations_memory ON anchor_observations(memory_id);
-- The verification pass lists a namespace's hashed anchors.
CREATE INDEX idx_memory_anchors_hashed ON memory_anchors(namespace)
  WHERE file_hash IS NOT NULL;
