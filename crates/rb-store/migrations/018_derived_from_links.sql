-- The `derived_from` link type and dependency review (openspec
-- `dependency-review`).
--
-- SQLite cannot alter a CHECK constraint, so `memory_links` is rebuilt with
-- the wider `link_type` list. Everything else about the table is unchanged:
-- same columns in the same order (base_strength was added last by 002), same
-- primary key, same target-side index (011). The migration runs in one
-- transaction; the row-count check below aborts it, leaving the old table in
-- place, if the copy lost or gained a row.
--
-- Downgrade note: an older binary rejects a `derived_from` row on read, so a
-- downgrade must first delete those rows.
CREATE TABLE memory_links_rebuilt (
  source_id     TEXT NOT NULL REFERENCES memories(memory_id),
  target_id     TEXT NOT NULL REFERENCES memories(memory_id),
  link_type     TEXT NOT NULL CHECK (link_type IN
                  ('extends','contradicts','implements','references','supersedes',
                   'derived_from')),
  strength      REAL NOT NULL CHECK (strength BETWEEN 0.0 AND 1.0),
  reason        TEXT NOT NULL DEFAULT '',
  created_at    INTEGER NOT NULL,
  base_strength REAL NOT NULL DEFAULT 1.0
                  CHECK (base_strength BETWEEN 0.0 AND 1.0),
  PRIMARY KEY (source_id, target_id, link_type)
);

INSERT INTO memory_links_rebuilt
  (source_id, target_id, link_type, strength, reason, created_at, base_strength)
SELECT source_id, target_id, link_type, strength, reason, created_at, base_strength
FROM memory_links;

-- Row-count check: inserting 0 violates the CHECK and fails the migration.
CREATE TABLE _links_rebuild_check (same_count INTEGER NOT NULL CHECK (same_count = 1));
INSERT INTO _links_rebuild_check
SELECT (SELECT COUNT(*) FROM memory_links) = (SELECT COUNT(*) FROM memory_links_rebuilt);
DROP TABLE _links_rebuild_check;

DROP TABLE memory_links;
ALTER TABLE memory_links_rebuilt RENAME TO memory_links;
CREATE INDEX idx_memory_links_target_type
  ON memory_links(target_id, link_type);

-- Dependency review compares events with the point a dependent was last
-- reviewed. Timestamps are whole seconds, too coarse to order a review and
-- an event that follow each other closely, so the review records the oplog
-- sequence number it was written at. NULL means never reviewed (every row
-- that predates this migration; snoozes never set it).
ALTER TABLE review_state ADD COLUMN reviewed_seq INTEGER;

-- Dependency review and the `--since` probes look up oplog rows by memory.
CREATE INDEX idx_oplog_memory_seq ON memory_oplog(memory_id, seq);
