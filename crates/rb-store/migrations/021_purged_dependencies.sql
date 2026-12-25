-- Only the dependent survives. Its namespace and review watermark govern visibility.
CREATE TABLE purged_dependencies (
    dependent_id TEXT NOT NULL REFERENCES memories(memory_id) ON DELETE CASCADE,
    source_id TEXT NOT NULL,
    purge_seq INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (dependent_id, source_id)
);
