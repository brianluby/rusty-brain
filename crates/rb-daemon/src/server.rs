//! Unix-domain-socket server for the daemon.

use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use rb_embed::EmbeddingProvider;
use rb_engine::{Enricher, MemoryEngine, RememberInput};
use rb_enrich::OpenAiCompatEnricher;
use rb_proto::{
    bounded_framed, read_frame, write_frame, Handshake, HandshakeAck, RecallChannelTotals, Request,
    Response, CAP_HUMAN_CURATION, CONTRACT_VERSION,
};
use rb_types::{Error, Result};
use std::sync::Arc;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use tracing::{info, warn};

use crate::error_map::error_to_response;
use crate::jobs::{self, JobsConfig};
use crate::{SharedEmbedder, StoreHandle};

/// Maximum number of results returned per Recall or List request.
const MAX_LIMIT: usize = 1000;
/// Most hashed anchors per page, before applying the wire byte limit.
const MAX_HASHED_ANCHORS: usize = 5000;
/// Maximum graph traversal depth per Graph request.
const MAX_DEPTH: u8 = 8;
/// Default re-embed batch size when a `Reembed` request omits a limit. Bounded
/// so one pass converges a slice of the corpus; skipped rows stay pending.
const REEMBED_DEFAULT_LIMIT: usize = 1000;
/// Hard cap on a single re-embed pass to bound writer-thread work per request.
const REEMBED_MAX_LIMIT: usize = 10_000;
/// Default window for the stats aggregate when a `Stats` request omits one.
const STATS_DEFAULT_WINDOW_DAYS: u32 = 30;
/// Hard cap on the stats window so a client cannot force an unbounded scan.
const STATS_MAX_WINDOW_DAYS: u32 = 365;
/// Bound on the top-recalled id list in a stats reply (ids + counts only).
const STATS_TOP_RECALLED_LIMIT: usize = 5;
/// Hard cap on the history chain walk PER DIRECTION (PRD HIST-3: "default
/// unbounded but capped by an internal safety limit" — an absent depth uses
/// this cap, and a client cannot exceed it). Also the cycle-defense backstop
/// alongside the store's visited set.
const HISTORY_MAX_DEPTH: u32 = 100;
/// Hard cap on TOTAL chain members in a history reply. Depth bounds hops, not
/// width: near-dup fan-in can point many predecessors at one id, so one hop
/// could otherwise balloon the response. Overflow is reported via `truncated`.
const HISTORY_CHAIN_LIMIT: usize = 200;
/// Hard cap on the edge list in a history reply, so a heavily linked chain
/// cannot balloon one response (the stats window-clamp convention).
const HISTORY_EDGE_LIMIT: usize = 200;
/// Maximum number of simultaneous client connections.
const MAX_CONNECTIONS: usize = 256;
/// Oplog rows fetched per replay batch on a `subscribe --since` reconnect.
const OPLOG_REPLAY_BATCH: usize = 500;
/// Idle deadline for the initial handshake read (fail fast on stalled connects).
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Default idle deadline between consecutive request frames from an established
/// client; overridable via [`DaemonConfig::request_idle_timeout`] (the serve
/// binary resolves `RUSTY_BRAIN_IDLE_TIMEOUT_SECS` / config-file
/// `idle_timeout_secs` into it) so the idle/reconnect e2e runs in seconds.
const DEFAULT_REQUEST_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Daemon-lifetime per-channel recall hit-contribution counters (W1.0).
///
/// Cheap by construction: four relaxed atomic adds per served recall, no locks,
/// no per-namespace cardinality. Shared across every connection task and
/// snapshotted into `Response::Pong` on the status path (`Ping`). `Relaxed`
/// ordering is sufficient — these are monotone observability counters with no
/// cross-variable invariant.
#[derive(Debug, Default)]
pub struct RecallChannelCounters {
    recalls: std::sync::atomic::AtomicU64,
    fts_hits: std::sync::atomic::AtomicU64,
    vector_hits: std::sync::atomic::AtomicU64,
    graph_hits: std::sync::atomic::AtomicU64,
}

impl RecallChannelCounters {
    /// Fold one served recall's results into the totals.
    fn record(&self, results: &[rb_types::SearchResult]) {
        use std::sync::atomic::Ordering::Relaxed;
        let (mut fts, mut vector, mut graph) = (0u64, 0u64, 0u64);
        for r in results {
            fts += u64::from(r.channels.fts);
            vector += u64::from(r.channels.vector);
            graph += u64::from(r.channels.graph);
        }
        self.recalls.fetch_add(1, Relaxed);
        self.fts_hits.fetch_add(fts, Relaxed);
        self.vector_hits.fetch_add(vector, Relaxed);
        self.graph_hits.fetch_add(graph, Relaxed);
    }

    /// Snapshot the totals for the wire (`Pong.recall_channels`).
    fn snapshot(&self) -> RecallChannelTotals {
        use std::sync::atomic::Ordering::Relaxed;
        RecallChannelTotals {
            recalls: self.recalls.load(Relaxed),
            fts_hits: self.fts_hits.load(Relaxed),
            vector_hits: self.vector_hits.load(Relaxed),
            graph_hits: self.graph_hits.load(Relaxed),
        }
    }
}

/// Static configuration for a daemon instance.
///
/// C1 hermeticity rule: this library NEVER reads env vars or the user config
/// file for its knobs — the serve binary resolves them (CLI flag > env >
/// `~/.config/rusty-brain/config.toml` > default via `rb_config`) and passes
/// the result here, so embedded/test daemons cannot be steered by a
/// developer's real environment or config file.
#[derive(Clone, Debug)]
pub struct DaemonConfig {
    pub socket_path: PathBuf,
    pub db_path: PathBuf,
    pub read_pool_size: usize,
    pub jobs_config: JobsConfig,
    /// Resolved `[retention]` policy from the user config (retention PRD).
    /// `None` = retention unconfigured: the scheduled job never spawns, the
    /// `RunJob(retention)` arm is a zero-work no-op, and the daemon-side
    /// policy is absent for stats. Following the C1 rule the daemon library
    /// never reads the config file itself — the serve binary resolves this.
    pub retention_policy: Option<rb_types::RetentionPolicy>,
    /// Per-connection request idle timeout between request frames; `None`
    /// uses the built-in 60s default.
    pub request_idle_timeout: Option<std::time::Duration>,
    /// Opt-in LLM enrichment endpoint; `None` falls back to heuristic
    /// enrichment. The API key (`RB_ENRICH_API_KEY`) is read from the daemon
    /// process env at bind — secrets are env-only and kept out of this
    /// `Debug`-printable struct.
    pub enrich: Option<EnrichEndpoint>,
    /// Recall fusion strategy (W2.2: `RB_FUSION_MODE` / `search.fusion`).
    /// `FusionMode::Linear` is the default; the default flip to RRF is
    /// deferred to W4.1 eval evidence.
    pub fusion_mode: rb_engine::FusionMode,
    /// Recall ABSTENTION threshold (Vikunja #62): `None` = the calibrated
    /// `rb_search::ABSTAIN_THRESHOLD`; `Some(0.0)` disables the gate.
    pub abstain_threshold: Option<f32>,
    /// Resolved `[write_gate]` policy (Vikunja #69): per-namespace pre-insert
    /// validation enforced in the engine's compose seam. The built-in default
    /// permits today's traffic — the gate is on even without configuration.
    pub write_gate: rb_types::WriteGateConfig,
    /// Opt-in loopback HTTP listener (HTTP PRD HTTP-1/HTTP-2). `None` (the
    /// default posture) means ZERO footprint: no TCP socket is bound and no
    /// listener task is spawned. The bind address is re-validated at
    /// [`Daemon::bind`] — a non-loopback address fails closed even if the
    /// caller skipped config-layer validation. See docs/THREAT_MODEL.md,
    /// "The opt-in HTTP listener".
    pub http: Option<crate::http::HttpListenerConfig>,
}

/// An OpenAI-compatible enrichment endpoint (no credentials here; see
/// [`DaemonConfig::enrich`]).
#[derive(Clone, Debug)]
pub struct EnrichEndpoint {
    pub base_url: String,
    pub model: String,
}

/// A bound, ready-to-run daemon.
pub struct Daemon {
    listener: UnixListener,
    store: StoreHandle,
    embedder: SharedEmbedder,
    enricher: Option<Arc<dyn Enricher>>,
    socket_path: PathBuf,
    pidfile_path: PathBuf,
    bind_guard: BindGuard,
    _database_guard: Arc<DatabaseGuard>,
    jobs_config: JobsConfig,
    retention_policy: Option<rb_types::RetentionPolicy>,
    request_idle_timeout: std::time::Duration,
    fusion_mode: rb_engine::FusionMode,
    write_gate: rb_types::WriteGateConfig,
    abstain_threshold: Option<f32>,
    /// Bound opt-in HTTP listener + its config; `None` when disabled (the
    /// default): nothing is bound and `run` spawns no HTTP task.
    http: Option<(tokio::net::TcpListener, crate::http::HttpListenerConfig)>,
    /// Actual bound HTTP address (resolves port 0), for logs and callers.
    http_addr: Option<std::net::SocketAddr>,
}

impl std::fmt::Debug for Daemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Daemon")
            .field("socket_path", &self.socket_path)
            .field("pidfile_path", &self.pidfile_path)
            .field("enricher_active", &self.enricher.is_some())
            .finish_non_exhaustive()
    }
}

impl Daemon {
    /// Bind the daemon socket and initialize the backing store.
    pub async fn bind(config: DaemonConfig, embedder: SharedEmbedder) -> Result<Self> {
        Self::bind_inner(config, embedder, false).await
    }
    /// Bind after accepting the configured provider's model/dimension pair.
    /// The database admission lock is held across cutover and every store open.
    pub async fn bind_accepting_model_change(
        config: DaemonConfig,
        embedder: SharedEmbedder,
    ) -> Result<Self> {
        Self::bind_inner(config, embedder, true).await
    }
    async fn bind_inner(
        config: DaemonConfig,
        embedder: SharedEmbedder,
        accept_model_change: bool,
    ) -> Result<Self> {
        if let Some(threshold) = config.abstain_threshold {
            rb_config::validate_abstain_threshold(f64::from(threshold))?;
        }
        let dim = embedder.dim();

        // Fail closed on a non-loopback HTTP bind BEFORE any filesystem or
        // socket work: the daemon re-validates the address itself and never
        // trusts the caller's config layer to have done so.
        if let Some(http_config) = config.http.as_ref() {
            crate::http::validate_bind(http_config)?;
        }

        prepare_socket_dir(&config.socket_path)?;
        let pidfile_path = config.socket_path.with_extension("pid");
        let mut bind_guard = BindGuard::acquire(config.socket_path.clone(), pidfile_path.clone())?;

        if let Some(parent) = config.db_path.parent() {
            prepare_db_dir(parent)?;
        }
        let database_guard = Arc::new(DatabaseGuard::acquire(&config.db_path)?);
        if accept_model_change && database_guard.database_existed() {
            let changed = crate::store_handle::accept_model_change_while_admitted(
                &config.db_path,
                dim,
                embedder.model_id(),
            )?;
            if changed {
                info!(
                    model = embedder.model_id(),
                    "accepted embedding model/dimension change; corpus marked for re-embed \
                     (run `rusty-brain reembed` until no rows remain)"
                );
            }
        }
        if config.socket_path.exists() {
            if probe_live(&config.socket_path).await {
                return Err(Error::Io(format!(
                    "another rusty-brain daemon is already listening at {}",
                    config.socket_path.display()
                )));
            }
            fs::remove_file(&config.socket_path).map_err(|e| {
                Error::Io(format!(
                    "remove stale socket {}: {e}",
                    config.socket_path.display()
                ))
            })?;
        }

        let listener = UnixListener::bind(&config.socket_path)
            .map_err(|e| Error::Io(format!("bind {}: {e}", config.socket_path.display())))?;
        fs::set_permissions(&config.socket_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| Error::Io(format!("chmod 0600 {}: {e}", config.socket_path.display())))?;
        bind_guard.mark_socket_bound();

        // Opt-in HTTP listener (HTTP PRD): bound here (fail closed on any
        // bind error, e.g. a taken port), served in `run` beside the UDS
        // accept loop. Disabled means untouched: no socket, no task. Bound
        // BEFORE the store starts so a bind failure never strands the
        // writer thread.
        let (http, http_addr) = match config.http {
            None => (None, None),
            Some(http_config) => {
                let http_listener = crate::http::bind_listener(&http_config).await?;
                let addr = http_listener
                    .local_addr()
                    .map_err(|e| Error::Io(format!("http local_addr: {e}")))?;
                (Some((http_listener, http_config)), Some(addr))
            }
        };

        // Bind the provider's model and dimension into every store open so
        // unaccepted embedding-space changes fail closed instead of mixing.
        let store = StoreHandle::start_with_model_admission(
            config.db_path.clone(),
            dim,
            embedder.model_id().to_string(),
            config.read_pool_size,
            Arc::clone(&database_guard),
        )?;

        // Build the opt-in LLM enricher once (reqwest client is reused across
        // all connections). Activation requires an endpoint in the config
        // (resolved by the serve binary from env > config.toml — C1); the API
        // key alone stays env-only (secret). Falls back to heuristic when no
        // endpoint is configured.
        let enricher: Option<Arc<dyn Enricher>> = match config.enrich.as_ref() {
            None => None,
            Some(endpoint) => match OpenAiCompatEnricher::from_settings(
                Some(endpoint.base_url.as_str()),
                Some(endpoint.model.as_str()),
                std::env::var("RB_ENRICH_API_KEY").ok().as_deref(),
            ) {
                Ok(Some(e)) => {
                    info!("LLM enrichment active");
                    Some(Arc::new(e))
                }
                Ok(None) => None,
                Err(e) => {
                    warn!(error = %e, "failed to build LLM enricher; falling back to heuristic");
                    None
                }
            },
        };

        // Fixed at bind so every connection of this daemon instance agrees.
        let request_idle_timeout = config
            .request_idle_timeout
            .unwrap_or(DEFAULT_REQUEST_IDLE_TIMEOUT);
        info!(socket = %config.socket_path.display(), "daemon bound");
        Ok(Self {
            listener,
            store,
            embedder,
            enricher,
            socket_path: config.socket_path,
            pidfile_path,
            bind_guard,
            _database_guard: database_guard,
            jobs_config: config.jobs_config,
            retention_policy: config.retention_policy,
            request_idle_timeout,
            fusion_mode: config.fusion_mode,
            abstain_threshold: config.abstain_threshold,
            write_gate: config.write_gate,
            http,
            http_addr,
        })
    }

    /// Set the optional recall probe budget before `run` clones the store for connections.
    #[doc(hidden)]
    pub fn set_audit_timeout_for_test(&mut self, timeout: std::time::Duration) {
        self.store.audit_timeout = timeout;
    }

    /// The actual bound address of the opt-in HTTP listener (port 0 resolved),
    /// or `None` when HTTP is disabled — the zero-footprint contract.
    #[must_use]
    pub fn http_addr(&self) -> Option<std::net::SocketAddr> {
        self.http_addr
    }

    /// Return a read-only storage-pressure probe for diagnostics and benchmarks.
    ///
    /// The probe snapshots writer-queue and read-pool counters when invoked.
    /// It contains no writer channel, store connection, or shutdown capability,
    /// so retaining it cannot mutate the store or keep the storage core alive.
    #[doc(hidden)]
    #[must_use]
    pub fn store_metrics_probe(
        &self,
    ) -> Arc<dyn Fn() -> (crate::WriterQueueMetrics, crate::ReadPoolMetrics) + Send + Sync> {
        self.store.metrics_probe()
    }

    /// Run until `shutdown` resolves, then drain connections and clean up.
    pub async fn run(self, shutdown: impl Future<Output = ()>) -> Result<()> {
        let Daemon {
            _database_guard,
            listener,
            store,
            embedder,
            enricher,
            socket_path: _socket_path,
            pidfile_path: _pidfile_path,
            mut bind_guard,
            jobs_config,
            retention_policy,
            request_idle_timeout,
            fusion_mode,
            abstain_threshold,
            write_gate,
            http,
            http_addr: _http_addr,
        } = self;
        tokio::pin!(shutdown);
        // Writer-death signal (W1.6c): resolves only on an ABNORMAL writer
        // exit. Raced in the select! below so a daemon whose writer is gone
        // shuts down instead of zombieing — ponging Ping while every write
        // fails with "writer thread unavailable" (F17).
        let writer_died = store.writer_died();
        tokio::pin!(writer_died);
        let scheduler =
            jobs::scheduler::spawn(store.clone(), jobs_config.clone(), retention_policy.clone());
        let mut conns: JoinSet<()> = JoinSet::new();
        let conn_sem = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        // Daemon-lifetime recall channel counters, shared by every connection
        // (UDS and HTTP alike — one status truth).
        let recall_counters = Arc::new(RecallChannelCounters::default());

        // Opt-in HTTP listener task, beside the UDS accept loop. Zero
        // footprint when disabled: no channel subscriber, no task. Shutdown
        // is signalled through the watch channel below and JOINED before the
        // store shuts down, so the HTTP path is covered by graceful shutdown.
        let (http_shutdown_tx, http_shutdown_rx) = tokio::sync::watch::channel(false);
        let http_task = http.map(|(http_listener, http_config)| {
            let state = Arc::new(crate::http::HttpState {
                store: store.clone(),
                embedder: embedder.clone(),
                enricher: enricher.clone(),
                jobs_config: jobs_config.clone(),
                retention_policy: retention_policy.clone(),
                recall_counters: recall_counters.clone(),
                fusion_mode,
                abstain_threshold,
                write_gate: write_gate.clone(),
            });
            tokio::spawn(crate::http::run(
                http_listener,
                http_config,
                state,
                http_shutdown_rx,
            ))
        });

        loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => {
                    info!("shutdown signal received; stopping accept loop");
                    break;
                }
                () = &mut writer_died => {
                    tracing::error!(
                        "writer thread died; shutting down daemon instead of zombieing"
                    );
                    break;
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _addr)) => {
                            let store = store.clone();
                            let embedder = embedder.clone();
                            let enricher = enricher.clone();
                            let jobs_config = jobs_config.clone();
                            let retention_policy = retention_policy.clone();
                            let recall_counters = recall_counters.clone();
                            // Acquire a connection permit before spawning. If
                            // all permits are taken, drop the newly accepted
                            // stream immediately instead of queueing unbounded
                            // per-connection tasks.
                            let permit = match conn_sem.clone().try_acquire_owned() {
                                Ok(p) => p,
                                Err(_) => {
                                    warn!("connection cap ({MAX_CONNECTIONS}) reached; dropping connection");
                                    drop(stream);
                                    continue;
                                }
                            };
                            let write_gate = write_gate.clone();
                            conns.spawn(async move {
                                let _permit = permit; // released when task completes
                                if let Err(e) = handle_connection(
                                    stream,
                                    store,
                                    embedder,
                                    enricher,
                                    jobs_config,
                                    retention_policy,
                                    request_idle_timeout,
                                    recall_counters,
                                    fusion_mode,
                                    abstain_threshold,
                                    write_gate,
                                )
                                .await
                                {
                                    warn!(error = %e, "connection ended with error");
                                }
                            });
                        }
                        Err(e) => {
                            warn!(error = %e, "accept failed");
                        }
                    }
                }
                Some(_joined) = conns.join_next() => {}
            }
        }

        drop(listener);
        // Stop the HTTP listener FIRST and wait for it to finish: its accept
        // loop drops the TCP socket and aborts its connections, so no HTTP
        // request can race the store shutdown below.
        let _ = http_shutdown_tx.send(true);
        if let Some(task) = http_task {
            if let Err(e) = task.await {
                warn!(error = %e, "http listener task failed during shutdown");
            }
        }
        scheduler.abort();
        conns.shutdown().await;
        store.shutdown().await;

        bind_guard.cleanup();
        info!("daemon shut down cleanly");
        Ok(())
    }
}

