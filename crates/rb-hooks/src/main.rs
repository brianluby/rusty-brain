//! `rusty-brain-hooks` — the per-event capture hook binary.
//!
//! FAIL-OPEN CONTRACT: errors and panics degrade to an exit-0 continue response.
//! This is not a hard wall-clock guarantee: stdin, preprocessing, filesystem
//! operations and stdout can stall. The async daemon phase has a cooperative
//! timeout, and runtime shutdown does not join abandoned blocking work.

mod cache;
mod capture;
mod cli;
mod dispatch;
mod drift;
mod io;
mod poison;
mod scratch;
mod transcript;

use std::time::Duration;

use rb_agents::agent_for;
use rb_agents::detect_namespace;
use rb_agents::{AutoStart, DaemonClient};
use rb_agents::{HookEvent, HookResult};

use crate::cli::Args;
use crate::scratch::{Scratch, ScratchError};

/// Cooperative connect+capture budget, NOT a whole-process wall-clock deadline.
/// Blocking filesystem work and preprocessing are outside this guarantee.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(5);
/// Per-connect budget for reaching the daemon.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

fn main() {
    // Optional tracing to stderr only when RUSTY_BRAIN_LOG is set (no stderr by
    // default so we never pollute the agent's hook channel).
    if std::env::var_os("RUSTY_BRAIN_LOG").is_some() {
        init_tracing();
    }

    let result = std::panic::catch_unwind(run);
    let rendered = match result {
        Ok(value) => value,
        Err(_) => serde_json::json!({ "continue": true }),
    };
    io::write_stdout(&rendered);
    std::process::exit(0);
}

/// Install a minimal stderr tracing subscriber when `RUSTY_BRAIN_LOG` is set.
///
/// Only called when the env var is present, so logging stays OFF by default and
/// the hook never pollutes the agent's channel. The level comes from
/// `RUSTY_BRAIN_LOG` (an `EnvFilter` directive, e.g. `debug` or
/// `rb_hooks=trace`), defaulting to `warn`. Fail-open: any init error (e.g. a
/// subscriber already set) is ignored; never panics.
fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter =
        EnvFilter::try_from_env("RUSTY_BRAIN_LOG").unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .try_init();
}

