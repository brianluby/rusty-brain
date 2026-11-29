-- Request-id ledger for idempotent remembers (openspec `idempotent-writes`).
-- One row per (namespace, request id), written in the same transaction as the
-- memory it produced. `args_digest` is the SHA-256 of the canonical
-- caller-supplied arguments: a repeat with the same digest replays the first
-- result, a repeat with a different digest is rejected. The row deliberately
-- has no foreign key to `memories`: a replay still names the original id
-- after that memory is archived or purged, and pruning a row never touches
-- the memory.
CREATE TABLE remember_requests (
  namespace   TEXT NOT NULL,
  request_id  TEXT NOT NULL CHECK (length(request_id) BETWEEN 1 AND 64),
  memory_id   TEXT NOT NULL,
  args_digest TEXT NOT NULL CHECK (length(args_digest) = 64),
  created_at  INTEGER NOT NULL,  -- unix seconds of the first use
  PRIMARY KEY (namespace, request_id)
) WITHOUT ROWID;

-- The retention prune scans by age.
CREATE INDEX idx_remember_requests_created ON remember_requests(created_at);
