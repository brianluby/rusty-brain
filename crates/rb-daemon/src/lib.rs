//! `rb_daemon`: single-writer service over `rb_store`.
//!
//! One dedicated OS thread owns the write `SqliteStore` (rusqlite is `!Sync`,
//! so the write connection never crosses threads); a bounded pool of read
//! stores serves concurrent reads via `spawn_blocking`; a Unix-domain-socket
//! listener frames `rb_proto` requests to a per-connection `MemoryEngine`.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod change;
mod error_map;
mod http;
mod jobs;
mod server;
mod shared_embedder;
mod store_handle;

pub use change::{ChangeKind, MemoryChanged};
pub use jobs::{
    run_once, ConsolidationConfig, ImportanceConfig, JobKind, JobSummary, JobsConfig,
    LinkDecayConfig,
};
// Path defaults live in rb-config (the single source of truth shared with the
// CLI and hooks); re-exported here for existing consumers of the daemon API.
pub use rb_config::{default_db_path, default_socket_path};
// FusionMode re-exported so `serve` can fill `DaemonConfig::fusion_mode`
// without a direct rb-engine dependency (W2.2).
pub use http::HttpListenerConfig;
pub use rb_engine::{FusionMode, EMBEDDING_INPUT_VERSION};
pub use server::{Daemon, DaemonConfig, EnrichEndpoint};
pub use shared_embedder::SharedEmbedder;

/// Offline maintenance uses the same database-inode exclusion as serving.
pub fn recover_snapshot(
    path: &std::path::Path,
    snapshot: &rb_store::RecoverySnapshot,
    ns: &rb_types::Namespace,
    dry_run: bool,
) -> rb_types::Result<(usize, usize)> {
    use std::os::unix::fs::DirBuilderExt;
    let io = |e: std::io::Error| rb_types::Error::from_io(&e);
    let exists = path.try_exists().map_err(io)?;
    for suffix in ["", "-wal", "-shm"] {
        let mut sibling = path.as_os_str().to_owned();
        sibling.push(suffix);
        match std::fs::symlink_metadata(sibling) {
            Ok(md) if md.is_file() && exists => {}
            Ok(_) => {
                return Err(rb_types::Error::InvalidArgument(
                    "unsafe recovery target or orphan sidecar".into(),
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(e)),
        }
    }
    if dry_run {
        return snapshot.install(path, ns, true);
    }
    if let Some(parent) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(io)?;
    }
    let _guard = server::DatabaseGuard::acquire(path)?;
    snapshot.install(path, ns, false)
}
pub use store_handle::{
    accept_model_change, dropped_broadcast_count, ReadPoolMetrics, StoreHandle, WriterQueueMetrics,
};