/// The real body. Returns the JSON value to print. Any internal error is mapped
/// to a fail-open render so `main` can print it unconditionally.
fn run() -> serde_json::Value {
    // Parse args; on failure, last-resort literal continue.
    let args = match Args::parse_from(std::env::args()) {
        Ok(args) => args,
        Err(e) => {
            tracing::warn!("arg parse failed (fail-open): {e}");
            return serde_json::json!({ "continue": true });
        }
    };

    let cli = agent_for(args.agent);

    // Read + parse stdin (fail-open: Null on empty/invalid).
    let raw = io::read_stdin_json();
    let ctx = cli.parse_input(&raw);

    let skip = || cli.render_output(&continue_result());
    let binding = args.agent == rb_agents::AgentId::Omp
        && matches!(&ctx.event, HookEvent::Other(name) if name == "project_binding");
    if !binding && matches!(ctx.event, HookEvent::Other(_) | HookEvent::Stop { .. }) {
        return skip();
    }
    let Some(session) = ctx.session_id.as_deref().filter(|id| !id.trim().is_empty()) else {
        return skip();
    };
    // A missing checkout would otherwise select an unrelated project by basename.
    if !ctx.cwd.is_absolute() || !ctx.cwd.is_dir() {
        return skip();
    }
    // Resolve exactly once off-runtime. Even an explicit "global" is a named
    // project; the implicit Global fallback cannot own native events.
    let namespace = detect_namespace(&ctx.cwd);
    let rb_types::Namespace::Project(name) = &namespace else {
        return skip();
    };
    if raw
        .get("expected_namespace")
        .is_some_and(|expected| expected.as_str() != Some(name.as_str()))
    {
        return skip();
    }
    if binding {
        return serde_json::json!({"continue": true, "namespace": name});
    }
    let scratch = match Scratch::for_session(&cache::cache_dir(), args.agent, &namespace, session) {
        Ok(mut scratch) => {
            if args.agent == rb_agents::AgentId::Omp
                && matches!(ctx.event, HookEvent::BeforeAgentStart { .. })
            {
                scratch.bind_preparation(&raw);
            }
            Some(scratch)
        }
        Err(ScratchError::Legacy) => {
            eprintln!("rusty-brain: legacy session state; finish with matching old hooks or start a new session ID");
            return skip();
        }
        Err(ScratchError::Unavailable) if capture::can_prepare_without_scratch(&ctx.event) => None,
        Err(ScratchError::Unavailable) => return skip(),
    };

    // Resolve daemon paths through rb-config (one truth with daemon + CLI). In
    // a degenerate environment (no HOME/XDG at all) the socket is unresolvable:
    // fail open with no daemon work rather than guessing a divergent path.
    let socket = match socket_path() {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("socket path unresolvable (fail-open): {e}");
            return cli.render_output(&continue_result());
        }
    };

    // SessionStart and OMP's pending startup preparation may auto-start.
    // An unresolvable db path only disables auto-start; connecting to an
    // already-running daemon at `socket` still works.
    let auto_start = match &ctx.event {
        HookEvent::SessionStart { .. } | HookEvent::BeforeAgentStart { startup: true, .. } => {
            match db_path() {
                Ok(db) => Some(AutoStart {
                    self_exe: daemon_bin(),
                    db,
                }),
                Err(e) => {
                    tracing::warn!("db path unresolvable; auto-start disabled (fail-open): {e}");
                    None
                }
            }
        }
        _ => None,
    };

    // Build a runtime; if that fails, fail open.
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::warn!("runtime build failed (fail-open): {e}");
            return cli.render_output(&continue_result());
        }
    };

    // Provenance identity (W0.5): every hook write declares source=hook plus
    // the driving agent CLI and the event's session id; the daemon stamps these
    // onto the stored memories (user/host fall back to daemon-side whoami).
    let identity = rb_proto::ClientIdentity {
        agent: Some(cli.id().as_str().to_string()),
        session_id: ctx.session_id.clone(),
        source: Some("hook".to_string()),
        // Vikunja #63: use the AGENT-REPORTED session cwd, not the hook
        // process's cwd (PR #89 review) — the agent can spawn the hook from
        // a directory that differs from the session's, which would snapshot
        // the wrong repo (or none) for staleness while the namespace is
        // detected from ctx.cwd. Keeping both on ctx.cwd makes the
        // namespace and the snapshot agree.
        cwd: Some(ctx.cwd.to_string_lossy().into_owned()),
        ..Default::default()
    };

    let (result, daemon_reached) = runtime.block_on(async {
        // Cooperative timeout: synchronous operations cannot be preempted.
        match tokio::time::timeout(
            CAPTURE_TIMEOUT,
            capture_phase(
                args.agent,
                &socket,
                &namespace,
                auto_start,
                identity,
                scratch.as_ref(),
                &ctx,
            ),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!("cooperative capture timeout (fail-open)");
                (continue_result(), false)
            }
        }
    });
    // Do not turn an abandoned spawn_blocking operation into a teardown join.
    runtime.shutdown_background();

    // Background anchor verification (openspec `anchor-drift`): at session
    // start, launch a detached pass over the namespace's hashed anchors so
    // drift on memories that were NOT injected still reaches the review
    // queue. Never waited on; a failure to launch is ignored. Only when this
    // hook reached a daemon: the pass must not be what starts one.
    if scratch.is_some() && launches_anchor_pass(daemon_reached, &ctx.event) {
        let db = db_path().ok();
        if let Err(e) = rb_agents::spawn_anchor_verify(
            &daemon_bin(),
            &socket,
            db.as_deref(),
            &ctx.cwd,
            &namespace,
        ) {
            tracing::debug!("background anchor verification not started (fail-open): {e}");
        }
    }

    cli.render_output(&result)
}

