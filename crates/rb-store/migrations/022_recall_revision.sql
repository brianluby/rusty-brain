-- Ranked reads use a database-wide equality token, not a replay cursor.
-- Saturate at i64::MAX (unavailable); never wrap or reseed damaged state.
CREATE TABLE recall_revision (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL CHECK (typeof(revision) = 'integer' AND revision >= 0)
);
INSERT INTO recall_revision VALUES (1, 0);

-- Assignment matters even for identical vector stamps. Exclude only access
-- accounting; update the list when adding persisted memory fields.
CREATE TRIGGER recall_memories_insert AFTER INSERT ON memories
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memories_update AFTER UPDATE OF
    memory_id, namespace, created_at, updated_at, content, summary, keywords, tags,
    context, memory_type, importance, confidence, related_files, archived_at,
    superseded_by, embedding_model, embedding_input_version, origin_user,
    origin_host, origin_agent, origin_source, session_id, base_importance,
    trust_class, origin_channel, human_curated, legacy_unknown, choice_key
ON memories
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memories_delete AFTER DELETE ON memories
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memory_links_insert AFTER INSERT ON memory_links
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memory_links_update AFTER UPDATE ON memory_links
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memory_links_delete AFTER DELETE ON memory_links
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memory_anchors_insert AFTER INSERT ON memory_anchors
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memory_anchors_update AFTER UPDATE ON memory_anchors
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memory_anchors_delete AFTER DELETE ON memory_anchors
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_anchor_observations_insert AFTER INSERT ON anchor_observations
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_anchor_observations_update AFTER UPDATE ON anchor_observations
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_anchor_observations_delete AFTER DELETE ON anchor_observations
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_review_state_insert AFTER INSERT ON review_state
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_review_state_update AFTER UPDATE ON review_state
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_review_state_delete AFTER DELETE ON review_state
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memory_oplog_insert AFTER INSERT ON memory_oplog
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memory_oplog_update AFTER UPDATE ON memory_oplog
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_memory_oplog_delete AFTER DELETE ON memory_oplog
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_purged_dependencies_insert AFTER INSERT ON purged_dependencies
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_purged_dependencies_update AFTER UPDATE ON purged_dependencies
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;

CREATE TRIGGER recall_purged_dependencies_delete AFTER DELETE ON purged_dependencies
BEGIN
    UPDATE recall_revision SET revision = revision + 1
      WHERE typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775806;
END;