/// Create the DB's parent dir private (0700) when the daemon creates it —
/// parity with the socket dir (W0.5). Unlike the socket dir, an EXISTING dir is
/// accepted as-is: the daemon only owns dirs it created itself (the default
/// data dir), while `RUSTY_BRAIN_DB` overrides and tests point into
/// caller-owned dirs we must not chmod or reject. The DB file itself is always
/// tightened to 0600 by rb-store at open, so the file stays private either way.
fn prepare_db_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        // Mirror prepare_socket_dir: a non-directory here would otherwise
        // surface later as an opaque SQLite open failure.
        let metadata = fs::metadata(dir)
            .map_err(|e| Error::Io(format!("stat db dir {}: {e}", dir.display())))?;
        if !metadata.is_dir() {
            return Err(Error::Io(format!(
                "db parent {} is not a directory",
                dir.display()
            )));
        }
        return Ok(());
    }
    // Create private in one step: a concurrent starter must never observe the
    // umask default (0755) between creation and chmod.
    create_private_dir(dir)
        .map_err(|e| Error::Io(format!("create db dir {}: {e}", dir.display())))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| Error::Io(format!("chmod 0700 {}: {e}", dir.display())))
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

fn prepare_socket_dir(socket_path: &Path) -> Result<()> {
    let socket_dir = socket_path
        .parent()
        .ok_or_else(|| Error::Io("socket path has no parent dir".to_string()))?;

    if socket_dir.exists() {
        let metadata = fs::metadata(socket_dir)
            .map_err(|e| Error::Io(format!("stat socket dir {}: {e}", socket_dir.display())))?;
        if !metadata.is_dir() {
            return Err(Error::Io(format!(
                "socket parent {} is not a directory",
                socket_dir.display()
            )));
        }
        let mode = metadata.permissions().mode() & 0o777;
        if mode != 0o700 {
            return Err(Error::Io(format!(
                "socket dir {} must already be private (0700), got {mode:03o}",
                socket_dir.display()
            )));
        }
        return Ok(());
    }

    create_private_dir(socket_dir)
        .map_err(|e| Error::Io(format!("create socket dir {}: {e}", socket_dir.display())))?;
    fs::set_permissions(socket_dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| Error::Io(format!("chmod 0700 {}: {e}", socket_dir.display())))
}

/// Nonblocking database-inode admission lock. Its Arc is retained by daemon and
/// storage workers so cancellation cannot release it before connections close.
pub(crate) struct DatabaseGuard {
    _database_file: File,
    pub(crate) file_identity: (u64, u64),
    pub(crate) canonical_path: Option<PathBuf>,
    _admission_file: File,
    database_existed: bool,
}

impl DatabaseGuard {
    pub(crate) fn acquire(path: &Path) -> Result<Self> {
        Self::acquire_in(path, &database_admission_directory()?)
    }

    pub(crate) fn acquire_in(path: &Path, lock_directory: &Path) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let database_existed = path.exists();
        let database_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .map_err(|e| Error::Io(format!("open database {}: {e}", path.display())))?;
        let database_metadata = database_file
            .metadata()
            .map_err(|e| Error::Io(format!("stat database {}: {e}", path.display())))?;
        let admission_path = database_admission_lock_path(lock_directory, &database_metadata);
        let admission_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&admission_path)
            .map_err(|e| {
                Error::Io(format!(
                    "open database admission sidecar {}: {e}",
                    admission_path.display()
                ))
            })?;
        let admission_metadata = admission_file.metadata().map_err(|e| {
            Error::Io(format!(
                "stat admission sidecar {}: {e}",
                admission_path.display()
            ))
        })?;
        let admission_mode = admission_metadata.permissions().mode() & 0o777;
        if !admission_metadata.is_file()
            || admission_metadata.uid() != process_euid()
            || admission_mode & 0o600 != 0o600
        {
            return Err(Error::Io(format!(
                "database admission sidecar {} is not a private owner-owned file",
                admission_path.display()
            )));
        }
        if admission_mode & 0o077 != 0 {
            admission_file
                .set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|e| {
                    Error::Io(format!(
                        "chmod 0600 admission sidecar {}: {e}",
                        admission_path.display()
                    ))
                })?;
        }
        lock_database_sidecar(&admission_file, path)?;
        database_file
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| Error::Io(format!("chmod 0600 {}: {e}", path.display())))?;
        Ok(Self {
            _database_file: database_file,
            file_identity: (database_metadata.dev(), database_metadata.ino()),
            canonical_path: path.canonicalize().ok(),
            _admission_file: admission_file,
            database_existed,
        })
    }

    pub(crate) fn database_existed(&self) -> bool {
        self.database_existed
    }
}

/// Use the OS account's persistent home, never HOME/XDG/socket paths or a
/// temporary directory whose cleanup could unlink a still-locked sidecar.
fn database_admission_directory() -> Result<PathBuf> {
    let directory =
        account_home_directory().and_then(|home| prepare_database_admission_directory(&home));
    directory.map_err(|e| {
        Error::Io(format!(
            "{e}; restore a persistent, writable home for the effective OS user; \
             HOME/XDG overrides cannot relocate database admission, and admission \
             files must not be removed while any daemon is running"
        ))
    })
}

#[allow(unsafe_code)]
fn account_home_directory() -> Result<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let mut buffer = vec![0u8; 1024];
    loop {
        let mut account = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut found = std::ptr::null_mut();
        // SAFETY: getpwuid_r initializes account and found, borrowing the
        // writable buffer only for this call; returned strings live in buffer.
        let rc = unsafe {
            libc::getpwuid_r(
                process_euid(),
                account.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut found,
            )
        };
        if rc == libc::ERANGE {
            let size = buffer
                .len()
                .checked_mul(2)
                .ok_or_else(|| Error::Io("OS account record is too large".to_string()))?;
            buffer.resize(size, 0);
            continue;
        }
        if rc != 0 {
            return Err(Error::Io(format!(
                "resolve effective OS user's home: {}",
                std::io::Error::from_raw_os_error(rc)
            )));
        }
        if found.is_null() {
            return Err(Error::Io(
                "effective OS user has no account record".to_string(),
            ));
        }
        // SAFETY: a successful getpwuid_r with nonnull found initialized account.
        let account = unsafe { account.assume_init() };
        if account.pw_dir.is_null() {
            return Err(Error::Io(
                "effective OS user has no home directory".to_string(),
            ));
        }
        // SAFETY: pw_dir is a NUL-terminated string owned by the live buffer.
        let home = unsafe { CStr::from_ptr(account.pw_dir) };
        return Ok(PathBuf::from(OsStr::from_bytes(home.to_bytes())));
    }
}

fn prepare_database_admission_directory(home: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    if !home.is_absolute() {
        return Err(Error::Io(
            "OS account home must be an absolute path".to_string(),
        ));
    }
    let home = fs::canonicalize(home)
        .map_err(|e| Error::Io(format!("resolve OS account home {}: {e}", home.display())))?;
    let home_metadata = fs::metadata(&home)
        .map_err(|e| Error::Io(format!("stat OS account home {}: {e}", home.display())))?;
    if !home_metadata.is_dir()
        || home_metadata.uid() != process_euid()
        || home_metadata.permissions().mode() & 0o022 != 0
    {
        return Err(Error::Io(format!(
            "OS account home {} must be owner-owned and not writable by other users",
            home.display()
        )));
    }

    let directory = home.join(".rusty-brain-db-admission");
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(&directory) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(Error::Io(format!(
                "create private database admission directory {}: {e}",
                directory.display()
            )))
        }
    }
    let metadata = fs::symlink_metadata(&directory).map_err(|e| {
        Error::Io(format!(
            "stat admission directory {}: {e}",
            directory.display()
        ))
    })?;
    let mode = metadata.permissions().mode() & 0o777;
    if !metadata.file_type().is_dir() || metadata.uid() != process_euid() || mode & 0o700 != 0o700 {
        return Err(Error::Io(format!(
            "database admission directory {} must be owner-owned and private",
            directory.display()
        )));
    }
    if mode & 0o077 != 0 {
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).map_err(|e| {
            Error::Io(format!(
                "chmod 0700 database admission directory {}: {e}",
                directory.display()
            ))
        })?;
    }
    Ok(directory)
}

fn database_admission_lock_path(
    directory: &Path,
    database_metadata: &std::fs::Metadata,
) -> PathBuf {
    use std::os::unix::fs::MetadataExt;

    directory.join(format!(
        "db-{}-{}.lock",
        database_metadata.dev(),
        database_metadata.ino()
    ))
}

#[allow(unsafe_code)]
fn lock_database_sidecar(file: &File, path: &Path) -> Result<()> {
    // SAFETY: flock reads only this borrowed sidecar descriptor; DatabaseGuard
    // retains the File until every daemon store connection has been shut down.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock {
        return Err(Error::Io(format!(
            "database {} is already admitted by a rusty-brain daemon or migration",
            path.display()
        )));
    }
    Err(Error::Io(format!(
        "lock database admission sidecar for {}: {err}",
        path.display()
    )))
}

struct BindGuard {
    socket_path: PathBuf,
    pidfile_path: PathBuf,
    _pidfile: File,
    owns_socket: bool,
    active: bool,
}

impl BindGuard {
    fn acquire(socket_path: PathBuf, pidfile_path: PathBuf) -> Result<Self> {
        let pidfile = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&pidfile_path)
            .map_err(|e| Error::Io(format!("open pidfile {}: {e}", pidfile_path.display())))?;
        fs::set_permissions(&pidfile_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| Error::Io(format!("chmod 0600 {}: {e}", pidfile_path.display())))?;
        lock_pidfile(&pidfile, &socket_path, &pidfile_path)?;
        write_pidfile(&pidfile, &pidfile_path)?;

        Ok(Self {
            socket_path,
            pidfile_path,
            _pidfile: pidfile,
            owns_socket: false,
            active: true,
        })
    }

    fn mark_socket_bound(&mut self) {
        self.owns_socket = true;
    }

    fn cleanup(&mut self) {
        if !self.active {
            return;
        }
        if self.owns_socket {
            let _ = fs::remove_file(&self.socket_path);
        }
        let _ = fs::remove_file(&self.pidfile_path);
        self.active = false;
    }
}

impl Drop for BindGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn write_pidfile(mut pidfile: &File, pidfile_path: &Path) -> Result<()> {
    pidfile
        .set_len(0)
        .map_err(|e| Error::Io(format!("truncate pidfile {}: {e}", pidfile_path.display())))?;
    pidfile
        .seek(SeekFrom::Start(0))
        .map_err(|e| Error::Io(format!("seek pidfile {}: {e}", pidfile_path.display())))?;
    write!(pidfile, "{}", std::process::id())
        .map_err(|e| Error::Io(format!("write pidfile {}: {e}", pidfile_path.display())))?;
    pidfile
        .flush()
        .map_err(|e| Error::Io(format!("flush pidfile {}: {e}", pidfile_path.display())))
}

#[allow(unsafe_code)]
fn lock_pidfile(pidfile: &File, socket_path: &Path, pidfile_path: &Path) -> Result<()> {
    // SAFETY: flock only reads the borrowed file descriptor for the duration of
    // the call. The File outlives the lock and is held by BindGuard.
    let rc = unsafe { libc::flock(pidfile.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(());
    }

    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock {
        return Err(Error::Io(format!(
            "another rusty-brain daemon is already listening at {} (pidfile {} is locked)",
            socket_path.display(),
            pidfile_path.display()
        )));
    }

    Err(Error::Io(format!(
        "lock pidfile {}: {err}",
        pidfile_path.display()
    )))
}

async fn probe_live(path: &Path) -> bool {
    match UnixStream::connect(path).await {
        Ok(stream) => {
            let mut framed = bounded_framed(stream);
            let hs = Handshake {
                contract_version: CONTRACT_VERSION,
                namespace: rb_types::Namespace::Global,
                identity: None,
            };
            if write_frame(&mut framed, &hs).await.is_err() {
                return false;
            }
            matches!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(500),
                    read_frame::<_, HandshakeAck>(&mut framed),
                )
                .await,
                Ok(Ok(_))
            )
        }
        Err(_) => false,
    }
}

/// Kernel-verified identity of a connecting peer (W2.6): `getpeereid` on
/// macOS/BSD, `SO_PEERCRED` on Linux, both via tokio's `peer_cred`. This — not
/// the client-declared handshake identity — is the connection's principal for
/// authorization decisions. The handshake identity remains provenance
/// metadata only.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PeerIdentity {
    uid: Option<u32>,
}

impl PeerIdentity {
    /// A peer with NO kernel-verified credential — never admin (fail
    /// closed). This is every HTTP connection's identity: TCP loopback has
    /// no `SO_PEERCRED`/`getpeereid`, so the HTTP surface is gated exactly
    /// like a UDS connection whose peer credentials could not be read.
    pub(crate) fn untrusted() -> Self {
        Self { uid: None }
    }

    fn from_stream(stream: &UnixStream) -> Self {
        match stream.peer_cred() {
            Ok(cred) => Self {
                uid: Some(cred.uid()),
            },
            Err(e) => {
                warn!(error = %e, "could not read peer credentials; treating peer as non-admin");
                Self { uid: None }
            }
        }
    }

    /// Admin = the kernel-verified peer uid equals the daemon's effective uid.
    /// Unreadable peer credentials are never admin (fail closed). Root is NOT
    /// special-cased: a root client gets no implicit admin grant from us (it
    /// does not need one — it can read the DB file directly).
    fn is_admin(&self) -> bool {
        self.uid.is_some_and(|uid| uid == process_euid())
    }
}

fn process_euid() -> u32 {
    // SAFETY: geteuid takes no arguments, cannot fail, and touches no memory.
    #[allow(unsafe_code)]
    unsafe {
        libc::geteuid()
    }
}

/// Operations that require a verified local user, not just a namespace:
/// administrative maintenance and explicit decisions.
///
/// EXHAUSTIVE on purpose (no `_` arm): a newly added `Request` variant fails
/// to compile here until its author makes a deliberate admin/non-admin
/// ungated, defeating the W2.6 admin boundary.
fn is_admin_op(req: &Request) -> bool {
    match req {
        // Decisions are namespace-scoped but require the same verified UID
        // as maintenance, plus an explicit client surface at dispatch.
        Request::Decision(_)
        | Request::ProjectReadiness
        | Request::FoldReceipt { .. }
        | Request::RunJob { .. }
        | Request::Reembed { .. }
        | Request::NamespaceRename { .. }
        | Request::Scrub
        | Request::RetryCleanup => true,
        // Forget: only the HARD EXECUTE purges irreversibly — peer-gated
        // like Scrub. Apply-execute archives (reversible, namespace-scoped
        // like Delete) and dry-runs of either mode are read-only, so none of
        // those are admin.
        Request::Forget { mode, dry_run, .. } => *mode == rb_types::ForgetMode::Hard && !dry_run,
        // Namespace-scoped by the handshake: not admin. Review/Resolve
        // (PRD 2026-07-02) are deliberately non-admin: every review action is
        // reversible (supersede/archive are soft, demote is an update) and
        // namespace-scoped — the Forget APPLY precedent, not the hard purge.
        Request::Remember { .. }
        | Request::HasHistoricalDuplicate { .. }
        | Request::HashedAnchors { .. }
        | Request::ReportAnchorObservations { .. }
        | Request::Recall { .. }
        | Request::Get { .. }
        | Request::List { .. }
        | Request::Graph { .. }
        | Request::Update { .. }
        | Request::Link { .. }
        | Request::Feedback { .. }
        | Request::Delete { .. }
        | Request::Context
        | Request::Subscribe { .. }
        | Request::Stats { .. }
        | Request::History { .. }
        | Request::Review { .. }
        | Request::Resolve { .. }
        | Request::Ping => false,
    }
}

/// Map a same-host UDS peer's DECLARED surface onto the write-channel tag
/// (Vikunja #69). Honesty note (PR #89 review): the kernel credential
/// verifies *which user* connected (`getpeereid`/`SO_PEERCRED`), not *which
/// binary* — `source` is the honest first-party client's self-report, so
/// this separates honest first-party paths and degrades unknown/old clients
/// to `None` (unverified); it is NOT a defense against a hostile same-user
/// process, which the threat model already treats as inside the boundary.
/// Only recognized first-party surfaces earn a channel; everything else
/// stays `None`, never a guess. The value lands in the `origin_channel`
/// column, outside any client-controlled *request* payload field.
fn uds_write_channel(source: Option<&str>) -> Option<rb_types::WriteChannel> {
    use rb_types::WriteChannel;
    match source {
        Some("hook") => Some(WriteChannel::Hook),
        Some("mcp") => Some(WriteChannel::Mcp),
        Some("cli") => Some(WriteChannel::Cli),
        // "startup" (session digest), "job", and unknown surfaces are not
        // write channels; the write gate decides whether an unverified
        // channel may write at all (`allow_unverified_channel`, default on).
        _ => None,
    }
}

/// Connection-scoped cwd, not connection-scoped state. The engine offloads
/// each synchronous snapshot so bounded git probes cannot block its runtime.
struct GitRepoState(Option<std::path::PathBuf>);

impl rb_engine::RepoStateProvider for GitRepoState {
    fn snapshot(&self) -> Option<rb_types::RepoSnapshot> {
        rb_config::anchor_verify::repo_snapshot(
            self.0.as_deref()?,
            std::time::Duration::from_secs(2),
        )
    }
}