/// Connect (best-effort, only when the event needs the store) and dispatch the
/// event to its capture flow.
async fn capture_phase(
    agent: rb_agents::AgentId,
    socket: &std::path::Path,
    namespace: &rb_types::Namespace,
    auto_start: Option<AutoStart>,
    identity: rb_proto::ClientIdentity,
    scratch: Option<&Scratch>,
    ctx: &rb_agents::HookContext,
) -> (HookResult, bool) {
    // W3.1: PostToolUse (scratch append) and Stop (no-op) never touch the
    // daemon, so they skip the connect cost entirely; only SessionStart /
    // UserPromptSubmit / SessionCheckpoint / SessionEnd / PreCompact read or
    // write the store (see `event_needs_daemon`).
    let mut client = if event_needs_daemon(&ctx.event) {
        DaemonClient::connect(
            socket,
            namespace.clone(),
            CONNECT_TIMEOUT,
            auto_start,
            Some(identity),
        )
        .await
    } else {
        None
    };
    // Known before dispatch consumes the client: whether a live daemon is
    // on the other end.
    let daemon_reached = client.is_some();
    (
        dispatch::dispatch(agent, client.as_mut(), scratch, ctx).await,
        daemon_reached,
    )
}

/// True for events that read or write the store (and so need a daemon
/// connection): SessionStart, BeforeAgentStart, UserPromptSubmit,
/// SessionCheckpoint/SessionEnd, and PreCompact. Local-only PostToolUse,
/// Stop, and Other events skip the connection.
fn event_needs_daemon(event: &HookEvent) -> bool {
    matches!(
        event,
        HookEvent::SessionStart { .. }
            | HookEvent::UserPromptSubmit { .. }
            | HookEvent::BeforeAgentStart { .. }
            | HookEvent::SessionCheckpoint { .. }
            | HookEvent::SessionEnd { .. }
            | HookEvent::PreCompact { .. }
    )
}

fn continue_result() -> HookResult {
    HookResult::default()
}

/// Resolve the daemon socket path: `RUSTY_BRAIN_SOCKET` override, else the
/// user `config.toml`, else the rb-config default (C1). Delegates so hooks,
/// CLI, and daemon share ONE resolution rule and can never resolve different
/// sockets (F03/F12/F49). A malformed config file is an `Err` here, which the
/// caller fails open on (no daemon work) — never a guessed divergent path.
fn socket_path() -> rb_types::Result<std::path::PathBuf> {
    rb_config::resolve_socket_path()
}

/// Resolve the daemon db path: `RUSTY_BRAIN_DB` override, else the user
/// `config.toml`, else the rb-config default. Same single-rule delegation as
/// [`socket_path`].
fn db_path() -> rb_types::Result<std::path::PathBuf> {
    rb_config::resolve_db_path()
}

/// Whether `event` begins a session (the points that may also auto-start the
/// daemon): the background anchor verification is launched once here.
fn starts_session(event: &HookEvent) -> bool {
    matches!(
        event,
        HookEvent::SessionStart { .. } | HookEvent::BeforeAgentStart { startup: true, .. }
    )
}

/// Whether this hook run should launch the background anchor verification:
/// only at a session start, and only when the hook reached a daemon.
fn launches_anchor_pass(daemon_reached: bool, event: &HookEvent) -> bool {
    daemon_reached && starts_session(event)
}

#[cfg(test)]
mod anchor_pass_tests {
    use super::*;

    #[test]
    fn the_pass_is_launched_only_at_session_start_with_a_capable_daemon() {
        let start = HookEvent::SessionStart { source: None };
        let omp_start = HookEvent::BeforeAgentStart {
            prompt: None,
            startup: true,
        };
        let omp_turn = HookEvent::BeforeAgentStart {
            prompt: None,
            startup: false,
        };
        let prompt = HookEvent::UserPromptSubmit { prompt: None };
        assert!(launches_anchor_pass(true, &start));
        assert!(launches_anchor_pass(true, &omp_start));
        assert!(
            !launches_anchor_pass(false, &start),
            "no capable daemon was reached"
        );
        assert!(!launches_anchor_pass(true, &omp_turn));
        assert!(!launches_anchor_pass(true, &prompt));
    }
}

/// Resolve the `rusty-brain` DAEMON binary for auto-start.
///
/// The auto-start path runs `<bin> serve`, which MUST be the daemon binary, not
/// this hooks binary. `install.sh` places `rusty-brain` and `rusty-brain-hooks`
/// together in the same directory, so we resolve the daemon as a sibling of the
/// running hooks executable. If the sibling is missing (or `current_exe` is
/// unresolvable), fall back to the bare name `rusty-brain`, which the OS resolves
/// on `PATH`. Fully fail-open: if nothing is resolvable, auto-start simply fails
/// and `connect` degrades to `None` — never panics; resolution may block on I/O.
fn daemon_bin() -> std::path::PathBuf {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(DAEMON_BIN_NAME)));
    match sibling {
        Some(p) if p.exists() => p,
        _ => std::path::PathBuf::from(DAEMON_BIN_NAME),
    }
}

/// Bare name of the daemon binary (no `.exe`: this hook path is unix-only in
/// practice, and the bare name still resolves on `PATH` everywhere).
const DAEMON_BIN_NAME: &str = "rusty-brain";

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::sync::Mutex;

    /// Serializes env-mutating tests (process-global env; see rb-config tests).
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        name: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(name: &'static str, value: &std::path::Path) -> Self {
            let previous = std::env::var_os(name);
            std::env::set_var(name, value);
            Self { name, previous }
        }

        fn remove(name: &'static str) -> Self {
            let previous = std::env::var_os(name);
            std::env::remove_var(name);
            Self { name, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.name, value),
                None => std::env::remove_var(self.name),
            }
        }
    }

    /// Clear the `RUSTY_BRAIN_*` overrides so the default-resolution path runs.
    fn without_overrides() -> [EnvGuard; 2] {
        [
            EnvGuard::remove("RUSTY_BRAIN_SOCKET"),
            EnvGuard::remove("RUSTY_BRAIN_DB"),
        ]
    }

    /// Point config-file resolution (C1) at an isolated empty tempdir so a
    /// developer's real `~/.config/rusty-brain/config.toml` can never leak
    /// into these tests. Returns the guard plus the dir (kept alive).
    fn isolated_config() -> (EnvGuard, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (EnvGuard::set("XDG_CONFIG_HOME", dir.path()), dir)
    }

    // F03/F12/F49 regression: the hooks binary and the daemon MUST resolve the
    // same default socket/db paths, or capture writes to a daemon the CLI never
    // reads. rb_daemon re-exports rb-config, so these pin hooks == daemon.
    #[test]
    fn hook_default_paths_agree_with_daemon_when_xdg_vars_are_set() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _overrides = without_overrides();
        let (_conf_guard, _confdir) = isolated_config();
        let runtime = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let _g1 = EnvGuard::set("XDG_RUNTIME_DIR", runtime.path());
        let _g2 = EnvGuard::set("XDG_DATA_HOME", data.path());

        assert_eq!(
            socket_path().unwrap(),
            rb_daemon::default_socket_path().unwrap(),
            "hooks and daemon must agree on the socket path"
        );
        assert_eq!(
            db_path().unwrap(),
            rb_daemon::default_db_path().unwrap(),
            "hooks and daemon must agree on the db path"
        );
    }

    #[test]
    fn hook_default_paths_agree_with_daemon_when_xdg_vars_are_unset() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _overrides = without_overrides();
        let home = tempfile::tempdir().unwrap();
        let _g1 = EnvGuard::remove("XDG_RUNTIME_DIR");
        let _g2 = EnvGuard::remove("XDG_CACHE_HOME");
        let _g3 = EnvGuard::remove("XDG_DATA_HOME");
        // The config file is HOME-derived too here (no XDG_CONFIG_HOME): the
        // empty temp HOME has none, so defaults apply.
        let _g5 = EnvGuard::remove("XDG_CONFIG_HOME");
        let _g4 = EnvGuard::set("HOME", home.path());

        let socket = socket_path().unwrap();
        let db = db_path().unwrap();
        assert_eq!(
            socket,
            rb_daemon::default_socket_path().unwrap(),
            "hooks and daemon must agree on the socket path"
        );
        assert_eq!(
            db,
            rb_daemon::default_db_path().unwrap(),
            "hooks and daemon must agree on the db path"
        );
        // Both live under HOME-derived platform dirs, never a temp dir.
        assert!(
            socket.starts_with(home.path()),
            "socket under HOME: {socket:?}"
        );
        assert!(db.starts_with(home.path()), "db under HOME: {db:?}");
    }

    #[test]
    fn explicit_env_overrides_win_over_defaults() {
        let _lock = ENV_LOCK.lock().unwrap();
        let (_conf_guard, _confdir) = isolated_config();
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("override.sock");
        let db = dir.path().join("override.db");
        let _g1 = EnvGuard::set("RUSTY_BRAIN_SOCKET", &sock);
        let _g2 = EnvGuard::set("RUSTY_BRAIN_DB", &db);

        assert_eq!(socket_path().unwrap(), sock);
        assert_eq!(db_path().unwrap(), db);
    }

    // A whitespace-only override is not a path: hooks must fall back to the
    // daemon default exactly like the CLI does (both delegate to rb-config),
    // not treat " " as a real socket — the W0.2 divergence class.
    #[test]
    fn whitespace_only_overrides_agree_with_daemon_defaults() {
        let _lock = ENV_LOCK.lock().unwrap();
        let (_conf_guard, _confdir) = isolated_config();
        let _g1 = EnvGuard::set("RUSTY_BRAIN_SOCKET", std::path::Path::new("  "));
        let _g2 = EnvGuard::set("RUSTY_BRAIN_DB", std::path::Path::new("  "));
        assert_eq!(
            socket_path().unwrap(),
            rb_daemon::default_socket_path().unwrap(),
            "whitespace socket override must fall back to the daemon default"
        );
        assert_eq!(
            db_path().unwrap(),
            rb_daemon::default_db_path().unwrap(),
            "whitespace db override must fall back to the daemon default"
        );
    }

    // C1 agreement (the F20-class fix at the resolver level): with the user
    // config.toml as the ONLY source — no RUSTY_BRAIN_* env at all — the hooks
    // resolve the exact paths the CLI and the daemon resolve through
    // `rb_config::EffectiveConfig`. The daemon re-reads the same file itself
    // at startup (XDG_CONFIG_HOME is on FORWARD_ENV), so no env forwarding of
    // the knob is involved anywhere.
    #[test]
    fn config_file_paths_agree_with_cli_and_daemon_resolution() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _overrides = without_overrides();
        let (_conf_guard, confdir) = isolated_config();
        let dir = confdir.path().join("rusty-brain");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.toml"),
            "socket_path = \"/from-file/rb.sock\"\ndb_path = \"/from-file/rb.db\"\n",
        )
        .unwrap();

        let effective = rb_config::EffectiveConfig::resolve().unwrap();
        assert_eq!(
            socket_path().unwrap(),
            effective.socket_path,
            "hooks and CLI/daemon must resolve the identical config-file socket"
        );
        assert_eq!(
            db_path().unwrap(),
            effective.db_path,
            "hooks and CLI/daemon must resolve the identical config-file db"
        );
        assert_eq!(
            socket_path().unwrap(),
            std::path::PathBuf::from("/from-file/rb.sock")
        );
        assert_eq!(
            db_path().unwrap(),
            std::path::PathBuf::from("/from-file/rb.db")
        );
    }

    // Malformed config: hooks get an Err (and fail open, doing no daemon
    // work) rather than silently resolving a divergent default path.
    #[test]
    fn malformed_config_file_resolves_to_an_error_not_a_guessed_path() {
        let _lock = ENV_LOCK.lock().unwrap();
        let _overrides = without_overrides();
        let (_conf_guard, confdir) = isolated_config();
        let dir = confdir.path().join("rusty-brain");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), "socket_path = [broken").unwrap();

        let err = socket_path().unwrap_err();
        assert!(
            err.to_string().contains("config.toml"),
            "error must name the config file: {err}"
        );
    }

    #[test]
    fn daemon_bin_resolves_to_the_daemon_not_the_hooks_binary() {
        let path = daemon_bin();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("daemon binary path must have a utf8 file name");
        // It must point at the daemon binary, never at the hooks binary that runs
        // this code (`<self> serve` would be invalid for `rusty-brain-hooks`).
        assert_eq!(
            name, DAEMON_BIN_NAME,
            "auto-start must target the rusty-brain daemon, not the hooks binary"
        );
        assert_ne!(
            name, "rusty-brain-hooks",
            "auto-start must NOT target the hooks binary"
        );
    }

    #[test]
    fn dispatch_prunes_abandoned_sessions_only_on_stateful_startup() {
        let _lock = ENV_LOCK.lock().unwrap();
        let root = tempfile::tempdir().unwrap();
        let _cache = EnvGuard::set("XDG_CACHE_HOME", root.path());
        let dir = root.path().join("rusty-brain");
        std::fs::create_dir(&dir).unwrap();
        let abandoned = dir.join("scratch-abandoned.json");
        let mut file = std::fs::File::create(&abandoned).unwrap();
        std::io::Write::write_all(&mut file, br#"{"files":["old.rs"]}"#).unwrap();
        file.set_modified(std::time::UNIX_EPOCH).unwrap();
        drop(file);
        let active = Scratch::at(dir.join("scratch-active.json"));
        let agent = rb_agents::AgentId::Omp;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for (scratch, startup, retained) in [
            (None, true, true),
            (Some(&active), false, true),
            (Some(&active), true, false),
        ] {
            let ctx = rb_agents::HookContext {
                event: HookEvent::BeforeAgentStart {
                    prompt: Some("lookup".into()),
                    startup,
                },
                cwd: root.path().into(),
                session_id: Some("active".into()),
                transcript_path: None,
                transcript_jsonl: None,
            };
            runtime.block_on(dispatch::dispatch(agent, None, scratch, &ctx));
            assert_eq!(abandoned.try_exists().unwrap(), retained);
        }
    }

    #[test]
    fn checkpoint_needs_daemon_but_stop_does_not() {
        assert!(event_needs_daemon(&HookEvent::SessionCheckpoint {
            reason: Some("Stop".to_string())
        }));
        assert!(!event_needs_daemon(&HookEvent::Stop {
            last_assistant_message: Some("done".to_string()),
            stop_hook_active: false,
        }));
    }

    #[test]
    fn event_needs_daemon_is_true_for_all_store_events() {
        // Every event that reads or writes the store must request a daemon
        // connection. Adding a new store event without listing it here (or the
        // inline comment in capture_phase) is the exact drift this pins down.
        let store_events = [
            HookEvent::SessionStart {
                source: Some("startup".to_string()),
            },
            HookEvent::UserPromptSubmit {
                prompt: Some("help me refactor".to_string()),
            },
            HookEvent::SessionCheckpoint {
                reason: Some("Stop".to_string()),
            },
            HookEvent::SessionCheckpoint { reason: None },
            HookEvent::SessionEnd {
                reason: Some("clear".to_string()),
            },
            HookEvent::PreCompact {
                custom_instructions: None,
            },
        ];
        for event in &store_events {
            assert!(
                event_needs_daemon(event),
                "{event:?} must need the daemon (reads or writes the store)"
            );
        }
    }

    #[test]
    fn event_needs_daemon_is_false_for_all_local_only_events() {
        // Local-only events skip the connect cost; none read or write the store.
        let local_events = [
            HookEvent::PostToolUse {
                tool_call_id: None,
                tool_name: "Edit".to_string(),
                tool_input: serde_json::json!({"file_path": "/x"}),
                tool_response: serde_json::json!("ok"),
            },
            HookEvent::Stop {
                last_assistant_message: None,
                stop_hook_active: false,
            },
            HookEvent::Stop {
                last_assistant_message: Some("done".to_string()),
                stop_hook_active: true,
            },
            HookEvent::Other("UnknownEvent".to_string()),
            HookEvent::Other(String::new()),
        ];
        for event in &local_events {
            assert!(
                !event_needs_daemon(event),
                "{event:?} must NOT need the daemon (local-only, no store access)"
            );
        }
    }
}

#[cfg(test)]
mod blocking_shutdown_tests {
    #![allow(clippy::expect_used)]
    #[test]
    fn shutdown_does_not_join_abandoned_blocking_io() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        drop(runtime.spawn_blocking(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        }));
        started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("worker starts");
        let started = std::time::Instant::now();
        runtime.shutdown_background();
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        drop(release_tx);
    }
}