/// An omitted daemon override inherits the engine's calibrated gate. Only
/// an explicit zero requests the low-level builder's `None` (gate off).
pub(crate) fn configured_engine(
    store: StoreHandle,
    embedder: SharedEmbedder,
    namespace: rb_types::Namespace,
    fusion: rb_engine::FusionMode,
    threshold: Option<f32>,
    gate: rb_types::WriteGateConfig,
) -> MemoryEngine<StoreHandle, SharedEmbedder> {
    let engine = MemoryEngine::new(store, embedder, namespace)
        .with_fusion_mode(fusion)
        .with_write_gate(gate);
    match threshold {
        None => engine,
        Some(0.0) => engine.with_abstain_threshold(None),
        Some(value) => engine.with_abstain_threshold(Some(value)),
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_connection(
    stream: UnixStream,
    store: StoreHandle,
    embedder: SharedEmbedder,
    enricher: Option<Arc<dyn Enricher>>,
    jobs_config: JobsConfig,
    retention_policy: Option<rb_types::RetentionPolicy>,
    request_idle_timeout: std::time::Duration,
    recall_counters: Arc<RecallChannelCounters>,
    fusion_mode: rb_engine::FusionMode,
    abstain_threshold: Option<f32>,
    write_gate: rb_types::WriteGateConfig,
) -> Result<()> {
    // W2.6 peer identity: read the kernel-verified peer credentials
    // (`getpeereid`/`SO_PEERCRED` via tokio's `peer_cred`) BEFORE any frame is
    // parsed. This is the connection's principal — nothing the client declares
    // in the handshake can claim it. Admin ops are gated on it below;
    // fail-closed: an unreadable peer cred is a non-admin connection.
    let peer = PeerIdentity::from_stream(&stream);

    let mut framed = bounded_framed(stream);

    // Enforce a short deadline for the handshake so a stalled client cannot
    // tie up a connection slot indefinitely before even identifying itself.
    let handshake: Handshake = match timeout(HANDSHAKE_TIMEOUT, read_frame(&mut framed)).await {
        Ok(Ok(hs)) => hs,
        Ok(Err(_)) | Err(_) => return Ok(()), // parse error or timeout: drop silently
    };

    if handshake.contract_version != CONTRACT_VERSION {
        let ack = HandshakeAck {
            contract_version: CONTRACT_VERSION,
            ok: false,
            message: Some(format!(
                "contract mismatch: server {CONTRACT_VERSION}, client {}",
                handshake.contract_version
            )),
            capabilities: vec![],
        };
        write_frame(&mut framed, &ack).await?;
        return Ok(());
    }

    let namespace = match validate_namespace(handshake.namespace) {
        Ok(namespace) => namespace,
        Err(e) => {
            let ack = HandshakeAck {
                contract_version: CONTRACT_VERSION,
                ok: false,
                message: Some(e.to_string()),
                capabilities: vec![],
            };
            write_frame(&mut framed, &ack).await?;
            return Ok(());
        }
    };
    let mut ack = HandshakeAck {
        contract_version: CONTRACT_VERSION,
        ok: true,
        message: None,
        // Typed code anchors (PRD 2026-07-02): this daemon evaluates anchor
        // payloads, so advertise the capability — clients gate anchor-bearing
        // requests on it (pre-anchor daemons never send it). Old clients
        // ignore the additive field.
        capabilities: vec![
            rb_proto::CAP_ANCHORS.to_string(),
            CAP_HUMAN_CURATION.to_string(),
            rb_proto::CAP_AGENT_DECISIONS.to_string(),
            rb_proto::CAP_LEGACY_QUARANTINE.to_string(),
            // Recording-time `as_of` lists (Vikunja #102): clients refuse to
            // send `as_of` to a daemon that does not advertise this.
            rb_proto::CAP_AS_OF.to_string(),
        ],
    };
    if peer.is_admin() {
        ack.capabilities.push(rb_proto::CAP_FOLD_RECEIPT.into());
        ack.capabilities
            .push(rb_proto::CAP_PROJECT_READINESS.into());
    }
    write_frame(&mut framed, &ack).await?;

    // Connection-scoped provenance (W0.5): client-declared identity with a
    // daemon-side whoami fallback for user/host (same-host UDS, so the daemon's
    // view is authoritative when the client stays silent). agent/session/source
    // are client knowledge only — an old client (no identity) leaves them None.
    let identity = handshake.identity.unwrap_or_default();
    let provenance = rb_engine::Provenance {
        origin_user: identity.user.or_else(rb_config::current_user),
        origin_host: identity.host.or_else(rb_config::current_hostname),
        origin_agent: identity.agent,
        origin_source: identity.source.clone(),
        session_id: identity.session_id,
        // Vikunja #69 daemon-stamped write channel: derived once from the
        // handshake identity's declared surface, NOT from any per-request
        // payload — request fields cannot forge the column. The kernel
        // verifies the peer's UID; the surface string itself is the honest
        // client's self-report (see `uds_write_channel`), so the tag
        // separates first-party paths and degrades everything else to
        // `None` = unverified, which the write gate treats via
        // `allow_unverified_channel`.
        channel: uds_write_channel(identity.source.as_deref()),
    };

    // Resolve only an absolute declared directory; never fall back to the
    // daemon's cwd. Keep its state live for long-lived MCP/proto connections.
    let repo_cwd = match identity.cwd.map(std::path::PathBuf::from) {
        Some(cwd) if cwd.is_absolute() => tokio::task::spawn_blocking(move || {
            let cwd = cwd.canonicalize().ok()?;
            cwd.is_dir().then_some(cwd)
        })
        .await
        .ok()
        .flatten(),
        _ => None,
    };
    let repo_state = std::sync::Arc::new(GitRepoState(repo_cwd));
    let store_for_stream = store.clone();
    let job_store = store.clone();
    let enrichment_active = enricher.is_some();
    let engine = {
        let base = configured_engine(
            store,
            embedder,
            namespace.clone(),
            fusion_mode,
            abstain_threshold,
            write_gate,
        )
        .with_repo_state_provider(repo_state);
        match enricher {
            Some(e) => base.with_enricher(e),
            None => base,
        }
    };
    loop {
        // Break the loop if the client is idle for too long between requests.
        let req: Request = match timeout(request_idle_timeout, read_frame(&mut framed)).await {
            Ok(Ok(req)) => req,
            Ok(Err(_)) => break, // parse error or clean close
            Err(_) => {
                warn!("client idle timeout; closing connection");
                break;
            }
        };
        // Subscribe converts this connection into a one-way change stream. It
        // never returns to request/response cadence; it runs until the client
        // disconnects or the broadcast closes.
        if let Request::Subscribe { since } = req {
            stream_changes(&mut framed, &store_for_stream, &namespace, since).await;
            break;
        }
        let resp = dispatch(
            &engine,
            &job_store,
            &jobs_config,
            retention_policy.as_ref(),
            &provenance,
            &recall_counters,
            &namespace,
            enrichment_active,
            peer,
            req,
        )
        .await;
        write_frame(&mut framed, &resp).await?;
    }

    Ok(())
}

/// Stream namespace-scoped change events to a subscriber until the client
/// disconnects or the broadcast closes.
///
/// HARD RULE: this must NEVER block the writer. It only reads from the broadcast
/// receiver (which drops oldest and reports `Lagged` for slow consumers) and
/// writes to this one connection's socket; a write error means the client is
/// gone, so we stop. Events outside `namespace` are filtered server-side (fail
/// closed: only exact-namespace events are forwarded).
async fn stream_changes(
    framed: &mut Framed<UnixStream, LengthDelimitedCodec>,
    store: &StoreHandle,
    namespace: &rb_types::Namespace,
    since: Option<u64>,
) {
    let mut rx = store.subscribe();
    // Acknowledge the subscription now that the broadcast receiver is registered.
    // The client blocks in `subscribe()` until it sees this frame, so it cannot
    // commit (or unblock a peer that commits) a change that races ahead of an
    // active receiver and is silently missed.
    if write_frame(framed, &Response::SubscribeAck).await.is_err() {
        return; // client already gone
    }
    // W2.7 replay-on-reconnect: with a cursor, replay every oplog change after
    // it BEFORE live streaming. The broadcast receiver above is already
    // registered, so a write landing during replay is buffered, not lost; the
    // `replayed_to` watermark below drops the overlap (a live event whose seq
    // the replay already delivered).
    let mut replayed_to = since.unwrap_or(0);
    if let Some(cursor) = since {
        let mut after = cursor;
        loop {
            let page = match store
                .oplog_changes_since(namespace.clone(), after, OPLOG_REPLAY_BATCH)
                .await
            {
                Ok(page) => page,
                Err(e) => {
                    // Fail open to live-only streaming: the consumer keeps its
                    // cursor and can retry; killing the stream would lose more.
                    warn!(error = %e, "oplog replay failed; continuing with live stream only");
                    break;
                }
            };
            // Paginate on ROWS SCANNED, not events emitted: a page can return
            // fewer events than scanned rows (bulk-admin rows are filtered),
            // so `changes.len() < BATCH` would terminate early and drop every
            // change after a page that contained filtered rows (W2.7 bug #2).
            let done = page.scanned < OPLOG_REPLAY_BATCH;
            // Advance the dedup watermark to the highest seq SCANNED (not just
            // emitted): every overlap event with seq ≤ this was covered by the
            // replay, so the live loop can safely drop it. No live event ever
            // carries a filtered bulk-row seq (those publish no broadcast).
            replayed_to = replayed_to.max(page.last_seq);
            for evt in page.changes {
                if write_frame(framed, &Response::Change(evt)).await.is_err() {
                    return; // client disconnected mid-replay
                }
            }
            if done {
                break;
            }
            // Advance past every SCANNED row (incl. skipped ones) or a full
            // page of skipped rows would re-scan forever / drop later rows.
            after = page.last_seq;
        }
    }
    loop {
        match rx.recv().await {
            Ok(evt) => {
                if &evt.namespace != namespace {
                    continue; // cross-namespace event: never leak it
                }
                // Overlap dedup: this event committed before (or during) the
                // replay window and was already delivered from the oplog. An
                // event without a seq cannot be compared — deliver it
                // (over-notify is safe; silent drop is not).
                if evt.seq.is_some_and(|s| s <= replayed_to) {
                    continue;
                }
                if write_frame(framed, &Response::Change(evt)).await.is_err() {
                    break; // client disconnected
                }
            }
            Err(RecvError::Lagged(dropped)) => {
                // The subscriber fell behind; the broadcast dropped `dropped`
                // events for it. Surface the count and keep streaming.
                if write_frame(framed, &Response::Lagged { dropped })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Err(RecvError::Closed) => break, // daemon shutting down
        }
    }
}

pub(crate) fn validate_namespace(namespace: rb_types::Namespace) -> Result<rb_types::Namespace> {
    let encoded = namespace.as_db_string();
    let parsed = rb_types::Namespace::parse_db_string(&encoded)?;
    if parsed == namespace {
        Ok(namespace)
    } else {
        Err(Error::InvalidNamespace(encoded))
    }
}

/// Apply ONE review resolution (PRD 2026-07-02 REV-2). Fail-closed order:
/// validate the action shape against the item's REASON and member ids
/// (merge is near-duplicate-only), re-validate the planned relationship at
/// resolve time (the PR #63 TOCTOU fix — a contradiction item must still be
/// an active contradiction pair; a near-dup merge re-proves similarity
/// inside the writer transaction), resolve every member through the
/// namespace-scoped engine (`peek` — a maintenance read must not pollute the
/// W3.7 access signal; a foreign or missing id is `NotFound` before any
/// write), mutate, then record the `review_resolve` audit row (REV-4).
///
/// Merge is ONE writer transaction end to end (the PR #63 atomicity fix):
/// the combined memory is COMPOSED through the engine (validated, enriched,
/// embedded, provenance-stamped — `MemoryEngine::compose_note`, the same
/// construction `remember` commits) and handed to
/// `StoreHandle::review_merge`, whose single store transaction re-validates,
/// inserts, copies the originals' external edges, supersedes both originals
/// behind the pointer guard, and writes the audit row. Any failure rolls the
/// WHOLE merge back — no orphaned combined memory, no split chain; a raced
/// resolution loses with the distinct [`Error::StalePlan`], which the policy
/// sweep treats as skip-and-continue.
#[allow(clippy::too_many_arguments)] // the resolve context is irreducible here
async fn apply_review_action<P>(
    engine: &MemoryEngine<StoreHandle, P>,
    job_store: &StoreHandle,
    provenance: &rb_engine::Provenance,
    namespace: &rb_types::Namespace,
    reason: rb_types::ReviewReason,
    ids: &[rb_types::MemoryId],
    action: &rb_types::ReviewAction,
    threshold: f32,
    explicit: bool,
    reviewed_seq: Option<u64>,
) -> Result<rb_types::ReviewResolution>
where
    P: EmbeddingProvider,
{
    use rb_types::{MemberConfidence, ReviewAction};

    action.validate(reason, ids)?;
    // A dependency item is resolved against the evidence that was listed.
    // Without the position the reviewer was shown up to, a keep or demote
    // would acknowledge every event recorded so far, including ones that
    // arrived after the listing and were never shown. Fail closed. (Archive
    // retires the dependent, and snooze acknowledges nothing.)
    if reason == rb_types::ReviewReason::DependencyChanged
        && matches!(
            action,
            ReviewAction::Keep { .. } | ReviewAction::Demote { .. }
        )
        && reviewed_seq.is_none()
    {
        return Err(Error::InvalidArgument(
            "resolving a dependency_changed item needs reviewed_seq, the highest event \
             position the item listed; list the queue and resolve the item as listed"
                .to_string(),
        ));
    }
    let key = rb_types::review_item_key(reason, ids);

    // Resolve-time revalidation of the claimed relationship (PR #63 TOCTOU
    // fix). Contradiction items are re-proved here for EVERY action; a
    // near-dup MERGE is re-proved inside the atomic store transaction below
    // (where the guard is race-free). Non-merge actions on other reasons are
    // individually-targeted, reversible primitives.
    if reason == rb_types::ReviewReason::Contradiction {
        if let [a, b] = ids {
            let still = job_store
                .contradiction_pair_active(namespace.clone(), a.clone(), b.clone())
                .await?;
            if !still {
                return Err(Error::StalePlan(format!(
                    "{a} and {b} no longer form an active contradiction; re-run \
                     review for a fresh queue"
                )));
            }
        }
    }

    let mut notes = Vec::with_capacity(ids.len());
    for id in ids {
        match engine.peek(id.clone()).await? {
            Some(note) => notes.push(note),
            None if !explicit => {
                return Err(Error::StalePlan(format!("{id} disappeared before review")))
            }
            None => return Err(Error::NotFound(id.clone())),
        }
    }

    let mut resolution = rb_types::ReviewResolution {
        key: key.clone(),
        action: action.kind_str().to_string(),
        ..Default::default()
    };

    match action {
        ReviewAction::Keep {
            bump,
            observations,
            state,
        } => {
            if reason == rb_types::ReviewReason::AnchorChanged {
                // A reaffirmation: the store re-stamps the drifted hashes
                // and writes the audit row in one transaction, or refuses
                // with `cannot_reaffirm` and changes nothing.
                let details = serde_json::json!({
                    "key": key,
                    "action": "keep",
                    "ids": ids.iter().map(std::string::ToString::to_string).collect::<Vec<_>>(),
                    "reaffirmed_by": {
                        "user": provenance.origin_user,
                        "agent": provenance.origin_agent,
                        "source": provenance.origin_source,
                    },
                    "observations": observations,
                    "state": state,
                })
                .to_string();
                job_store
                    .review_reaffirm(
                        namespace.clone(),
                        notes[0].id.clone(),
                        observations.clone(),
                        state.clone().unwrap_or_default(),
                        details,
                    )
                    .await?;
            }
            if *bump && reason == rb_types::ReviewReason::AnchorChanged {
                // The reaffirmation above is committed. A bump that fails
                // now must not turn the reply into an error for a keep that
                // did happen (a retry would get `stale_plan`): it is logged
                // and left out of the reply's confidence list.
                let note = &notes[0];
                let confidence = (note.confidence + rb_types::REVIEW_KEEP_BUMP).clamp(0.0, 1.0);
                match engine
                    .update(
                        note.id.clone(),
                        rb_types::MemoryUpdates {
                            confidence: Some(confidence),
                            ..Default::default()
                        },
                    )
                    .await
                {
                    Ok(_) => resolution.confidence.push(MemberConfidence {
                        id: note.id.clone(),
                        confidence,
                    }),
                    Err(e) => warn!(
                        error = %e,
                        memory = %note.id,
                        "reaffirmed, but the confidence bump failed; not retried"
                    ),
                }
            } else if *bump {
                for note in &notes {
                    let confidence = (note.confidence + rb_types::REVIEW_KEEP_BUMP).clamp(0.0, 1.0);
                    engine
                        .update(
                            note.id.clone(),
                            rb_types::MemoryUpdates {
                                confidence: Some(confidence),
                                ..Default::default()
                            },
                        )
                        .await?;
                    resolution.confidence.push(MemberConfidence {
                        id: note.id.clone(),
                        confidence,
                    });
                }
            }
        }
        ReviewAction::Merge => {
            let originals: [rb_types::MemoryNote; 2] = notes
                .try_into()
                .map_err(|_| Error::InvalidArgument("merge requires two originals".into()))?;
            let [a, b] = &originals;
            // A review merge retires both originals. Only a superseding write
            // can transfer a choice key to its replacement.
            if a.choice_key.is_some() || b.choice_key.is_some() {
                let reason =
                    "merge would retire a choice holder; use a superseding write".to_string();
                return Err(if explicit {
                    Error::InvalidArgument(reason)
                } else {
                    Error::StalePlan(reason)
                });
            }
            // Quarantine is demotion, never laundering (PR #89 review):
            // `peek` does not filter quarantined rows, and a merged row is
            // composed fresh under THIS connection's channel — merging a
            // quarantined member would move its untrusted-origin content
            // into a clean row without the user ever seeing a
            // `[quarantined]` marker. Refuse; the quarantine must be
            // explicitly resolved (e.g. admin forget) first.
            if a.is_quarantined() || b.is_quarantined() {
                if !explicit {
                    return Err(Error::StalePlan("a member is quarantined".into()));
                }
                return Err(Error::InvalidArgument(
                    "merge refused: one member is quarantined (untrusted origin); \
                     resolve its quarantine before merging"
                        .to_string(),
                ));
            }
            let (note, embedding) = if explicit {
                // Deterministic combine: identical contents collapse to one;
                // otherwise both bodies are kept, first member first. Metadata
                // keeps the strongest signal (max importance/confidence) and the
                // union of keywords/tags/files/anchors; the graph edges are
                // unioned inside the store transaction.
                let content = if a.content == b.content {
                    a.content.clone()
                } else {
                    format!("{}\n\n---\n\n{}", a.content, b.content)
                };
                let mut keywords = a.keywords.clone();
                for k in &b.keywords {
                    if !keywords.contains(k) {
                        keywords.push(k.clone());
                    }
                }
                let mut tags = a.tags.clone();
                for t in &b.tags {
                    if !tags.contains(t) {
                        tags.push(t.clone());
                    }
                }
                let mut related_files = a.related_files.clone();
                for f in &b.related_files {
                    if !related_files.contains(f) {
                        related_files.push(f.clone());
                    }
                }
                let mut anchors = a.anchors.clone();
                for an in &b.anchors {
                    if !anchors.contains(an) {
                        anchors.push(an.clone());
                    }
                }
                let context = [&a.context, &b.context]
                    .into_iter()
                    .find(|c| !c.is_empty())
                    .cloned();
                let memory_type = if b.importance > a.importance {
                    b.memory_type
                } else {
                    a.memory_type
                };
                engine
                    .compose_note(rb_engine::RememberInput {
                        legacy_unknown: false,
                        content,
                        context,
                        memory_type,
                        importance: a.importance.max(b.importance),
                        keywords,
                        tags,
                        related_files,
                        human_curated: false,
                        confidence: Some(a.confidence.max(b.confidence)),
                        provenance: provenance.clone(),
                        // Daemon-internal continuity (Vikunja #63), conservative
                        // (PR #89 review): the merged body is only as backed as
                        // its WEAKEST member — max() would let an
                        // agent-attested near-duplicate ride a measured row's
                        // class, the exact self-promotion the ladder forbids.
                        trust_class: Some(a.trust_class.min(b.trust_class)),
                        choice_key: None,
                        anchors,
                    })
                    .await?
            } else {
                engine
                    .compose_policy_merge(a, a.importance.max(b.importance), provenance.channel)
                    .await?
            };
            let new_id = note.id.clone();
            let details = serde_json::json!({
                "key": key,
                "action": "merge",
                "ids": ids.iter().map(std::string::ToString::to_string).collect::<Vec<_>>(),
                "merged_into": new_id.to_string(),
                "actor": {
                    "source": provenance.origin_source,
                    "channel": provenance.channel,
                    "user": provenance.origin_user,
                    "agent": provenance.origin_agent,
                },
            })
            .to_string();
            job_store
                .review_merge(
                    namespace.clone(),
                    originals,
                    threshold,
                    note,
                    embedding,
                    details,
                    explicit,
                )
                .await?;
            resolution.merged_into = Some(new_id);
            // The audit row was written INSIDE the merge transaction.
            return Ok(resolution);
        }
        ReviewAction::Archive { id } => {
            if explicit {
                engine.delete(id.clone()).await?;
            } else if !job_store
                .archive_unattended(namespace.clone(), id.clone())
                .await?
            {
                return Err(Error::StalePlan(format!(
                    "{id} became curated before policy archive"
                )));
            }
        }
        ReviewAction::Demote { id } => {
            // `validate` proved membership; the note is in `notes`.
            if let Some(note) = notes.iter().find(|n| &n.id == id) {
                let confidence = (note.confidence - rb_types::REVIEW_DEMOTE_STEP).clamp(0.0, 1.0);
                if explicit {
                    engine
                        .update(
                            id.clone(),
                            rb_types::MemoryUpdates {
                                confidence: Some(confidence),
                                ..Default::default()
                            },
                        )
                        .await?;
                } else if !job_store
                    .set_confidence(namespace.clone(), id.clone(), confidence)
                    .await?
                {
                    return Err(Error::StalePlan(format!(
                        "{id} became curated before policy demotion"
                    )));
                }
                resolution.confidence.push(MemberConfidence {
                    id: id.clone(),
                    confidence,
                });
            }
        }
        ReviewAction::Snooze { days } => {
            let details = serde_json::json!({
                "key": key,
                "action": "snooze",
                "days": days,
            })
            .to_string();
            // The snooze op writes its own `review_resolve` oplog row inside
            // the same transaction as the review_state upsert.
            let until = job_store
                .review_snooze(namespace.clone(), key.clone(), *days, details)
                .await?;
            resolution.snoozed_until = Some(until);
            return Ok(resolution);
        }
    }

    if reason == rb_types::ReviewReason::AnchorChanged
        && matches!(action, ReviewAction::Keep { .. })
    {
        // The reaffirm transaction already wrote the audit row.
        return Ok(resolution);
    }

    // REV-4: every non-snooze resolution stamps reviewed_at (clearing any
    // snooze — the user acted) and appends one `review_resolve` oplog row.
    // The per-memory mutations above already wrote their own oplog rows
    // through the existing primitives.
    let details = serde_json::json!({
        "key": key,
        "action": action.kind_str(),
        "ids": ids.iter().map(std::string::ToString::to_string).collect::<Vec<_>>(),
    })
    .to_string();
    job_store
        .record_review_resolution_up_to(namespace.clone(), key, details, reviewed_seq)
        .await?;
    Ok(resolution)
}

/// Execute an already-generated review plan under `policy` (the apply half of
/// `run_review_sweep`, split out so plan staleness is testable): derive each
/// item's action through the pure `ReviewPolicy::plan_action` (the SAME
/// mapping a dry-run shows) and apply it via [`apply_review_action`].
///
/// Failure semantics (PR #60 partial-outcome shape + the PR #63 refinement):
/// a distinct [`Error::StalePlan`] — the item was resolved concurrently or
/// its relationship dissolved between plan and apply — is a benign collision:
/// counted as `skipped`, the pass continues. Any OTHER error stops the pass
/// re-runnably; completed items stay committed. The bulk `review_sweep` oplog
/// row is written unconditionally.
async fn execute_review_plan<P>(
    engine: &MemoryEngine<StoreHandle, P>,
    job_store: &StoreHandle,
    provenance: &rb_engine::Provenance,
    namespace: &rb_types::Namespace,
    policy: rb_types::ReviewPolicy,
    plan: &rb_types::ReviewPlan,
    threshold: f32,
) -> Result<rb_types::ReviewOutcome>
where
    P: EmbeddingProvider,
{
    let mut outcome = rb_types::ReviewOutcome {
        policy: Some(policy),
        total_items: plan.items.len() as u64,
        ..Default::default()
    };
    let mut failure: Option<String> = None;
    for item in &plan.items {
        let Some(action) = policy.plan_action(item) else {
            outcome.skipped += 1;
            continue;
        };
        let ids: Vec<rb_types::MemoryId> = item.members.iter().map(|m| m.id.clone()).collect();
        match apply_review_action(
            engine,
            job_store,
            provenance,
            namespace,
            item.reason,
            &ids,
            &action,
            threshold,
            false,
            None,
        )
        .await
        {
            Ok(_) => match action {
                rb_types::ReviewAction::Keep { .. } => outcome.kept += 1,
                rb_types::ReviewAction::Merge => outcome.merged += 1,
                rb_types::ReviewAction::Archive { .. } => outcome.archived += 1,
                rb_types::ReviewAction::Demote { .. } => outcome.demoted += 1,
                rb_types::ReviewAction::Snooze { .. } => outcome.snoozed += 1,
            },
            Err(Error::StalePlan(reason)) => {
                // Benign collision: someone resolved the item (or its
                // relationship dissolved) between plan and apply. Skip it —
                // the rest of the batch must still complete.
                tracing::debug!(key = %item.key, %reason, "review item went stale; skipping");
                outcome.skipped += 1;
            }
            Err(e) => {
                // The failed item's own steps rolled back or stand alone;
                // earlier items are committed. Stop (re-runnable), report
                // the partial pass.
                failure = Some(format!("{} of {} failed: {e}", action.kind_str(), item.key));
                break;
            }
        }
    }
    // The bulk row records the RUN unconditionally (the retention_sweep
    // precedent): a zero-change or partial pass is still a durable, auditable
    // run. A failure recording it never erases the completed batch.
    let details = serde_json::json!({
        "policy": policy.as_str(),
        "merged": outcome.merged,
        "archived": outcome.archived,
        "demoted": outcome.demoted,
        "kept": outcome.kept,
        "snoozed": outcome.snoozed,
        "skipped": outcome.skipped,
        "total_items": outcome.total_items,
        "failure": failure,
    })
    .to_string();
    if let Err(e) = job_store
        .record_review_sweep(namespace.clone(), details)
        .await
    {
        let msg = format!("recording the sweep run: {e}");
        failure = Some(match failure {
            Some(prior) => format!("{prior}; {msg}"),
            None => msg,
        });
    }
    outcome.failure = failure;
    Ok(outcome)
}

/// One bounded review apply pass (REV-3 `--apply --policy`): recompute the
/// queue, then execute it via [`execute_review_plan`].
async fn run_review_sweep<P>(
    engine: &MemoryEngine<StoreHandle, P>,
    job_store: &StoreHandle,
    provenance: &rb_engine::Provenance,
    namespace: &rb_types::Namespace,
    policy: rb_types::ReviewPolicy,
    params: rb_store::ReviewQueueParams,
) -> Result<rb_types::ReviewOutcome>
where
    P: EmbeddingProvider,
{
    // The same preparation the preview uses, so the pass acts on exactly
    // the items a preview of this queue lists.
    let plan = prepare_review_plan(
        job_store.review_plan(namespace.clone(), params).await?,
        Some(policy),
    )?;
    execute_review_plan(
        engine,
        job_store,
        provenance,
        namespace,
        policy,
        &plan,
        params.threshold,
    )
    .await
}

/// The plan a review request works with: the queue, the policy's planned
/// actions when a policy is named, fitted to one frame.
///
/// Item count is bounded by the request's limit, but an item's size is not:
/// summaries, drift lists and up to 20 dependency events each add up, and a
/// plan that does not fit would be rejected by the encoder and never reach
/// the client. Whole items are dropped from the END of the queue (the lowest
/// priority) until the reply fits, and the plan says it was truncated, so the
/// client re-runs to continue. Items are never cut down: what a reviewer
/// resolves is exactly what an item listed, and its evidence position stays
/// valid. `totals` keep the full counts.
///
/// BOTH the preview and the apply pass go through this, so a policy pass
/// acts on exactly the items its preview listed and never on one the
/// preview had to leave out.
///
/// An item too large to send alone is an error naming the item, never an
/// empty plan: an empty plan reads as "nothing needs review".
fn prepare_review_plan(
    mut plan: rb_types::ReviewPlan,
    policy: Option<rb_types::ReviewPolicy>,
) -> Result<rb_types::ReviewPlan> {
    if let Some(policy) = policy {
        plan.policy = Some(policy);
        plan.planned = plan
            .items
            .iter()
            .filter_map(|item| {
                policy
                    .plan_action(item)
                    .map(|action| rb_types::PlannedResolution {
                        key: item.key.clone(),
                        action,
                    })
            })
            .collect();
    }
    loop {
        let response = Response::ReviewPlanned { plan };
        let fits = history_frame_fits(&response)?;
        let Response::ReviewPlanned { plan: checked } = response else {
            unreachable!("constructed as ReviewPlanned above");
        };
        plan = checked;
        if fits {
            return Ok(plan);
        }
        match plan.items.as_slice() {
            [] => {
                return Err(Error::Storage(
                    "review plan exceeds the wire byte budget with no items".to_string(),
                ))
            }
            [only] => {
                return Err(Error::InvalidArgument(format!(
                    "review item {} is too large to send in one reply; resolve it by id \
                     (rusty-brain get, then update, archive or supersede the memory)",
                    only.key
                )))
            }
            _ => {}
        }
        // Drop a quarter of the items each round, at least one, never the
        // first: a single item that cannot be sent is the error above.
        let keep = (plan.items.len() - (plan.items.len() / 4).max(1)).max(1);
        plan.items.truncate(keep);
        let kept: std::collections::HashSet<&str> =
            plan.items.iter().map(|item| item.key.as_str()).collect();
        plan.planned
            .retain(|planned| kept.contains(planned.key.as_str()));
        plan.truncated = true;
    }
}

fn history_frame_fits(response: &Response) -> Result<bool> {
    struct ByteBudget(usize);
    impl Write for ByteBudget {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.checked_sub(bytes.len()).ok_or_else(|| {
                std::io::Error::other("history response exceeds the wire byte budget")
            })?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    match serde_json::to_writer(ByteBudget(rb_proto::MAX_FRAME_BYTES), response) {
        Ok(()) => Ok(true),
        Err(error) if error.is_io() => Ok(false),
        Err(error) => Err(Error::Serialization(error.to_string())),
    }
}

fn bounded_choice_page(memories: Vec<rb_types::MemoryNote>) -> Result<Response> {
    let mut response = Response::Listed { memories };
    while !history_frame_fits(&response)? {
        let Response::Listed { memories } = &mut response else {
            unreachable!()
        };
        if memories.len() <= 1 {
            return Err(Error::InvalidArgument(
                "a single choice exceeds the 1 MiB wire limit".into(),
            ));
        }
        memories.truncate(memories.len() / 2);
    }
    Ok(response)
}

fn bounded_hashed_anchor_response(
    anchors: Vec<rb_types::HashedAnchor>,
    limit: usize,
    filtered: bool,
) -> Result<Response> {
    if anchors.len() > limit {
        return Err(Error::InvalidArgument(format!(
            "filtered hashed anchor lookup exceeds the limit of {limit} anchors"
        )));
    }
    let mut response = Response::HashedAnchors { anchors };
    while !history_frame_fits(&response)? {
        if filtered {
            return Err(Error::InvalidArgument(
                "filtered hashed anchor lookup exceeds the 1 MiB wire limit".into(),
            ));
        }
        let Response::HashedAnchors { anchors } = &mut response else {
            unreachable!("constructed as HashedAnchors above");
        };
        if anchors.len() <= 1 {
            return Err(Error::InvalidArgument(
                "a single hashed anchor exceeds the 1 MiB wire limit".into(),
            ));
        }
        // Only unfiltered clients page by the count actually returned.
        anchors.truncate(anchors.len() / 2);
    }
    Ok(response)
}

fn bounded_history_response(history: rb_types::MemoryHistory) -> Result<Response> {
    let mut response = Response::History { history };
    if history_frame_fits(&response)? {
        return Ok(response);
    }
    // Drop optional rows, never qualifications from the target's stored evidence.
    if let Response::History { history } = &mut response {
        history.edges.clear();
        history.truncated = true;
    }
    if history_frame_fits(&response)? {
        return Ok(response);
    }
    if let Response::History { history } = &mut response {
        history.chain.retain(|entry| entry.is_target);
        for entry in &mut history.chain {
            entry.predecessors.clear();
        }
    }
    if history_frame_fits(&response)? {
        Ok(response)
    } else {
        Err(Error::InvalidArgument(
            "history target detail exceeds the 1 MiB wire limit; reduce oversized \
             summary, context, or other metadata before retrying; target evidence \
             was not truncated"
                .to_string(),
        ))
    }
}

async fn dispatch_decision<P: EmbeddingProvider>(
    engine: &MemoryEngine<StoreHandle, P>,
    store: &StoreHandle,
    provenance: &rb_engine::Provenance,
    namespace: &rb_types::Namespace,
    mut decision: rb_types::Decision,
) -> Result<Response> {
    use rb_types::{Decision, WriteChannel};
    if !matches!(
        provenance.channel,
        Some(WriteChannel::Cli | WriteChannel::Mcp)
    ) {
        return Err(Error::PermissionDenied(
            "decisions require a local CLI or MCP connection".into(),
        ));
    }
    decision.normalize()?;
    match decision {
        Decision::Write(write) => {
            let key = write.request_key()?;
            let input = RememberInput {
                choice_key: Some(write.choice_key),
                content: write.content,
                context: Some(write.rationale),
                memory_type: rb_types::MemoryType::ArchitectureDecision,
                importance: 5,
                keywords: Vec::new(),
                tags: Vec::new(),
                related_files: Vec::new(),
                confidence: None,
                provenance: provenance.clone(),
                anchors: vec![write.file],
                human_curated: false,
                legacy_unknown: false,
                trust_class: None,
            };
            let (id, replay) = engine
                .remember_decision(input, write.supersedes, key)
                .await?;
            Ok(Response::Remembered { id, replay })
        }
        Decision::Get { choice_key } => {
            let current = store.decision_get(namespace.clone(), choice_key).await?;
            let response = Response::DecisionCurrent { current };
            if !history_frame_fits(&response)? {
                return Err(Error::InvalidArgument(
                    "decision detail exceeds the 1 MiB wire limit; no evidence was truncated"
                        .into(),
                ));
            }
            Ok(response)
        }
        Decision::Impact {
            source_id,
            after,
            limit,
        } => {
            let impact = store
                .decision_impact(namespace.clone(), source_id, after, limit)
                .await?;
            let mut response = Response::DecisionImpact { impact };
            while !history_frame_fits(&response)? {
                let Response::DecisionImpact { impact } = &mut response else {
                    unreachable!()
                };
                if impact.items.len() <= 1 {
                    return Err(Error::InvalidArgument(
                        "a dependent exceeds the 1 MiB wire limit".into(),
                    ));
                }
                // Cursors advance past whole dependents, never individual events.
                impact.items.truncate(impact.items.len() / 2);
                impact.next_after = impact.items.last().map(|item| item.id.clone());
                impact.truncated = true;
            }
            Ok(response)
        }
    }
}

// Both collision recovery and read-only lookups must prove ownership before
// returning an ID that a hook could use for links or supersession.
async fn owned_fold<P: EmbeddingProvider>(
    engine: &MemoryEngine<StoreHandle, P>,
    provenance: &rb_engine::Provenance,
    id: rb_types::MemoryId,
) -> Result<Option<rb_types::MemoryId>> {
    Ok(engine
        .peek(id)
        .await?
        .filter(|n| {
            n.origin_channel == Some(rb_types::WriteChannel::Hook)
                && n.session_id.is_some()
                && n.session_id == provenance.session_id
                && n.origin_agent == provenance.origin_agent
                && n.choice_key.is_none()
                && !n.human_curated
                && n.tags.iter().any(|t| t == "session-summary")
        })
        .map(|n| n.id))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch<P>(
    engine: &MemoryEngine<StoreHandle, P>,
    job_store: &StoreHandle,
    jobs_config: &JobsConfig,
    retention_policy: Option<&rb_types::RetentionPolicy>,
    provenance: &rb_engine::Provenance,
    recall_counters: &RecallChannelCounters,
    namespace: &rb_types::Namespace,
    enrichment_active: bool,
    peer: PeerIdentity,
    req: Request,
) -> Response
where
    P: EmbeddingProvider,
{
    // Scope comes from the handshake; only the verified peer identifies the user.
    if is_admin_op(&req) && !peer.is_admin() {
        return error_to_response(Error::PermissionDenied(
            "this is an admin operation: it requires a kernel-verified peer \
             uid matching the daemon's user"
                .to_string(),
        ));
    }
    match req {
        Request::FoldReceipt { request_id } => {
            use rb_engine::MemoryBackend;
            if !matches!(namespace, rb_types::Namespace::Project(_))
                || provenance.channel != Some(rb_types::WriteChannel::Hook)
                || provenance.session_id.as_deref().is_none_or(|s| s.trim().is_empty())
                || provenance.origin_agent.as_deref().is_none_or(|s| s.trim().is_empty())
            {
                return error_to_response(Error::PermissionDenied("project hook identity required".into()));
            }
            if let Err(e) = rb_types::validate_request_id(&request_id) {
                return error_to_response(e);
            }
            match job_store.request_record(namespace.clone(), request_id).await {
                Ok(Some(record)) => owned_fold(engine, provenance, record.memory_id).await
                    .map(|id| Response::FoldReceipt { id }).unwrap_or_else(error_to_response),
                Ok(None) => Response::FoldReceipt { id: None },
                Err(e) => error_to_response(e),
            }
        }
        Request::ProjectReadiness => {
            if !matches!(namespace, rb_types::Namespace::Project(_)) {
                return error_to_response(Error::InvalidArgument("project namespace required".into()));
            }
            Response::ProjectReadiness {
                readiness: job_store.project_readiness(namespace, engine.embedder().model_id(), engine.embedder().dim(), enrichment_active).await,
            }
        }
        Request::Decision(decision) => {
            dispatch_decision(engine, job_store, provenance, namespace, decision)
                .await
                .unwrap_or_else(error_to_response)
        }
        Request::Ping => Response::Pong {
            contract_version: CONTRACT_VERSION,
            // Status path (W1.0): surface the daemon-lifetime per-channel
            // recall hit-contribution totals.
            recall_channels: Some(recall_counters.snapshot()),
        },
        Request::Remember {
            legacy_unknown,
            content,
            context,
            memory_type,
            importance,
            keywords,
            tags,
            related_files,
            confidence,
            supersedes,
            anchors,
            evidence,
            human_curated,
            allow_curated_supersede,
            request_id,
            choice_key,
        } => {
            // Idempotent writes (openspec `idempotent-writes`): validate the
            // id and digest every caller-supplied field BEFORE anything is
            // moved, so a repeat can be told apart from a reuse with
            // different arguments. The digest covers the wire request with
            // the id itself removed.
            let request_key = match request_id {
                None => None,
                Some(request_id) => {
                    let canonical_choice = match choice_key
                        .as_deref()
                        .map(rb_types::normalize_choice_key)
                        .transpose()
                    {
                        Ok(key) => key,
                        Err(e) => return error_to_response(e),
                    };
                    let args = Request::Remember {
                        legacy_unknown,
                        content: content.clone(),
                        context: context.clone(),
                        memory_type,
                        importance,
                        keywords: keywords.clone(),
                        tags: tags.clone(),
                        related_files: related_files.clone(),
                        confidence,
                        supersedes: supersedes.clone(),
                        anchors: anchors.clone(),
                        evidence: evidence.clone(),
                        human_curated,
                        allow_curated_supersede,
                        request_id: None,
                        choice_key: canonical_choice,
                    };
                    let canonical = match serde_json::to_vec(&args) {
                        Ok(bytes) => bytes,
                        Err(e) => return error_to_response(Error::Serialization(e.to_string())),
                    };
                    match rb_types::RequestKey::new(request_id, &canonical) {
                        Ok(key) => Some(key),
                        Err(e) => return error_to_response(e),
                    }
                }
            };
            // Trust-class ladder (Vikunja #63): NO caller states a class on
            // the wire — only evidence. The daemon derives the class
            // server-side against the kernel-verified channel; an
            // unsubstantiatable claim is a hard rejection (no self-promotion).
            let trust_class = match rb_types::derive_trust_class(
                provenance.origin_source.as_deref(),
                evidence.as_ref(),
                anchors
                    .iter()
                    .any(|a| a.kind == rb_types::AnchorKind::Commit),
            ) {
                Ok(class) => class,
                Err(e) => return error_to_response(e),
            };
            let input = RememberInput {
                legacy_unknown: legacy_unknown.unwrap_or(false),
                content,
                context,
                memory_type,
                importance,
                keywords,
                tags,
                related_files,
                human_curated: human_curated.unwrap_or(false),
                confidence,
                provenance: provenance.clone(),
                anchors,
                trust_class: Some(trust_class),
                choice_key,
            };
            let allow_curated_supersede = allow_curated_supersede.unwrap_or(false);
            if allow_curated_supersede && supersedes.is_none() {
                return error_to_response(Error::InvalidArgument(
                    "curated supersede intent requires a superseded memory id".into(),
                ));
            }
            if provenance.origin_source.as_deref() == Some("hook")
                && (human_curated.unwrap_or(false) || allow_curated_supersede)
            {
                return error_to_response(Error::InvalidArgument(
                    "automatic hook writes cannot set human-curation intent".into(),
                ));
            }
            let recovering_fold = provenance.channel == Some(rb_types::WriteChannel::Hook)
                && input.tags.iter().any(|tag| tag == "session-summary");
            let remembered = match (request_key, supersedes) {
                (Some(key), supersedes) => {
                    engine
                        .remember_keyed(
                            input,
                            supersedes.map(|old| (old, allow_curated_supersede)),
                            key,
                        )
                        .await
                }
                (None, Some(old)) => engine
                    .remember_superseding(input, old, allow_curated_supersede)
                    .await
                    .map(|id| (id, false)),
                (None, None) => engine.remember(input).await.map(|id| (id, false)),
            };
            match remembered {
                Ok((id, replay)) => Response::Remembered { id, replay },
                // The hook uses a collision ID for links and its next supersede.
                // A shared ledger ID alone cannot establish summary ownership.
                Err(Error::RequestIdReused {request_id, memory_id:Some(id)}) if recovering_fold => {
                    let memory_id = match owned_fold(engine, provenance, id).await {
                        Ok(owned) => owned,
                        Err(e) => return error_to_response(e),
                    };
                    error_to_response(Error::RequestIdReused {request_id, memory_id})
                }
                Err(e) => error_to_response(e),
            }
        }
        Request::Recall {
            query,
            memory_type,
            tags,
            limit,
            filter,
        } => match engine
            .recall_with_status(
                &query,
                limit.min(MAX_LIMIT),
                // One effective filter: the legacy wire slots (type/tags) fold
                // into the additive unified filter (PRD 2026-07-02 parity), so
                // old and new clients hit the same engine path.
                &filter.fold_recall_legacy(memory_type, tags),
            )
            .await
        {
            Ok(outcome) => {
                // Per-channel hit-contribution counters (W1.0): four relaxed
                // atomic adds per served recall — never a failure path.
                recall_counters.record(&outcome.results);
                // `degraded` (W1.6d): an embedder outage downgraded this
                // recall to keyword+graph; the flag rides the wire so clients
                // can warn instead of silently serving vector-blind results.
                Response::Recalled {
                    results: outcome.results,
                    degraded: outcome.degraded,
                    abstained: outcome.abstained,
                    snapshot: outcome.snapshot,
                }
            }
            Err(e) => error_to_response(e),
        },
        // Anchor drift (openspec `anchor-drift`): clients hash and verify;
        // the daemon only lists hashed anchors and stores what is reported.
        // Both are scoped to the connection namespace.
        Request::HashedAnchors {
            limit,
            offset,
            memory_ids,
        } => {
            let limit = limit.min(MAX_HASHED_ANCHORS);
            let filtered = !memory_ids.is_empty();
            // Probe one extra row: filtered callers need a complete answer or an error.
            let fetch = limit + usize::from(filtered);
            job_store
                .hashed_anchors(namespace.clone(), fetch, offset, memory_ids)
                .await
                .and_then(|anchors| bounded_hashed_anchor_response(anchors, limit, filtered))
                .unwrap_or_else(error_to_response)
        }
        Request::ReportAnchorObservations {
            observations,
            state,
        } => {
            if observations.len() > rb_types::ANCHOR_OBSERVATION_BATCH_MAX {
                return error_to_response(Error::InvalidArgument(format!(
                    "at most {} anchor observations per report",
                    rb_types::ANCHOR_OBSERVATION_BATCH_MAX
                )));
            }
            match job_store
                .record_anchor_observations(namespace.clone(), observations, state)
                .await
            {
                Ok(recorded) => Response::AnchorObservationsRecorded { recorded },
                Err(error) => error_to_response(error),
            }
        }
        Request::HasHistoricalDuplicate { content } => {
            match job_store
                .has_historical_duplicate(namespace.clone(), content)
                .await
            {
                Ok(found) => Response::HistoricalDuplicate { found },
                Err(error) => error_to_response(error),
            }
        }
        Request::Get { id } => match engine.get(id).await {
            Ok(memory) => Response::Got { memory },
            Err(e) => error_to_response(e),
        },
        Request::List {
            min_importance,
            limit,
            filter,
        } if filter.as_of.is_some() => match engine
            // Point-in-time page (Vikunja #102): the same MAX_LIMIT clamp,
            // plus the truncation envelope so an audit never looks complete
            // when it is not.
            .list_as_of(
                &filter.fold_list_legacy(min_importance),
                limit.min(MAX_LIMIT),
            )
            .await
        {
            Ok((memories, page)) => Response::ListedAsOf {
                memories,
                as_of: page,
            },
            Err(e) => error_to_response(e),
        },
        Request::List {
            min_importance,
            limit,
            filter,
        } => {
            let filter = filter.fold_list_legacy(min_importance);
            match engine.list(&filter, limit.min(MAX_LIMIT)).await {
                Ok(memories) if filter.choices_only => {
                    bounded_choice_page(memories).unwrap_or_else(error_to_response)
                }
                Ok(memories) => Response::Listed { memories },
                Err(e) => error_to_response(e),
            }
        }
        Request::Graph { id, depth } => match engine.graph(id, depth.min(MAX_DEPTH)).await {
            Ok(memories) => Response::GraphResult { memories },
            Err(e) => error_to_response(e),
        },
        Request::Update { updates, .. }
            if provenance.origin_source.as_deref() == Some("hook")
                && updates.human_curated.is_some() =>
        {
            error_to_response(Error::InvalidArgument(
                "automatic hook writes cannot set human-curation intent".into(),
            ))
        }
        Request::Update { id, updates } => match engine.update(id, updates).await {
            Ok(()) => Response::Updated,
            Err(e) => error_to_response(e),
        },
        Request::Delete { id } if provenance.origin_source.as_deref() == Some("hook") => {
            match job_store.guarded_archive(namespace.clone(), id, true).await {
                Ok(true) => Response::Deleted,
                Ok(false) => error_to_response(Error::StalePlan(
                    "automatic archive refused: target is missing, resolved, keyed, or human-curated"
                        .into(),
                )),
                Err(e) => error_to_response(e),
            }
        }
        Request::Delete { id } => match engine.delete(id).await {
            Ok(()) => Response::Deleted,
            Err(e) => error_to_response(e),
        },
        Request::Context => match engine.context().await {
            Ok(context) => Response::ContextResult { context },
            Err(e) => error_to_response(e),
        },
        // Subscribe is handled by the streaming branch in `handle_connection`
        // before `dispatch` is called; reaching here is a protocol misuse.
        Request::Subscribe { .. } => error_to_response(Error::InvalidArgument(
            "Subscribe is a streaming op, not a single request".to_string(),
        )),
        Request::RunJob { job } => {
            match jobs::run_once(job, job_store, jobs_config, retention_policy).await {
                Ok(summary) => Response::JobRan {
                    scanned: summary.scanned,
                    changed: summary.changed,
                    skipped: summary.skipped,
                },
                Err(e) => error_to_response(e),
            }
        }
        Request::Reembed { limit } => {
            // Bounded, idempotent re-embed batch (P5 Feature A). Cross-namespace
            // maintenance driven through the engine (it owns the embedder); the
            // vector UPDATE goes through the single writer. `None` uses the
            // daemon batch default.
            let batch = limit
                .unwrap_or(REEMBED_DEFAULT_LIMIT)
                .min(REEMBED_MAX_LIMIT);
            match engine.reembed(batch).await {
                Ok((scanned, changed, skipped)) => Response::JobRan {
                    scanned,
                    changed,
                    skipped,
                },
                Err(e) => error_to_response(e),
            }
        }
        Request::Link {
            from,
            to,
            link_type,
            reason,
        } => match engine.link(from, to, link_type, reason).await {
            Ok(()) => Response::Linked,
            Err(e) => error_to_response(e),
        },
        // Namespace-scoped usefulness signal (W3.7): the engine verifies the
        // memory lives in this connection's namespace; `provenance` supplies the
        // giver (`origin_user`) recorded for the W5c per-author rollup.
        Request::Feedback { id, kind } => match engine.feedback(id, kind, provenance).await {
            Ok(confidence) => Response::FeedbackRecorded { confidence },
            Err(e) => error_to_response(e),
        },
        // Namespace-scoped read-only observability aggregate (doctor/stats
        // PRD). Runs entirely on the read pool — zero writer ops (W1.8). The
        // window is clamped server-side (never trusted raw); the re-embed
        // backlog compares against the LIVE provider identity and the current
        // input composition, mirroring the reembed scan.
        Request::Stats { window_days } => {
            let provider_model = engine.embedder().model_id();
            let window = window_days
                .unwrap_or(STATS_DEFAULT_WINDOW_DAYS)
                .clamp(1, STATS_MAX_WINDOW_DAYS);
            match job_store
                .namespace_stats(
                    namespace.clone(),
                    window,
                    provider_model.to_string(),
                    rb_engine::EMBEDDING_INPUT_VERSION.to_string(),
                    STATS_TOP_RECALLED_LIMIT,
                    // RET-4: eligible-forgetting gauge under the daemon's
                    // resolved [retention] policy (None when unconfigured).
                    retention_policy.cloned(),
                )
                .await
            {
                Ok(stats) => Response::Stats {
                    stats,
                    provider_model: provider_model.to_string(),
                    writer_alive: job_store.writer_alive(),
                },
                Err(e) => error_to_response(e),
            }
        }
        // Retention/forget pass (retention PRD RET-2), namespace-scoped by
        // the handshake. Hard-EXECUTE was peer-gated above (is_admin_op);
        // everything below holds for any peer. The wire policy is validated
        // fail-closed FIRST — never trust a client-supplied policy — and the
        // execute path additionally requires enabled=true here (the store
        // refuses a disabled sweep too: defense in depth for off-by-default).
        Request::Forget {
            policy,
            mode,
            dry_run,
        } => {
            if let Err(e) = policy.validate() {
                return error_to_response(e);
            }
            if dry_run {
                match job_store
                    .retention_plan(namespace.clone(), policy, mode)
                    .await
                {
                    Ok(plan) => Response::ForgetPlanned { plan },
                    Err(e) => error_to_response(e),
                }
            } else if !policy.enabled {
                error_to_response(Error::InvalidArgument(
                    "retention is not enabled (retention.enabled = false): refusing to \
                     mutate; use a dry-run to preview, or enable it in [retention]"
                        .to_string(),
                ))
            } else {
                match job_store
                    .retention_sweep(namespace.clone(), policy, mode)
                    .await
                {
                    Ok(outcome) => Response::ForgetDone { outcome },
                    Err(e) => error_to_response(e),
                }
            }
        }
        // Namespace-scoped read-only decision-history timeline (PRD
        // 2026-07-02). Runs entirely on the read pool — zero writer ops
        // (W1.8). The depth is clamped server-side (never trusted raw) and
        // the chain/edge lists are capped; namespace purity (both chain hops
        // and edge endpoints) is enforced inside the store query.
        Request::History { id, depth } => {
            let depth = depth
                .unwrap_or(HISTORY_MAX_DEPTH)
                .clamp(1, HISTORY_MAX_DEPTH);
            match job_store
                .memory_history(
                    namespace.clone(),
                    id,
                    depth,
                    HISTORY_CHAIN_LIMIT,
                    HISTORY_EDGE_LIMIT,
                )
                .await
            {
                Ok(history) => bounded_history_response(history).unwrap_or_else(error_to_response),
                Err(e) => error_to_response(e),
            }
        }
        // Guided review (PRD 2026-07-02), namespace-scoped by the handshake.
        // Dry-run generates the queue on the read pool (zero writer ops) and,
        // when a policy is named, derives the per-item plan through the pure
        // `ReviewPolicy::plan_action` — the SAME mapping the apply pass
        // executes, so preview and mutation cannot diverge (REV-3). Execute
        // requires an explicit policy (never auto-resolve without consent).
        // The knobs are clamped server-side: a wire threshold can never drop
        // below the conservative floor (false-positive merge risk).
        Request::Review {
            policy,
            dry_run,
            since,
            limit,
            threshold,
        } => {
            let params = rb_store::ReviewQueueParams {
                // A policy request lists and works on the queue without the
                // evidence items (anchor drift, retired dependencies): no
                // policy acts on them, and letting them take queue slots
                // would starve the pass of its own.
                evidence_items: policy.is_none(),
                threshold: match threshold {
                    Some(t) if t.is_finite() => t.clamp(rb_types::REVIEW_MIN_THRESHOLD, 1.0),
                    _ => rb_types::REVIEW_DEFAULT_THRESHOLD,
                },
                limit: limit
                    .unwrap_or(rb_types::REVIEW_DEFAULT_LIMIT)
                    .clamp(1, rb_types::REVIEW_MAX_LIMIT) as usize,
                since,
            };
            if dry_run {
                match job_store.review_plan(namespace.clone(), params).await {
                    Ok(plan) => match prepare_review_plan(plan, policy) {
                        Ok(plan) => Response::ReviewPlanned { plan },
                        Err(e) => error_to_response(e),
                    },
                    Err(e) => error_to_response(e),
                }
            } else {
                let Some(policy) = policy else {
                    return error_to_response(Error::InvalidArgument(
                        "review execute requires an explicit policy (REV-3: never \
                         auto-resolve without consent); name one or use the dry-run \
                         preview"
                            .to_string(),
                    ));
                };
                match run_review_sweep(engine, job_store, provenance, namespace, policy, params)
                    .await
                {
                    Ok(outcome) => Response::ReviewDone { outcome },
                    Err(e) => error_to_response(e),
                }
            }
        }
        // One per-item resolution (REV-2 interactive mode). Validation is
        // fail-closed at this boundary: the action shape against the item
        // reason and member ids, the resolve-time relationship revalidation
        // (PR #63 TOCTOU fix), then every member resolved through the
        // namespace-scoped engine (a foreign or missing id is NotFound
        // before any write). The merge-revalidation threshold is clamped
        // exactly like Review's.
        Request::Resolve {
            reason,
            ids,
            action,
            threshold,
            reviewed_seq,
        } => {
            let threshold = match threshold {
                Some(t) if t.is_finite() => t.clamp(rb_types::REVIEW_MIN_THRESHOLD, 1.0),
                _ => rb_types::REVIEW_DEFAULT_THRESHOLD,
            };
            match apply_review_action(
                engine,
                job_store,
                provenance,
                namespace,
                reason,
                &ids,
                &action,
                threshold,
                true,
                reviewed_seq,
            )
            .await
            {
                Ok(resolution) => Response::Resolved { resolution },
                Err(e) => error_to_response(e),
            }
        }
        // Database-wide checkpoint; no policy lookup, sweep or event.
        Request::RetryCleanup => {
            let (wal_checkpoint, wal_checkpoint_error) = match job_store.retry_cleanup().await {
                Ok(row) => (Some(row), None),
                Err(_) => (None, Some("WAL checkpoint unavailable".into())),
            };
            Response::CleanupRetried {
                wal_checkpoint,
                wal_checkpoint_error,
            }
        }
        Request::Scrub => match job_store.scrub().await {
            Ok(outcome) => Response::Scrubbed {
                scanned: outcome.scanned,
                redacted: outcome.redacted,
                reembed_pending: outcome.reembed_pending,
                wal_checkpoint: outcome.wal_checkpoint,
                wal_checkpoint_error: outcome.wal_checkpoint_error,
            },
            Err(e) => error_to_response(e),
        },
        Request::NamespaceRename { old, new, merge } => {
            // One-time admin op (W0.3 carryover), cross-namespace by nature
            // like RunJob/Reembed (peer-gated above, W2.6). Both
            // namespaces are round-trip validated before the writer sees them
            // so a malformed encoding can never land in the namespace column.
            match validate_namespace(old).and_then(|o| Ok((o, validate_namespace(new)?))) {
                Ok((old, new)) => match job_store.rename_namespace(old, new, merge).await {
                    Ok(outcome) => Response::NamespaceRenamed {
                        moved: outcome.memories,
                        vectors: outcome.vectors,
                    },
                    Err(e) => error_to_response(e),
                },
                Err(e) => error_to_response(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use rb_types::Namespace;

    #[tokio::test]
    async fn project_readiness_unverified_and_foreign_peers_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = StoreHandle::start(dir.path().join("peer.db"), 8, 1).unwrap();
        let ns = Namespace::Project("peer".into());
        let engine = MemoryEngine::new(
            store.clone(),
            rb_embed::DeterministicProvider::new(8),
            ns.clone(),
        );
        for uid in [None, Some(process_euid().wrapping_add(1))] {
            let response = dispatch(
                &engine,
                &store,
                &JobsConfig::default(),
                None,
                &rb_engine::Provenance::default(),
                &RecallChannelCounters::default(),
                &ns,
                false,
                PeerIdentity { uid },
                Request::ProjectReadiness,
            )
            .await;
            assert!(matches!(response,Response::Error {kind,..} if kind=="permission_denied"));
        }
        assert_eq!(store.read_pool_metrics().acquired, 0);
        assert_eq!(store.writer_ops_count(), 0);
        store.shutdown().await;
    }

    #[tokio::test]
    async fn project_readiness_same_user_uds_observes_admission_without_inference_or_writes() {
        use std::os::unix::fs::MetadataExt;
        struct NoInference;
        #[async_trait::async_trait]
        impl EmbeddingProvider for NoInference {
            fn dim(&self) -> usize {
                8
            }
            fn model_id(&self) -> &str {
                "never-embed"
            }
            async fn embed(&self, _: &[String], _: rb_embed::EmbedKind) -> Result<Vec<Vec<f32>>> {
                unreachable!("readiness must not embed")
            }
        }
        #[async_trait::async_trait]
        impl Enricher for NoInference {
            async fn enrich(&self, _: &str, _: Option<&str>) -> Result<rb_engine::Enrichment> {
                unreachable!("readiness must not enrich")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("peer.db");
        let admission = DatabaseGuard::acquire_in(&db, dir.path()).unwrap();
        let md = db.metadata().unwrap();
        let store = StoreHandle::start_with_model_admission(
            db.clone(),
            8,
            "never-embed".into(),
            1,
            Arc::new(admission),
        )
        .unwrap();
        let (server, client) = UnixStream::pair().unwrap();
        let serve = tokio::spawn(handle_connection(
            server,
            store.clone(),
            SharedEmbedder::new(NoInference),
            Some(Arc::new(NoInference)),
            JobsConfig::default(),
            None,
            DEFAULT_REQUEST_IDLE_TIMEOUT,
            Arc::new(RecallChannelCounters::default()),
            rb_engine::FusionMode::Linear,
            None,
            rb_types::WriteGateConfig::default(),
        ));
        let mut client =
            rb_proto::Client::handshake(client, Namespace::Project("global".into()), None)
                .await
                .unwrap();
        assert!(client.supports_project_readiness());
        let before = store.read_pool_metrics();
        let report = client.project_readiness().await.unwrap();
        assert_eq!(report.namespace, "project:global");
        assert_eq!(report.db_path, db.canonicalize().unwrap().to_str().unwrap());
        assert_eq!(report.db_file_identity, Some((md.dev(), md.ino())));
        assert_eq!(report.site_matches, Some(true));
        assert!(report.writer_alive && report.enrichment_active);
        assert_eq!(report.model, "never-embed");
        assert_eq!(report.dimension, 8);
        assert_eq!(report.db_model.as_deref(), Some("never-embed"));
        assert_eq!(report.db_dimension, Some(8));
        assert_eq!(report.input_version, crate::EMBEDDING_INPUT_VERSION);
        assert_eq!(report.coverage.unwrap().live, 0);
        assert_eq!(store.writer_ops_count(), 0);
        assert_eq!(store.read_pool_metrics(), before);
        assert_eq!(store.read_pool_len_for_test().await, 1);
        client.stats(None).await.unwrap();
        assert_eq!(store.read_pool_metrics().acquired, before.acquired + 1);
        store.kill_writer_for_test().await;
        timeout(std::time::Duration::from_secs(1), store.writer_died())
            .await
            .unwrap();
        assert!(!client.project_readiness().await.unwrap().writer_alive);
        drop(client);
        serve.await.unwrap().unwrap();
        store.shutdown().await;
    }

    #[tokio::test]
    async fn decision_dispatch_requires_both_principal_and_surface_and_obeys_policy() {
        use rb_types::{Decision, DecisionWrite};
        let dir = tempfile::tempdir().unwrap();
        let store = StoreHandle::start(dir.path().join("db"), 8, 1).unwrap();
        let ns = Namespace::Project("decisions".into());
        let mut gate = rb_types::WriteGateConfig::default();
        gate.namespaces.push((
            ns.clone(),
            rb_types::WriteGatePolicy {
                max_content_bytes: 2,
                ..Default::default()
            },
        ));
        let engine = MemoryEngine::new(
            store.clone(),
            rb_embed::DeterministicProvider::new(8),
            ns.clone(),
        )
        .with_write_gate(gate);
        let mut file = rb_types::MemoryAnchor::parse_file_spec("never-open.rs").unwrap();
        file.file_hash = Some("a".repeat(64));
        let write = Decision::Write(DecisionWrite {
            choice_key: "Database".into(),
            content: "private claim".into(),
            rationale: "private rationale".into(),
            file,
            request_id: "unit.1".into(),
            supersedes: None,
        });
        let me = Some(process_euid());
        for (uid, source) in [
            (None, "cli"),
            (Some(process_euid().wrapping_add(1)), "mcp"),
            (me, "hook"),
            (me, "unknown"),
            (me, "http"),
            (me, "mcp"),
        ] {
            let provenance = rb_engine::Provenance {
                origin_source: Some(source.into()),
                channel: uds_write_channel(Some(source)),
                ..Default::default()
            };
            for op in [
                write.clone(),
                Decision::Get {
                    choice_key: "db".into(),
                },
                Decision::Impact {
                    source_id: rb_types::MemoryId::new(),
                    after: None,
                    limit: 50,
                },
            ] {
                let is_write = matches!(op, Decision::Write(_));
                let response = dispatch(
                    &engine,
                    &store,
                    &JobsConfig::default(),
                    None,
                    &provenance,
                    &RecallChannelCounters::default(),
                    &ns,
                    false,
                    PeerIdentity { uid },
                    Request::Decision(op),
                )
                .await;
                if uid == me && source == "mcp" {
                    if is_write {
                        assert!(
                            matches!(response,Response::Error {kind,message} if kind=="invalid_argument" && message.contains("write-gate:") && !message.contains("private"))
                        );
                    } else {
                        assert!(matches!(
                            response,
                            Response::DecisionCurrent { .. } | Response::DecisionImpact { .. }
                        ));
                    }
                } else {
                    assert!(
                        matches!(response,Response::Error {kind,..} if kind=="permission_denied")
                    );
                }
            }
        }
        assert_eq!(store.writer_ops_count(), 0);
        store.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn decision_wire_preserves_evidence_and_fails_closed_on_reader_and_frame_errors() {
        use rb_types::{Decision, DecisionStatus, DecisionWrite};
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let db = dir.path().join("db");
        let socket = dir.path().join("sock");
        let daemon = Daemon::bind(
            DaemonConfig {
                socket_path: socket.clone(),
                db_path: db.clone(),
                read_pool_size: 1,
                jobs_config: JobsConfig::default(),
                request_idle_timeout: None,
                enrich: None,
                fusion_mode: rb_engine::FusionMode::Linear,
                abstain_threshold: None,
                write_gate: rb_types::WriteGateConfig::default(),
                retention_policy: None,
                http: None,
            },
            crate::SharedEmbedder::new(rb_embed::DeterministicProvider::new(8)),
        )
        .await
        .unwrap();
        let store = daemon.store.clone();
        let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
        let run = tokio::spawn(daemon.run(async {
            let _ = shutdown.await;
        }));
        let mut client = rb_proto::Client::connect_with_identity(
            &socket,
            Namespace::Global,
            Some(rb_proto::ClientIdentity {
                source: Some("mcp".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let mut write = DecisionWrite {
            choice_key: "DB primary".into(),
            content: "SQLite".into(),
            rationale: "single machine".into(),
            file: rb_types::MemoryAnchor::parse_file_spec("not-on-server.rs:4").unwrap(),
            request_id: "r-1".into(),
            supersedes: None,
        };
        write.file.file_hash = Some("a".repeat(64));
        let bad = client
            .request(Request::Decision(Decision::Write(write.clone())))
            .await
            .unwrap();
        assert!(matches!(bad,Response::Error {kind,..} if kind=="invalid_argument"));
        write.file.range_hash = Some("b".repeat(64));
        let stored = client
            .request(Request::Decision(Decision::Write(write.clone())))
            .await
            .unwrap();
        let Response::Remembered { id, replay: false } = stored else {
            unreachable!("{stored:?}")
        };
        let before = store.writer_ops_count();
        let lookup = Request::Decision(Decision::Get {
            choice_key: "db_primary".into(),
        });
        let Response::DecisionCurrent { current } = client.request(lookup.clone()).await.unwrap()
        else {
            unreachable!()
        };
        assert_eq!(current.status, DecisionStatus::Available);
        let holder = current.holder.unwrap();
        assert_eq!(holder.id, id);
        assert_eq!(holder.origin_channel, Some(rb_types::WriteChannel::Mcp));
        assert_eq!(holder.origin_agent, None);
        assert_eq!(holder.session_id, None);
        assert_eq!(holder.trust_class, rb_types::TrustClass::AgentAttested);
        assert!(!holder.human_curated);
        let history = client.history(id.clone(), None).await.unwrap();
        let evidence = history.chain[0].evidence.as_ref().unwrap();
        assert_eq!(evidence.context, "single machine");
        assert_eq!(evidence.anchors, [write.file]);
        assert_eq!(
            evidence.source_status,
            rb_types::HistorySourceStatus::RecordedUnverified
        );
        let impact = Request::Decision(Decision::Impact {
            source_id: id.clone(),
            after: None,
            limit: 1,
        });
        let Response::DecisionImpact { impact } = client.request(impact).await.unwrap() else {
            unreachable!()
        };
        assert!(impact.items.is_empty() && !impact.truncated && impact.next_after.is_none());
        assert_eq!(store.writer_ops_count(), before);
        assert_eq!(store.pending_access_len_for_test().await, 0);
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute(
            "UPDATE memories SET context=?1 WHERE memory_id=?2",
            rusqlite::params!["x".repeat(rb_proto::MAX_FRAME_BYTES), id.to_string()],
        )
        .unwrap();
        let too_large = client.request(lookup.clone()).await.unwrap();
        assert!(
            matches!(too_large,Response::Error{kind,message} if kind=="invalid_argument" && message.contains("1 MiB"))
        );
        conn.execute_batch("UPDATE memories SET context='small'; DROP TABLE anchor_observations")
            .unwrap();
        let failed = client.request(lookup).await.unwrap();
        assert!(
            matches!(failed,Response::Error{kind,message} if kind=="storage" && message=="internal error")
        );
        client.ping().await.unwrap();
        drop(conn);
        drop(client);
        let _ = stop.send(());
        run.await.unwrap().unwrap();
    }

    // Maintenance and explicit decision operations require same-UID admission.
    #[test]
    fn admin_ops_are_runjob_reembed_namespace_rename_and_scrub() {
        assert!(is_admin_op(&Request::RunJob {
            job: rb_types::JobKind::LinkDecay
        }));
        assert!(is_admin_op(&Request::Reembed { limit: None }));
        assert!(is_admin_op(&Request::NamespaceRename {
            old: Namespace::Project("a".into()),
            new: Namespace::Project("b".into()),
            merge: false,
        }));
        // Scrub is the W2.4 cross-namespace admin op; it MUST be gated too.
        assert!(is_admin_op(&Request::Scrub));
        assert!(is_admin_op(&Request::RetryCleanup));
        assert!(is_admin_op(&Request::FoldReceipt {
            request_id: "fold-1".into()
        }));
        for not_admin in [
            Request::Ping,
            Request::Context,
            Request::Subscribe { since: None },
            Request::Recall {
                query: "q".into(),
                memory_type: None,
                tags: vec![],
                limit: 1,
                filter: rb_types::RecallFilter::default(),
            },
            // Stats is namespace-scoped by the handshake (read-only, W1.8),
            // like Context — deliberately NOT peer-gated.
            Request::Stats { window_days: None },
            // Forget apply-execute is namespace-scoped and reversible
            // (archive); dry-runs (either mode) are read-only. Only
            // hard-EXECUTE is admin (asserted below).
            Request::Forget {
                policy: rb_types::RetentionPolicy::default(),
                mode: rb_types::ForgetMode::Apply,
                dry_run: false,
            },
            Request::Forget {
                policy: rb_types::RetentionPolicy::default(),
                mode: rb_types::ForgetMode::Hard,
                dry_run: true,
            },
            // History is namespace-scoped and read-only too (PRD 2026-07-02),
            // like Get/Stats — deliberately NOT peer-gated.
            Request::History {
                id: rb_types::MemoryId::new(),
                depth: None,
            },
        ] {
            assert!(!is_admin_op(&not_admin), "{not_admin:?}");
        }
        // Hard-execute purges irreversibly: peer-gated like Scrub.
        assert!(is_admin_op(&Request::Forget {
            policy: rb_types::RetentionPolicy::default(),
            mode: rb_types::ForgetMode::Hard,
            dry_run: false,
        }));
    }

    const DISTINCT_FACT_PAIRS: [(&str, &str); 4] = [
        (
            "For checkout requests that time out, use exponential backoff with jitter, preserve the idempotency key, log each failed attempt, and return the last error after exhausting the retry budget. Retry at most 3 times.",
            "For checkout requests that time out, use exponential backoff with jitter, preserve the idempotency key, log each failed attempt, and return the last error after exhausting the retry budget. Retry at most 5 times.",
        ),
        (
            "For checkout requests that time out, preserve the idempotency key, log the timeout with its request identifier, and return the last error to the caller once the request budget is exhausted. Enable automatic retries.",
            "For checkout requests that time out, preserve the idempotency key, log the timeout with its request identifier, and return the last error to the caller once the request budget is exhausted. Do not enable automatic retries.",
        ),
        (
            "For checkout requests that time out, preserve the idempotency key, log the timeout with its request identifier, and return the last error to the caller once the request budget is exhausted. With tokio 1.38, use the compatibility retry adapter.",
            "For checkout requests that time out, preserve the idempotency key, log the timeout with its request identifier, and return the last error to the caller once the request budget is exhausted. With tokio 1.39, use the compatibility retry adapter.",
        ),
        (
            "For checkout requests that time out, use exponential backoff with jitter, preserve the idempotency key, log each failed attempt, and return the last error after exhausting the retry budget. Do not retry HTTP 503 gateway errors.",
            "For checkout requests that time out, use exponential backoff with jitter, preserve the idempotency key, log each failed attempt, and return the last error after exhausting the retry budget. Do not retry HTTP 504 gateway errors.",
        ),
    ];

    /// Drive both automatic mutation paths, then recover each distinct fact
    /// through ordinary recall rather than relying on archived get/history.
    async fn assert_automatic_fact_preservation(embedder: SharedEmbedder, vectors: &[Vec<f32>]) {
        use rb_engine::MemoryBackend;
        use rb_types::{MemoryNote, MemoryType, Namespace, RecallFilter, WriteChannel};

        let dir = tempfile::tempdir().unwrap();
        let store =
            StoreHandle::start(dir.path().join("preservation.db"), embedder.dim(), 2).unwrap();
        let mut eager_near_pairs = 0;
        for eager in [false, true] {
            for (index, (left, right)) in DISTINCT_FACT_PAIRS.iter().enumerate() {
                let ns = Namespace::Project(format!("preserve-{eager}-{index}"));
                let foreign_ns = Namespace::Project(format!("foreign-{eager}-{index}"));
                let engine = MemoryEngine::new(store.clone(), embedder.clone(), ns.clone());
                let make_note = |namespace: &Namespace, content: &str, importance| {
                    let mut note = MemoryNote::new(
                        namespace.clone(),
                        content.to_string(),
                        MemoryType::ArchitectureDecision,
                        importance,
                    );
                    note.origin_source = Some("hook".to_string());
                    note.origin_channel = Some(WriteChannel::Hook);
                    note.tags = vec!["hook".to_string(), "confirmed-decision".to_string()];
                    note
                };
                let left_note = make_note(&ns, left, 5);
                let right_note = make_note(&ns, right, 9);
                let decision_twin = make_note(&ns, left, 3);
                let twin_id = decision_twin.id.clone();
                let mut control = make_note(&ns, left, 5);
                control.memory_type = MemoryType::Insight;
                control.tags = vec!["hook".into()];
                let control_id = control.id.clone();
                let mut duplicate = control.clone();
                duplicate.id = rb_types::MemoryId::new();
                duplicate.importance = 3;
                let foreign = make_note(&foreign_ns, left, 10);
                let (left_id, right_id, duplicate_id, foreign_id) = (
                    left_note.id.clone(),
                    right_note.id.clone(),
                    duplicate.id.clone(),
                    foreign.id.clone(),
                );
                for (note, vector) in [
                    (left_note, &vectors[index * 2]),
                    (right_note, &vectors[index * 2 + 1]),
                    (foreign, &vectors[index * 2]),
                    (decision_twin, &vectors[index * 2]),
                    (control, &vectors[index * 2]),
                ] {
                    if eager && note.namespace == ns {
                        store
                            .write_with_receipt(note, Some(vector.clone()), None, None)
                            .await
                            .unwrap();
                    } else {
                        store.write(note, Some(vector.clone())).await.unwrap();
                    }
                }
                let neighbors = store
                    .near_duplicates(ns.clone(), left_id.clone(), 0.0, 10)
                    .await
                    .unwrap();
                let similarity = neighbors
                    .iter()
                    .find(|(id, _)| id == &right_id)
                    .expect("distinct fact must remain indexed")
                    .1;
                println!("preservation pair {index}: cosine={similarity:.6}, eager={eager}");
                assert!(
                    similarity >= 0.95,
                    "non-equivalent facts must actually cross the consolidation cosine gate"
                );
                if eager && similarity >= rb_store::SqliteStore::HOOK_NEAR_DUP_THRESHOLD {
                    eager_near_pairs += 1;
                }
                let vector = Some(vectors[index * 2].clone());
                if eager {
                    store
                        .write_with_receipt(duplicate, vector, None, None)
                        .await
                        .unwrap();
                } else {
                    store.write(duplicate, vector).await.unwrap();
                }
                let config = crate::jobs::ConsolidationConfig {
                    enabled: true,
                    interval_secs: 86_400,
                    similarity_threshold: 0.95,
                    batch_limit: 200,
                };
                let first = crate::jobs::consolidation::run(&store, &config)
                    .await
                    .unwrap();
                assert_eq!(
                    first.changed,
                    u64::from(!eager),
                    "genuine duplicate control"
                );
                let second = crate::jobs::consolidation::run(&store, &config)
                    .await
                    .unwrap();
                assert_eq!(second.changed, 0, "repeat pass must be idempotent");

                let (survivor_id, retired_id) = if eager {
                    (&duplicate_id, &control_id)
                } else {
                    (&control_id, &duplicate_id)
                };
                let retired = store
                    .get(ns.clone(), retired_id.clone())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(retired.superseded_by.as_ref(), Some(survivor_id));
                assert!(retired.archived_at.is_some());
                for (namespace, id, content) in [
                    (&ns, survivor_id, *left),
                    (&ns, &left_id, *left),
                    (&ns, &twin_id, *left),
                    (&ns, &right_id, *right),
                    (&foreign_ns, &foreign_id, *left),
                ] {
                    let note = store
                        .get(namespace.clone(), id.clone())
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(note.content, content);
                    assert!(note.archived_at.is_none() && note.superseded_by.is_none());
                }
                let recalled = engine
                    .recall(left, 10, &RecallFilter::default())
                    .await
                    .unwrap();
                assert!(recalled.iter().any(|r| r.memory.id == *survivor_id));
                assert!(recalled.iter().any(|r| r.memory.id == right_id));
                assert!(recalled.iter().all(|r| r.memory.id != *retired_id));
                assert!(recalled.iter().all(|r| r.memory.namespace == ns));
                if eager {
                    assert!(store
                        .equivalent_duplicates(
                            ns.clone(),
                            survivor_id.clone(),
                            0.97,
                            8,
                            rb_store::DuplicateIntent::Hook
                        )
                        .await
                        .unwrap()
                        .is_empty());
                }
                assert_eq!(
                    crate::jobs::consolidation::run(&store, &config)
                        .await
                        .unwrap()
                        .changed,
                    0,
                    "recall and repeated hook suppression cannot turn neighbors into duplicates"
                );
            }
        }
        assert!(
            eager_near_pairs > 0,
            "exercise non-equivalence above the eager cosine gate"
        );
        store.shutdown().await;
    }

    /// Maximal vector collisions ensure the guard, not low similarity, protects
    /// retry counts, negation, dependency versions and distinct exceptions.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn automatic_collapse_preserves_non_equivalent_facts() {
        let embedder = SharedEmbedder::new(rb_embed::DeterministicProvider::new(8));
        let vectors = vec![vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]; 8];
        assert_automatic_fact_preservation(embedder, &vectors).await;
    }

    /// Local ONNX acceptance: no paid provider and no frozen gate retuning.
    /// Run from a disposable working directory/HOME to isolate the model cache.
    #[cfg(feature = "local")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "loads all-MiniLM-L6-v2; run with an isolated local model cache"]
    async fn semantic_automatic_collapse_preserves_non_equivalent_facts() {
        let embedder =
            SharedEmbedder::new(rb_embed::LocalProvider::load("all-MiniLM-L6-v2").unwrap());
        let texts: Vec<String> = DISTINCT_FACT_PAIRS
            .iter()
            .flat_map(|(left, right)| [left.to_string(), right.to_string()])
            .collect();
        let vectors = embedder
            .embed(&texts, rb_embed::EmbedKind::Document)
            .await
            .unwrap();
        assert_automatic_fact_preservation(embedder, &vectors).await;
    }

    // W2.6: the admin decision is the kernel-verified uid equaling the
    // daemon's euid — unreadable peer creds and foreign uids fail closed.
    #[tokio::test]
    async fn admin_ops_retry_cleanup_refuses_unverified_and_foreign_peers() {
        let dir = tempfile::tempdir().unwrap();
        let store = StoreHandle::start(dir.path().join("peer.db"), 8, 1).unwrap();
        let engine = MemoryEngine::new(
            store.clone(),
            rb_embed::DeterministicProvider::new(8),
            Namespace::Global,
        );
        for uid in [None, Some(process_euid().wrapping_add(1))] {
            let response = dispatch(
                &engine,
                &store,
                &JobsConfig::default(),
                None,
                &rb_engine::Provenance::default(),
                &RecallChannelCounters::default(),
                &Namespace::Global,
                false,
                PeerIdentity { uid },
                Request::RetryCleanup,
            )
            .await;
            assert!(
                matches!(response, Response::Error { kind, .. } if kind == "permission_denied")
            );
        }
        store.shutdown().await;
    }

    #[test]
    fn peer_identity_admin_is_same_euid_and_fails_closed() {
        let me = process_euid();
        assert!(PeerIdentity { uid: Some(me) }.is_admin());
        assert!(!PeerIdentity {
            uid: Some(me.wrapping_add(1))
        }
        .is_admin());
        assert!(!PeerIdentity { uid: None }.is_admin());
    }

    #[test]
    fn database_admission_directory_refuses_missing_or_unsafe_account_home() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-home");
        assert!(prepare_database_admission_directory(&missing).is_err());
        assert!(
            !missing.exists(),
            "an unavailable account home must not be invented"
        );
        assert!(prepare_database_admission_directory(Path::new("relative-home")).is_err());

        let file = dir.path().join("not-a-home");
        fs::write(&file, b"").unwrap();
        assert!(prepare_database_admission_directory(&file).is_err());

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o770)).unwrap();
        let err = prepare_database_admission_directory(dir.path()).unwrap_err();
        assert!(err.to_string().contains("not writable by other users"));
        assert!(!dir.path().join(".rusty-brain-db-admission").exists());
    }

    #[test]
    fn database_admission_directory_refuses_unsafe_entries() {
        use std::os::unix::fs::symlink;

        for kind in ["file", "symlink", "unwritable"] {
            let home = tempfile::tempdir().unwrap();
            let admission = home.path().join(".rusty-brain-db-admission");
            match kind {
                "file" => fs::write(&admission, b"").unwrap(),
                "symlink" => symlink(home.path(), &admission).unwrap(),
                _ => {
                    fs::create_dir(&admission).unwrap();
                    fs::set_permissions(&admission, fs::Permissions::from_mode(0o500)).unwrap();
                }
            }
            let err = prepare_database_admission_directory(home.path()).unwrap_err();
            assert!(
                err.to_string().contains("must be owner-owned and private"),
                "{kind} admission directory must be refused: {err}"
            );
        }
    }

    #[test]
    fn database_admission_environment_does_not_split_live_alias_lock() {
        use std::os::unix::fs::symlink;

        const CHILD_DATABASE: &str = "RB_ADMISSION_TEST_DATABASE";
        const CHILD_DIRECTORY: &str = "RB_ADMISSION_TEST_DIRECTORY";
        if let Some(database) = std::env::var_os(CHILD_DATABASE) {
            let expected = PathBuf::from(std::env::var_os(CHILD_DIRECTORY).unwrap());
            assert_eq!(database_admission_directory().unwrap(), expected);
            let err = DatabaseGuard::acquire(Path::new(&database))
                .err()
                .expect("the parent process holds admission for this inode");
            assert!(err.to_string().contains("already admitted"), "{err}");
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("memory.db");
        let guard = DatabaseGuard::acquire(&database).unwrap();
        let expected = database_admission_directory().unwrap();
        let other_directory = dir.path().join("other-database-directory");
        fs::create_dir(&other_directory).unwrap();
        let hardlink = other_directory.join("hardlink.db");
        let symlink_path = other_directory.join("symlink.db");
        fs::hard_link(&database, &hardlink).unwrap();
        symlink(&database, &symlink_path).unwrap();

        for alias in [hardlink, symlink_path] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "server::tests::database_admission_environment_does_not_split_live_alias_lock",
                    "--nocapture",
                ])
                .env(CHILD_DATABASE, alias)
                .env(CHILD_DIRECTORY, &expected);
            for variable in [
                "HOME",
                "USERPROFILE",
                "XDG_DATA_HOME",
                "XDG_STATE_HOME",
                "XDG_RUNTIME_DIR",
                "TMPDIR",
                "TMP",
                "TEMP",
                "RUSTY_BRAIN_SOCKET",
            ] {
                child.env(variable, dir.path().join(variable));
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "environment-altered launcher bypassed admission:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        drop(guard);
    }

    #[test]
    fn database_admission_sidecar_uses_inode_aliases_and_is_not_replaced() {
        use std::os::unix::fs::{symlink, MetadataExt};

        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("memory.db");
        let hardlink = dir.path().join("memory-hardlink.db");
        let symlink_path = dir.path().join("memory-symlink.db");
        fs::write(&database, b"").unwrap();
        fs::hard_link(&database, &hardlink).unwrap();
        symlink(&database, &symlink_path).unwrap();

        let lock_directory = database_admission_directory().unwrap();
        assert_eq!(
            lock_directory,
            fs::canonicalize(account_home_directory().unwrap())
                .unwrap()
                .join(".rusty-brain-db-admission")
        );
        assert_eq!(
            fs::metadata(&lock_directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let database_metadata = fs::metadata(&database).unwrap();
        let lock_path = database_admission_lock_path(&lock_directory, &database_metadata);
        let guard = DatabaseGuard::acquire(&database).unwrap();
        let sidecar_inode = fs::metadata(&lock_path).unwrap().ino();
        assert_eq!(
            fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        for alias in [&hardlink, &symlink_path] {
            let err = DatabaseGuard::acquire(alias)
                .err()
                .expect("an inode alias must be refused while admission is held");
            assert!(
                err.to_string().contains("already admitted"),
                "inode aliases must share admission: {err}"
            );
        }

        drop(guard);
        assert_eq!(
            fs::metadata(&lock_path).unwrap().ino(),
            sidecar_inode,
            "releasing admission must not unlink/recreate the persistent sidecar"
        );
        let reopened = DatabaseGuard::acquire(&symlink_path).unwrap();
        assert!(reopened.database_existed());
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn active_daemon_blocks_acceptance_from_a_second_socket_on_same_database() {
        use rb_store::{SqliteStore, Store};
        use rb_types::{MemoryNote, MemoryType};

        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("memory.db");
        let ns = Namespace::Project("database-admission".to_string());
        let store = SqliteStore::open_with_model(&database, 8, "deterministic").unwrap();
        let mut note = MemoryNote::new(
            ns.clone(),
            "old provider memory".to_string(),
            MemoryType::Insight,
            5,
        );
        note.embedding_model = "deterministic".to_string();
        note.embedding_input_version = "v2-composite".to_string();
        store.insert_memory(&note, Some(&[0.25f32; 8])).unwrap();
        drop(store);

        let config = |socket_path| DaemonConfig {
            socket_path,
            db_path: database.clone(),
            read_pool_size: 1,
            jobs_config: JobsConfig::default(),
            retention_policy: None,
            request_idle_timeout: None,
            enrich: None,
            fusion_mode: rb_engine::FusionMode::Linear,
            abstain_threshold: None,
            write_gate: rb_types::WriteGateConfig::default(),
            http: None,
        };
        let daemon = Daemon::bind(
            config(dir.path().join("socket-a").join("rb.sock")),
            SharedEmbedder::new(rb_embed::DeterministicProvider::new(8)),
        )
        .await
        .unwrap();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let serving = tokio::spawn(daemon.run(async {
            let _ = shutdown_rx.await;
        }));
        let same_socket = Daemon::bind_accepting_model_change(
            config(dir.path().join("socket-a").join("rb.sock")),
            SharedEmbedder::new(rb_embed::DeterministicProvider::new(4)),
        )
        .await
        .unwrap_err();
        assert!(
            same_socket.to_string().contains("already listening"),
            "the existing socket singleton must refuse before cutover: {same_socket}"
        );
        let helper_error = crate::accept_model_change(&database, 4, "deterministic").unwrap_err();
        assert!(
            helper_error.to_string().contains("already admitted"),
            "standalone acceptance must use the same database lock: {helper_error}"
        );

        let err = Daemon::bind_accepting_model_change(
            config(dir.path().join("socket-b").join("rb.sock")),
            SharedEmbedder::new(rb_embed::DeterministicProvider::new(4)),
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("already admitted"),
            "the second socket must be refused by database admission: {err}"
        );

        let unchanged = SqliteStore::open_with_model(&database, 8, "deterministic").unwrap();
        assert_eq!(
            unchanged.get_memory(&note.id).unwrap().unwrap().content,
            "old provider memory"
        );
        assert_eq!(
            unchanged
                .vector_search(&ns, &[0.25f32; 8], 10)
                .unwrap()
                .len(),
            1,
            "the active daemon's old-provider vector remains intact"
        );
        assert!(matches!(
            SqliteStore::open_with_model(&database, 4, "deterministic"),
            Err(Error::DimensionMismatch { .. })
        ));
        drop(unchanged);

        shutdown_tx.send(()).unwrap();
        serving.await.unwrap().unwrap();
        // Aborted scheduler tasks may still retain storage until cancellation runs.
        let accepted = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match crate::accept_model_change(&database, 4, "deterministic") {
                    Ok(changed) => break Ok(changed),
                    Err(err) if err.to_string().contains("already admitted") => {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    Err(err) => break Err(err),
                }
            }
        })
        .await
        .expect("storage admission must release after daemon teardown")
        .unwrap();
        assert!(accepted);
        let accepted = SqliteStore::open_with_model(&database, 4, "deterministic").unwrap();
        assert!(
            accepted
                .vector_search(&ns, &[0.25f32; 4], 10)
                .unwrap()
                .is_empty(),
            "acceptance becomes available after the serving pool shuts down"
        );
        drop(accepted);
        let stale_provider = Daemon::bind(
            config(dir.path().join("socket-c").join("rb.sock")),
            SharedEmbedder::new(rb_embed::DeterministicProvider::new(8)),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&stale_provider, Error::DimensionMismatch { .. }),
            "a stale old-provider starter must fail after cutover: {stale_provider}"
        );
        let current = SqliteStore::open_with_model(&database, 4, "deterministic").unwrap();
        assert!(
            current
                .vector_search(&ns, &[0.25f32; 4], 10)
                .unwrap()
                .is_empty(),
            "a refused stale starter must not change the new vector index"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropped_daemon_keeps_database_admission_until_writer_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("memory.db");
        let config = DaemonConfig {
            socket_path: dir.path().join("socket").join("rb.sock"),
            db_path: database.clone(),
            read_pool_size: 1,
            jobs_config: JobsConfig::default(),
            retention_policy: None,
            request_idle_timeout: None,
            enrich: None,
            fusion_mode: rb_engine::FusionMode::Linear,
            abstain_threshold: None,
            write_gate: rb_types::WriteGateConfig::default(),
            http: None,
        };
        let daemon = Daemon::bind(
            config,
            SharedEmbedder::new(rb_embed::DeterministicProvider::new(8)),
        )
        .await
        .unwrap();
        let retained_store = daemon.store.clone();
        drop(daemon);

        let err = crate::accept_model_change(&database, 4, "new-model").unwrap_err();
        assert!(
            err.to_string().contains("already admitted"),
            "a writer connection outliving Daemon must retain admission: {err}"
        );
        retained_store.shutdown().await;
        assert!(
            crate::accept_model_change(&database, 4, "new-model").unwrap(),
            "acceptance becomes available after the writer connection closes"
        );
    }

    #[test]
    fn prepare_socket_dir_creates_missing_parent_private() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("missing").join("sock");

        prepare_socket_dir(&socket).unwrap();

        let parent = socket.parent().unwrap();
        let mode = fs::metadata(parent).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn prepare_db_dir_creates_missing_dir_private_and_leaves_existing_alone() {
        let dir = tempfile::tempdir().unwrap();
        let created = dir.path().join("data").join("rusty-brain");
        prepare_db_dir(&created).unwrap();
        let mode = fs::metadata(&created).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "daemon-created db dir must be private");

        // An existing caller-owned dir is accepted untouched (the DB file is
        // still 0600 via rb-store; only daemon-created dirs are tightened).
        let existing = dir.path().join("caller-owned");
        fs::create_dir(&existing).unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o755)).unwrap();
        prepare_db_dir(&existing).unwrap();
        let mode = fs::metadata(&existing).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "daemon must not chmod caller-owned db dirs");
    }

    #[test]
    fn prepare_db_dir_rejects_a_non_directory_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-dir");
        fs::write(&file, b"x").unwrap();
        let err = prepare_db_dir(&file).unwrap_err();
        assert!(
            err.to_string().contains("is not a directory"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn prepare_socket_dir_rejects_public_existing_parent_without_chmod() {
        let dir = tempfile::tempdir().unwrap();
        let socket_dir = dir.path().join("public");
        fs::create_dir(&socket_dir).unwrap();
        fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let socket = socket_dir.join("sock");

        let err = prepare_socket_dir(&socket).unwrap_err();
        assert!(
            err.to_string().contains("must already be private"),
            "unexpected error: {err}"
        );
        let mode = fs::metadata(&socket_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "daemon must not chmod caller-owned dirs");
    }

    #[test]
    fn unset_request_idle_timeout_uses_the_60s_default() {
        // C1: the daemon library takes the timeout from DaemonConfig only
        // (validation/parsing of env + config-file values lives in rb-config);
        // an unset field is the fail-safe 60s default.
        let config = DaemonConfig {
            socket_path: PathBuf::from("/unused/sock"),
            db_path: PathBuf::from("/unused/db"),
            read_pool_size: 1,
            jobs_config: JobsConfig::default(),
            retention_policy: None,
            request_idle_timeout: None,
            enrich: None,
            fusion_mode: rb_engine::FusionMode::Linear,
            abstain_threshold: None,
            write_gate: rb_types::WriteGateConfig::default(),
            http: None,
        };
        assert_eq!(
            config
                .request_idle_timeout
                .unwrap_or(DEFAULT_REQUEST_IDLE_TIMEOUT),
            std::time::Duration::from_secs(60)
        );
    }

    #[test]
    fn validate_namespace_rejects_non_persistable_namespaces() {
        assert!(validate_namespace(Namespace::Global).is_ok());
        assert!(validate_namespace(Namespace::Project("p".to_string())).is_ok());
        assert!(matches!(
            validate_namespace(Namespace::Project(String::new())),
            Err(Error::InvalidNamespace(_))
        ));
        assert!(matches!(
            validate_namespace(Namespace::Session {
                project: "p".to_string(),
                session_id: String::new(),
            }),
            Err(Error::InvalidNamespace(_))
        ));
    }

    #[test]
    fn recall_channel_counters_accumulate_and_snapshot() {
        use rb_types::{ChannelHits, MemoryNote, MemoryType, Namespace, SearchResult};

        let mk = |fts: bool, vector: bool, graph: bool| SearchResult {
            memory: MemoryNote::new(
                Namespace::Project("rb".into()),
                "note".into(),
                MemoryType::Insight,
                5,
            ),
            score: 0.5,
            channels: ChannelHits { fts, vector, graph },
            stale: false,
            stale_reason: None,
            dependency_review: false,
            channel_scores: None,
        };

        let counters = RecallChannelCounters::default();
        assert_eq!(counters.snapshot(), RecallChannelTotals::default());

        // Recall 1: one fts+vector hit, one vector-only hit.
        counters.record(&[mk(true, true, false), mk(false, true, false)]);
        // Recall 2: one graph-only hit. Empty results still count the recall.
        counters.record(&[mk(false, false, true)]);
        counters.record(&[]);

        let snap = counters.snapshot();
        assert_eq!(snap.recalls, 3);
        assert_eq!(snap.fts_hits, 1);
        assert_eq!(snap.vector_hits, 2);
        assert_eq!(snap.graph_hits, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn writer_death_exits_the_accept_loop() {
        // W1.6c / F17: a daemon whose writer thread died must exit `run`
        // instead of zombieing — accepting connections and ponging Ping while
        // every write fails.
        use rb_embed::DeterministicProvider;

        let dir = tempfile::tempdir().unwrap();
        // The socket parent must be private (prepare_socket_dir fail-closed);
        // tempdir permissions are umask-derived, so tighten explicitly.
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let config = DaemonConfig {
            socket_path: dir.path().join("rb.sock"),
            db_path: dir.path().join("rb.db"),
            read_pool_size: 1,
            jobs_config: JobsConfig::default(),
            retention_policy: None,
            request_idle_timeout: None,
            enrich: None,
            fusion_mode: rb_engine::FusionMode::Linear,
            abstain_threshold: None,
            write_gate: rb_types::WriteGateConfig::default(),
            http: None,
        };
        let daemon = Daemon::bind(
            config,
            crate::SharedEmbedder::new(DeterministicProvider::new(8)),
        )
        .await
        .unwrap();
        let store = daemon.store.clone();

        // A shutdown future that never resolves: only the writer-death arm
        // can break the accept loop.
        let run = tokio::spawn(daemon.run(std::future::pending::<()>()));

        store.kill_writer_for_test().await;

        tokio::time::timeout(std::time::Duration::from_secs(10), run)
            .await
            .expect("daemon must exit its accept loop after writer death")
            .expect("run task must not panic")
            .expect("run must return Ok on writer-death shutdown");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stats_over_the_wire_reflects_seeded_feedback_and_issues_zero_writer_ops() {
        // Daemon e2e for the PRD verification clause: a seeded feedback
        // distribution comes back through `Request::Stats`, and serving it
        // enqueues NOTHING on the writer thread (zero writer ops == zero FTS
        // writes; every FTS write rides a writer op).
        use rb_embed::DeterministicProvider;
        use rb_types::FeedbackKind;

        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let config = DaemonConfig {
            socket_path: dir.path().join("rb.sock"),
            db_path: dir.path().join("rb.db"),
            read_pool_size: 2,
            jobs_config: JobsConfig::default(),
            retention_policy: None,
            request_idle_timeout: None,
            enrich: None,
            fusion_mode: rb_engine::FusionMode::Linear,
            abstain_threshold: None,
            write_gate: rb_types::WriteGateConfig::default(),
            http: None,
        };
        let socket = config.socket_path.clone();
        let daemon = Daemon::bind(
            config,
            crate::SharedEmbedder::new(DeterministicProvider::new(8)),
        )
        .await
        .unwrap();
        let store = daemon.store.clone();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let run = tokio::spawn(daemon.run(async {
            let _ = shutdown_rx.await;
        }));

        let ns = Namespace::Project("stats-e2e".to_string());
        let mut client = rb_proto::Client::connect(&socket, ns.clone())
            .await
            .unwrap();
        let mut ids = Vec::new();
        for body in ["alpha decision", "beta pattern", "gamma insight"] {
            let id = client
                .remember(
                    body.to_string(),
                    None,
                    rb_types::MemoryType::Insight,
                    5,
                    vec![],
                    vec![],
                    vec![],
                    None,
                )
                .await
                .unwrap();
            ids.push(id);
        }
        // Seeded distribution: 2 helpful, 1 wrong, 0 stale.
        client
            .feedback(ids[0].clone(), FeedbackKind::Helpful)
            .await
            .unwrap();
        client
            .feedback(ids[1].clone(), FeedbackKind::Helpful)
            .await
            .unwrap();
        client
            .feedback(ids[2].clone(), FeedbackKind::Wrong)
            .await
            .unwrap();

        let ops_before = store.writer_ops_count();
        let (stats, provider_model, writer_alive) = client.stats(Some(14)).await.unwrap();
        assert_eq!(
            store.writer_ops_count(),
            ops_before,
            "the stats path must issue ZERO writer ops (and hence zero FTS writes)"
        );

        assert_eq!(stats.namespace, ns.as_db_string());
        assert_eq!(stats.window_days, 14);
        assert_eq!(stats.live, 3);
        assert_eq!(stats.archived, 0);
        assert_eq!(stats.vectors, 3);
        assert_eq!(stats.feedback.helpful, 2);
        assert_eq!(stats.feedback.wrong, 1);
        assert_eq!(stats.feedback.stale, 0);
        assert_eq!(stats.never_recalled_live, 3, "nothing was recalled");
        assert_eq!(stats.reembed_pending, 0, "stamps match the live provider");
        assert_eq!(stats.db_embedding_model.as_deref(), Some("deterministic"));
        assert_eq!(provider_model, "deterministic");
        assert!(writer_alive);

        // The window is clamped server-side, never trusted raw.
        let (clamped, _, _) = client.stats(Some(100_000)).await.unwrap();
        assert_eq!(
            clamped.window_days, 365,
            "oversized windows clamp to a year"
        );
        let (defaulted, _, _) = client.stats(None).await.unwrap();
        assert_eq!(defaulted.window_days, 30, "absent window uses the default");

        drop(client);
        let _ = shutdown_tx.send(());
        tokio::time::timeout(std::time::Duration::from_secs(10), run)
            .await
            .expect("daemon must shut down")
            .expect("run task must not panic")
            .expect("run must return Ok");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn history_over_the_wire_walks_the_chain_and_issues_zero_writer_ops() {
        // Daemon e2e for the decision-history PRD verification clause: a
        // 3-deep supersede chain (A -> B -> C) plus a contradiction on the
        // head comes back through `Request::History` as the rendered
        // timeline, and serving it enqueues NOTHING on the writer thread.
        use rb_embed::DeterministicProvider;

        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let config = DaemonConfig {
            socket_path: dir.path().join("rb.sock"),
            db_path: dir.path().join("rb.db"),
            read_pool_size: 2,
            jobs_config: JobsConfig::default(),
            request_idle_timeout: None,
            enrich: None,
            fusion_mode: rb_engine::FusionMode::Linear,
            abstain_threshold: None,
            write_gate: rb_types::WriteGateConfig::default(),
            retention_policy: None,
            http: None,
        };
        let socket = config.socket_path.clone();
        let daemon = Daemon::bind(
            config,
            crate::SharedEmbedder::new(DeterministicProvider::new(8)),
        )
        .await
        .unwrap();
        let store = daemon.store.clone();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let run = tokio::spawn(daemon.run(async {
            let _ = shutdown_rx.await;
        }));

        let ns = Namespace::Project("history-e2e".to_string());
        let mut client = rb_proto::Client::connect(&socket, ns.clone())
            .await
            .unwrap();
        let a = client
            .remember(
                "decision v1".to_string(),
                None,
                rb_types::MemoryType::ArchitectureDecision,
                7,
                vec![],
                vec![],
                vec![],
                None,
            )
            .await
            .unwrap();
        // B supersedes A, C supersedes B (the W3.1 update-as-supersede path).
        let b = client
            .remember_superseding(
                "decision v2".to_string(),
                None,
                rb_types::MemoryType::ArchitectureDecision,
                7,
                vec![],
                vec![],
                vec![],
                None,
                a.clone(),
            )
            .await
            .unwrap();
        let c = client
            .remember_superseding(
                "decision v3".to_string(),
                None,
                rb_types::MemoryType::ArchitectureDecision,
                7,
                vec![],
                vec![],
                vec![],
                None,
                b.clone(),
            )
            .await
            .unwrap();
        let rival = client
            .remember(
                "rival claim".to_string(),
                None,
                rb_types::MemoryType::Insight,
                5,
                vec![],
                vec![],
                vec![],
                None,
            )
            .await
            .unwrap();
        client
            .link(
                rival.clone(),
                c.clone(),
                rb_types::LinkType::Contradicts,
                Some("disputes v3".to_string()),
            )
            .await
            .unwrap();

        let ops_before = store.writer_ops_count();
        let history = client.history(c.clone(), None).await.unwrap();
        assert_eq!(
            store.writer_ops_count(),
            ops_before,
            "the history path must issue ZERO writer ops (and hence zero FTS writes)"
        );

        // Acceptance criteria: `history C` lists A -> B -> C with C flagged
        // current and A/B flagged superseded (archived).
        assert_eq!(history.namespace, ns.as_db_string());
        assert_eq!(history.depth, 100, "absent depth uses the safety cap");
        let ids: Vec<String> = history.chain.iter().map(|e| e.id.to_string()).collect();
        assert_eq!(
            ids,
            vec![a.to_string(), b.to_string(), c.to_string()],
            "oldest first: A -> B -> C"
        );
        assert!(history.chain[0].archived && history.chain[1].archived);
        assert!(history.chain[2].current && history.chain[2].is_target);
        assert!(!history.truncated);
        // The contradicts edge appears with the far memory's summary and the
        // contested marker on the head.
        assert!(history.chain[2].contested, "the head is contested");
        assert_eq!(history.edges.len(), 1);
        assert_eq!(history.edges[0].other.to_string(), rival.to_string());
        assert_eq!(history.edges[0].reason, "disputes v3");
        assert_eq!(history.edges[0].other_summary, "rival claim");

        // The depth is clamped server-side, never trusted raw.
        let clamped = client.history(c.clone(), Some(100_000)).await.unwrap();
        assert_eq!(clamped.depth, 100, "oversized depth clamps to the cap");
        let bounded = client.history(c.clone(), Some(1)).await.unwrap();
        assert_eq!(bounded.chain.len(), 2, "depth 1 keeps one ancestor hop");
        assert!(bounded.truncated);

        // A missing id errors cleanly: the daemon maps NotFound to the stable
        // `not_found` wire kind with the message preserved (the client
        // reconstructs unstructured kinds under Storage — the Get precedent).
        let err = client
            .history(rb_types::MemoryId::new(), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not found"), "{err:?}");

        // Separately valid updates can make the combined history exceed one frame.
        client
            .update(
                a.clone(),
                rb_types::MemoryUpdates {
                    summary: Some("a".repeat(600 * 1024)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        client
            .update(
                rival.clone(),
                rb_types::MemoryUpdates {
                    summary: Some("r".repeat(600 * 1024)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let bounded = client.history(c.clone(), None).await.unwrap();
        assert!(bounded.truncated);
        assert_eq!(bounded.chain.len(), 3);
        assert!(bounded.edges.is_empty());
        client
            .update(
                c.clone(),
                rb_types::MemoryUpdates {
                    context: Some("c".repeat(600 * 1024)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let ops_before = store.writer_ops_count();
        let bounded = client.history(c.clone(), None).await.unwrap();
        assert!(bounded.truncated);
        assert_eq!(bounded.chain.len(), 1);
        assert_eq!(bounded.chain[0].id, c);
        assert!(bounded.chain[0].predecessors.is_empty());
        assert!(bounded.edges.is_empty());
        assert_eq!(
            bounded.chain[0].evidence.as_ref().unwrap().context,
            "c".repeat(600 * 1024)
        );
        assert_eq!(store.writer_ops_count(), ops_before);

        // Escaping makes 900 KiB of raw metadata exceed the 1 MiB wire budget.
        client
            .update(
                c.clone(),
                rb_types::MemoryUpdates {
                    summary: Some("\"".repeat(600 * 1024 / 2)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let err = client.history(c.clone(), Some(1)).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("history target detail exceeds the 1 MiB wire limit"),
            "{err}"
        );
        assert!(err.to_string().contains("not truncated"), "{err}");
        // A bounded error must leave the connection usable.
        client.ping().await.unwrap();

        drop(client);
        let _ = shutdown_tx.send(());
        tokio::time::timeout(std::time::Duration::from_secs(10), run)
            .await
            .expect("daemon must shut down")
            .expect("run task must not panic")
            .expect("run must return Ok");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_job_consolidation_merges_via_store_handle() {
        use crate::jobs::{run_once, JobKind, JobsConfig};
        use crate::StoreHandle;
        use rb_engine::MemoryBackend;
        use rb_types::{MemoryNote, MemoryType, Namespace};

        const DIM: usize = 8;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rb.db");
        // The RunJob dispatch arm operates on a StoreHandle clone (jobs are
        // cross-namespace maintenance, not engine-bound); build one directly.
        let store = StoreHandle::start(db, DIM, 2).unwrap();
        let ns = Namespace::Project("a".to_string());

        let mut a = MemoryNote::new(ns.clone(), "twin".to_string(), MemoryType::Insight, 9);
        a.id = rb_types::MemoryId::new();
        let mut b = MemoryNote::new(ns.clone(), "twin".to_string(), MemoryType::Insight, 3);
        b.id = rb_types::MemoryId::new();
        store
            .write(a, Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
            .await
            .unwrap();
        store
            .write(b, Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
            .await
            .unwrap();

        // Defaults disable the job, but run_once runs ONE pass on demand
        // regardless of `enabled` (enabled only gates the scheduler). Provide an
        // explicit consolidation config so the threshold is the documented 0.95.
        let config = JobsConfig {
            consolidation: crate::jobs::ConsolidationConfig {
                enabled: true,
                interval_secs: 86_400,
                similarity_threshold: 0.95,
                batch_limit: 200,
            },
            ..Default::default()
        };

        let summary = run_once(JobKind::Consolidation, &store, &config, None)
            .await
            .unwrap();
        assert_eq!(
            summary.changed, 1,
            "the RunJob(Consolidation) path must merge the duplicate"
        );

        store.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn review_sweep_rechecks_both_inputs_after_document_embedding() {
        use rb_engine::MemoryBackend;
        use rb_types::{MemoryNote, MemoryType, Namespace, ReviewAction, ReviewReason};
        struct Paused(Arc<tokio::sync::Barrier>);
        #[async_trait::async_trait]
        impl EmbeddingProvider for Paused {
            fn dim(&self) -> usize {
                8
            }
            fn model_id(&self) -> &str {
                "paused"
            }
            async fn embed(
                &self,
                texts: &[String],
                kind: rb_embed::EmbedKind,
            ) -> Result<Vec<Vec<f32>>> {
                self.0.wait().await;
                self.0.wait().await;
                rb_embed::DeterministicProvider::new(8)
                    .embed(texts, kind)
                    .await
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let handle = StoreHandle::start(dir.path().join("race.db"), 8, 2).unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let ns = Namespace::Global;
        let engine = MemoryEngine::new(handle.clone(), Paused(barrier.clone()), ns.clone());
        let actor = rb_engine::Provenance::default();
        for case in 0..7 {
            let text = if case == 1 {
                format!("token ghp_{}", "A".repeat(36))
            } else {
                format!("fact {case}")
            };
            let mut ids = Vec::new();
            for _ in 0..2 {
                let n = MemoryNote::new(ns.clone(), text.clone(), MemoryType::Insight, 5);
                ids.push(n.id.clone());
                handle.write(n, Some(vec![1.; 8])).await.unwrap();
            }
            let mut events = handle.subscribe();
            let apply = apply_review_action(
                &engine,
                &handle,
                &actor,
                &ns,
                ReviewReason::NearDuplicate,
                &ids,
                &ReviewAction::Merge,
                0.95,
                case == 1,
                None,
            );
            let change = async {
                barrier.wait().await;
                let id = ids[0].clone();
                match case {
                    0 => handle
                        .update(
                            ns.clone(),
                            id,
                            rb_types::MemoryUpdates {
                                content: Some("edited".into()),
                                ..Default::default()
                            },
                        )
                        .await
                        .unwrap(),
                    1 => {
                        handle.scrub().await.unwrap();
                    }
                    2 => handle.archive(ns.clone(), id).await.unwrap(),
                    3 => handle
                        .add_link(rb_types::MemoryLink {
                            source_id: id,
                            target_id: ids[1].clone(),
                            link_type: rb_types::LinkType::References,
                            reason: "similar".into(),
                            strength: 1.,
                            created_at: chrono::Utc::now(),
                        })
                        .await
                        .unwrap(),
                    4 => handle
                        .update(
                            ns.clone(),
                            id,
                            rb_types::MemoryUpdates {
                                choice_key: Some(Some("http".into())),
                                ..Default::default()
                            },
                        )
                        .await
                        .unwrap(),
                    5 => handle
                        .update(
                            ns.clone(),
                            id,
                            rb_types::MemoryUpdates {
                                human_curated: Some(true),
                                ..Default::default()
                            },
                        )
                        .await
                        .unwrap(),
                    _ => {
                        let old =
                            MemoryNote::new(ns.clone(), "earlier".into(), MemoryType::Insight, 5);
                        let old_id = old.id.clone();
                        handle.write(old, None).await.unwrap();
                        handle.supersede(ns.clone(), old_id, id).await.unwrap();
                    }
                }
                barrier.wait().await;
            };
            let (result, ()) = tokio::join!(apply, change);
            assert!(
                matches!(result, Err(Error::StalePlan(_))),
                "case {case}: {result:?}"
            );
            assert!(engine
                .peek(ids[1].clone())
                .await
                .unwrap()
                .unwrap()
                .archived_at
                .is_none());
            assert!(!std::iter::from_fn(|| events.try_recv().ok())
                .any(|e| e.id == ids[1] && e.kind == rb_types::ChangeKind::Archived));
        }
        handle.shutdown().await;
    }

    /// PR #63 MEDIUM: a policy sweep must skip-and-continue past a BENIGN
    /// stale-plan collision (an item resolved concurrently between plan and
    /// apply) instead of aborting the whole batch; real errors still stop
    /// the pass (proved by the mid-batch-failure e2e).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn review_sweep_skips_stale_items_and_completes_the_rest() {
        use rb_embed::DeterministicProvider;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rb.db");
        let handle = StoreHandle::start(db, 8, 2).unwrap();
        let ns = Namespace::Project("sweep-stale".to_string());
        let engine = rb_engine::MemoryEngine::new(
            handle.clone(),
            SharedEmbedder::new(DeterministicProvider::new(8)),
            ns.clone(),
        );
        let provenance = rb_engine::Provenance {
            origin_source: Some("cli".to_string()),
            ..Default::default()
        };

        // Three independent dup pairs => three planned merges.
        for content in [
            "first duplicated remark",
            "first duplicated remark",
            "second duplicated remark",
            "second duplicated remark",
            "third duplicated remark",
            "third duplicated remark",
        ] {
            engine
                .remember(rb_engine::RememberInput {
                    legacy_unknown: false,
                    content: content.to_string(),
                    context: None,
                    memory_type: rb_types::MemoryType::Insight,
                    importance: 5,
                    keywords: vec![],
                    tags: vec![],
                    related_files: vec![],
                    human_curated: false,
                    confidence: Some(1.0),
                    provenance: provenance.clone(),
                    anchors: vec![],
                    trust_class: None,
                    choice_key: None,
                })
                .await
                .unwrap();
        }

        let params = rb_store::ReviewQueueParams {
            threshold: rb_types::REVIEW_DEFAULT_THRESHOLD,
            limit: 50,
            since: None,
            evidence_items: false,
        };
        let plan = handle.review_plan(ns.clone(), params).await.unwrap();
        let dup_items = plan
            .items
            .iter()
            .filter(|i| i.reason == rb_types::ReviewReason::NearDuplicate)
            .count();
        assert_eq!(dup_items, 3, "all pairs planned: {plan:?}");

        // Concurrent-resolution simulation: archive one member of the FIRST
        // planned pair after the plan was generated.
        let stale_member = plan.items[0].members[0].id.clone();
        engine.delete(stale_member).await.unwrap();

        // A key assigned after planning invalidates a second merge. A fresh
        // queue must not offer it, and an explicit merge must fail validation.
        let pair: Vec<_> = plan.items[1].members.iter().map(|m| m.id.clone()).collect();
        engine
            .update(
                pair[0].clone(),
                rb_types::MemoryUpdates {
                    choice_key: Some(Some("http".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let fresh = handle.review_plan(ns.clone(), params).await.unwrap();
        assert_eq!(fresh.totals.near_duplicates, 1);
        assert!(fresh
            .items
            .iter()
            .filter(|item| item.reason == rb_types::ReviewReason::NearDuplicate)
            .all(|item| item.members.iter().all(|m| !pair.contains(&m.id))));
        let direct = apply_review_action(
            &engine,
            &handle,
            &provenance,
            &ns,
            rb_types::ReviewReason::NearDuplicate,
            &pair,
            &rb_types::ReviewAction::Merge,
            params.threshold,
            true,
            None,
        )
        .await;
        assert!(matches!(direct, Err(Error::InvalidArgument(_))));

        let outcome = execute_review_plan(
            &engine,
            &handle,
            &provenance,
            &ns,
            rb_types::ReviewPolicy::AutoMergeDups,
            &plan,
            params.threshold,
        )
        .await
        .unwrap();
        assert_eq!(
            outcome.failure, None,
            "a benign collision must not fail the pass: {outcome:?}"
        );
        assert_eq!(outcome.merged, 1, "the live pair still merges");
        assert_eq!(outcome.skipped, 2, "both stale items are skipped");
        for id in pair {
            assert!(engine
                .peek(id)
                .await
                .unwrap()
                .unwrap()
                .archived_at
                .is_none());
        }

        handle.shutdown().await;
    }
}

#[cfg(test)]
mod review_frame_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use rb_types::{
        DependencyEvent, DependencyEventKind, MemoryId, PlannedResolution, ReviewAction,
        ReviewItem, ReviewMember, ReviewPlan, ReviewReason, REVIEW_DEPENDENCY_SUMMARY_CHARS,
        REVIEW_MAX_DEPENDENCY_EVENTS, REVIEW_MAX_LIMIT,
    };

    /// The largest dependency item the store produces: a full event list
    /// with summaries at the bound, in four-byte characters.
    fn largest_dependency_item() -> ReviewItem {
        let id = MemoryId::new();
        ReviewItem {
            key: rb_types::review_item_key(
                ReviewReason::DependencyChanged,
                std::slice::from_ref(&id),
            ),
            reason: ReviewReason::DependencyChanged,
            members: vec![ReviewMember {
                id,
                summary: "a summary that read many memories".to_string(),
                ..Default::default()
            }],
            similarity: None,
            drift: Vec::new(),
            dependencies: (0..REVIEW_MAX_DEPENDENCY_EVENTS)
                .map(|n| DependencyEvent {
                    id: MemoryId::new(),
                    event: DependencyEventKind::MarkedWrong,
                    purged: false,
                    at: 1_800_000_000,
                    summary: "\u{1F9E0}".repeat(REVIEW_DEPENDENCY_SUMMARY_CHARS),
                    seq: n as u64 + 1,
                })
                .collect(),
            more_dependencies: 5,
        }
    }

    fn plan_of(count: usize) -> ReviewPlan {
        let items: Vec<ReviewItem> = (0..count).map(|_| largest_dependency_item()).collect();
        ReviewPlan {
            planned: items
                .iter()
                .map(|item| PlannedResolution {
                    key: item.key.clone(),
                    action: ReviewAction::Snooze { days: 7 },
                })
                .collect(),
            items,
            ..Default::default()
        }
    }

    /// PR #120 review: with summaries bounded, a full default-size queue of
    /// the largest dependency items fits in one frame as it is.
    #[test]
    fn a_default_size_queue_of_the_largest_items_fits_untouched() {
        let mut plan = plan_of(rb_types::REVIEW_DEFAULT_LIMIT as usize);
        plan.planned.clear();
        assert_eq!(prepare_review_plan(plan.clone(), None).unwrap(), plan);
    }

    /// At the maximum limit it does not fit, and is cut to whole items from
    /// the high-priority end instead of being rejected by the encoder.
    #[test]
    fn a_maximum_size_queue_is_cut_to_whole_items_that_fit() {
        let count = REVIEW_MAX_LIMIT as usize;
        let mut original = plan_of(count);
        original.planned.clear();
        assert!(
            !history_frame_fits(&Response::ReviewPlanned {
                plan: original.clone()
            })
            .unwrap(),
            "the fixture must be over the frame limit"
        );
        let plan = prepare_review_plan(original.clone(), None).unwrap();
        assert!(history_frame_fits(&Response::ReviewPlanned { plan: plan.clone() }).unwrap());
        assert!(plan.truncated, "the client is told to re-run");
        assert!(!plan.items.is_empty() && plan.items.len() < count);
        // The highest-priority items survive, whole and in order.
        assert_eq!(plan.items[..], original.items[..plan.items.len()]);
        for item in &plan.items {
            assert_eq!(item.dependencies.len(), REVIEW_MAX_DEPENDENCY_EVENTS);
            assert_eq!(
                item.reviewed_seq(),
                Some(REVIEW_MAX_DEPENDENCY_EVENTS as u64)
            );
        }
    }

    /// PR #120 review: the apply pass must act only on what a preview of the
    /// same queue lists. Both call `prepare_review_plan` with the policy; an
    /// oversized queue of items the policy covers is cut identically, and
    /// the planned actions are exactly those of the items that remain.
    #[test]
    fn a_truncated_policy_plan_plans_only_the_items_it_still_lists() {
        let policy = rb_types::ReviewPolicy::DemoteLowConfidence;
        let mut queue = plan_of(REVIEW_MAX_LIMIT as usize);
        for item in &mut queue.items {
            // Re-shape into items the policy acts on, keeping their size.
            item.reason = ReviewReason::LowConfidence;
        }
        queue.planned.clear();
        let preview = prepare_review_plan(queue.clone(), Some(policy)).unwrap();
        let applied = prepare_review_plan(queue.clone(), Some(policy)).unwrap();
        assert_eq!(preview, applied, "preview and apply see one plan");
        assert!(preview.truncated && preview.items.len() < queue.items.len());
        assert_eq!(preview.planned.len(), preview.items.len());
        for (planned, item) in preview.planned.iter().zip(&preview.items) {
            assert_eq!(planned.key, item.key);
            assert_eq!(
                planned.action,
                ReviewAction::Demote {
                    id: item.members[0].id.clone()
                }
            );
        }
        // Nothing is planned for an item the preview had to leave out.
        let listed: std::collections::HashSet<&str> =
            preview.items.iter().map(|i| i.key.as_str()).collect();
        assert!(queue.items[preview.items.len()..]
            .iter()
            .all(|item| !listed.contains(item.key.as_str())));
    }

    /// PR #120 review: an item too large to send alone is an explicit error
    /// naming it, never an empty plan that reads as "nothing needs review".
    #[test]
    fn a_single_oversized_item_is_an_error_not_an_empty_plan() {
        let mut item = largest_dependency_item();
        // Far past any bound the store applies: only a defect or a future
        // unbounded field could produce this.
        item.members[0].summary = "x".repeat(rb_proto::MAX_FRAME_BYTES + 1);
        let key = item.key.clone();
        let small = largest_dependency_item();
        let plan = ReviewPlan {
            items: vec![item, small],
            ..Default::default()
        };
        let err = prepare_review_plan(plan, None).unwrap_err();
        assert!(
            matches!(&err, Error::InvalidArgument(m) if m.contains(&key)),
            "{err:?}"
        );
    }

    #[test]
    fn a_plan_that_fits_is_returned_untouched() {
        let mut plan = plan_of(3);
        plan.planned.clear();
        let prepared = prepare_review_plan(plan.clone(), None).unwrap();
        assert_eq!(prepared, plan);
        assert!(!prepared.truncated);
    }
}
