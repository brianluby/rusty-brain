//! Static observations only. PATH is the auditor's, not necessarily any host's.
use super::{Report, Status};
use rb_config::{
    file::read_inspection_file,
    layout::{self, Asset, Groups, CLAUDE, CODEX, GEMINI},
};
use serde_json::{json, Value};
use std::{
    env, fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

const CLI: &str = "rusty-brain";
const HOOKS: &str = "rusty-brain-hooks";
const INSTALL: &str = "rusty-brain-install";
const REVIEW: &str =
    "Check the actual launch directory and host environment; restart clients after corrections.";
const BUILD:&str="Compare trusted builds by absolute path. File identity does not establish age or feature parity.";

fn executable(path: &Path) -> io::Result<Option<fs::Metadata>> {
    let meta = path.metadata()?;
    if !meta.is_file() {
        return Ok(None);
    }
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: path is a live NUL-terminated string. Check effective credentials,
    // including ACLs and group membership, without attempting execution.
    #[allow(unsafe_code)]
    if unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) } == 0
    {
        return Ok(Some(meta));
    }
    let err = io::Error::last_os_error();
    if err.kind() == io::ErrorKind::PermissionDenied {
        Ok(None)
    } else {
        Err(err)
    }
}
fn lookup(name: &str) -> (Option<PathBuf>, bool, bool) {
    let Some(path) = env::var_os("PATH") else {
        return (None, false, true);
    };
    let mut shadow = false;
    let mut uncertain = false;
    for dir in env::split_paths(&path) {
        let candidate = dir.join(name);
        match executable(&candidate) {
            Ok(Some(_)) => return (Some(candidate), shadow, uncertain),
            Ok(None) => shadow = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => uncertain = true,
        }
    }
    (None, shadow, uncertain)
}
fn state(path: Option<&Path>) -> &'static str {
    let Some(path) = path else { return "missing" };
    match executable(path) {
        Ok(Some(_)) => "executable",
        Ok(None) => "not_executable",
        Err(e) if e.kind() == io::ErrorKind::NotFound => "missing",
        Err(_) => "unknown",
    }
}
fn compare(left: Option<&Path>, right: Option<&Path>) -> &'static str {
    let id = |p: &Path| executable(p).ok().flatten().map(|m| (m.dev(), m.ino()));
    match (left.and_then(id), right.and_then(id)) {
        (Some(a), Some(b)) if a == b => "same",
        (Some(_), Some(_)) => "different",
        _ => "unknown",
    }
}
// Both installer and hooks prefer an existing sibling even when it isn't executable.
fn selected(
    exe: Option<&Path>,
    name: &str,
    fallback: Option<&Path>,
) -> (Option<PathBuf>, &'static str) {
    let Some(exe) = exe.and_then(|p| p.canonicalize().ok()) else {
        return (None, "unknown");
    };
    let sibling = exe.with_file_name(name);
    match sibling.try_exists() {
        Ok(true) => (Some(sibling), "sibling"),
        Ok(false) => (fallback.map(Path::to_owned), "path"),
        Err(_) => (None, "unknown"),
    }
}
struct Binaries {
    running: Option<PathBuf>,
    cli: Option<PathBuf>,
    hooks: Option<PathBuf>,
    installed: Option<PathBuf>,
}
impl Binaries {
    fn inspect(report: &mut Report) -> Self {
        let running = env::current_exe().ok();
        let mut paths = [None, None, None];
        for (name, slot) in [CLI, HOOKS, INSTALL].into_iter().zip(&mut paths) {
            let (path, shadow, uncertain) = lookup(name);
            let sibling = running.as_ref().map(|p| p.with_file_name(name));
            let reference = if name == CLI {
                running.as_deref()
            } else {
                sibling.as_deref()
            };
            let comparison = compare(path.as_deref(), reference);
            let (status, reason) = if uncertain {
                (Status::Unknown, "path_uncertain")
            } else if path.is_none() {
                (Status::Warn, "path_missing")
            } else if comparison == "different" {
                (Status::Warn, "binary_skew")
            } else if comparison == "unknown" {
                (Status::Warn, "sibling_unavailable")
            } else if shadow {
                (Status::Warn, "path_shadow")
            } else {
                (Status::Ok, "same_file")
            };
            let source = if name == CLI {
                "path_and_running_cli"
            } else {
                "path_and_cli_directory"
            };
            report.add("binary",name,status,source,reason,json!({"path":state(path.as_deref()),"sibling":state(sibling.as_deref()),"shadow":shadow,"comparison":comparison,"features":"unknown"}),BUILD);
            if !uncertain {
                *slot = path;
            }
        }
        let [cli, hooks, installer] = paths;
        if hooks.is_some() {
            let (daemon, source) = selected(hooks.as_deref(), CLI, cli.as_deref());
            let comparison = compare(daemon.as_deref(), running.as_deref());
            let (status, reason) = match comparison {
                "same" => (Status::Ok, "same_file"),
                "different" => (Status::Warn, "binary_skew"),
                _ => (Status::Warn, "target_unavailable"),
            };
            report.add(
                "hooks_daemon",
                "projection",
                status,
                source,
                reason,
                json!({"target":state(daemon.as_deref()), "vs_cli":comparison}),
                BUILD,
            );
        }
        let (installed, source) = selected(installer.as_deref(), HOOKS, hooks.as_deref());
        let comparison = compare(installed.as_deref(), hooks.as_deref());
        let (status, reason) = match comparison {
            "same" => (Status::Ok, "same_file"),
            "different" => (Status::Warn, "binary_skew"),
            _ if source == "unknown" => (Status::Unknown, "installer_unavailable"),
            _ => (Status::Warn, "target_unavailable"),
        };
        report.add(
            "installer_hooks",
            "projection",
            status,
            source,
            reason,
            json!({"target":state(installed.as_deref()),"vs_path":comparison}),
            BUILD,
        );
        Self {
            running,
            cli,
            hooks,
            installed,
        }
    }
    fn target(&self, target: &Path) -> (Status, &'static str, Value) {
        let path = if target == Path::new(HOOKS) {
            self.hooks.as_deref()
        } else if target.is_absolute() {
            Some(target)
        } else {
            return (Status::Unknown, "relative_target", json!({}));
        };
        let target_state = state(path);
        let vs_path = compare(path, self.hooks.as_deref());
        let vs_installer = compare(path, self.installed.as_deref());
        let (daemon, source) = selected(path, CLI, self.cli.as_deref());
        let vs_cli = compare(daemon.as_deref(), self.running.as_deref());
        let (status, reason) = match target_state {
            "missing" => (Status::Warn, "target_missing"),
            "not_executable" => (Status::Warn, "target_not_executable"),
            "unknown" => (Status::Unknown, "target_unreadable"),
            _ if [vs_path, vs_installer].contains(&"different") => (Status::Warn, "target_skew"),
            _ => (Status::Ok, "static_match"),
        };
        (
            status,
            reason,
            json!({"target":target_state,"vs_path":vs_path,"vs_installer":vs_installer,"daemon_source":source,"daemon":state(daemon.as_deref()),"daemon_vs_cli":vs_cli}),
        )
    }
}

type Finding = (Status, &'static str, Value);
fn unavailable(error: io::Error) -> Finding {
    match error.kind() {
        io::ErrorKind::NotFound => (Status::Skipped, "absent", json!({})),
        _ => (Status::Unknown, "unsafe_or_unreadable", json!({})),
    }
}
fn settings(path: &Path) -> Result<Value, Finding> {
    let text = read_inspection_file(path).map_err(unavailable)?;
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => Ok(v),
        _ => Err((Status::Unknown, "malformed", json!({}))),
    }
}
fn namespace_fact(value: &Value, namespace: Option<&str>) -> &'static str {
    match (
        value.as_str().map(str::trim).filter(|s| !s.is_empty()),
        namespace,
    ) {
        (Some(s), Some(ns)) if s == ns => "same",
        (Some(_), Some(_)) => "different",
        _ => "unknown",
    }
}
fn permissions(report: &mut Report, scope: &'static str, settings: &Value) {
    if settings.get("permissions").is_some_and(|p| !p.is_object()) {
        report.add(
            "mcp_permissions",
            scope,
            Status::Unknown,
            "claude_settings",
            "malformed",
            json!({}),
            REVIEW,
        );
        return;
    }
    let allow = settings.pointer("/permissions/allow");
    let (status, reason, defaults) = match allow {
        None => (Status::Skipped, "absent", None),
        Some(Value::Array(entries)) if entries.iter().all(Value::is_string) => {
            let count = rb_mcp::tools::DEFAULT_TOOLS
                .iter()
                .filter(|tool| {
                    entries.contains(&Value::String(format!("mcp__rusty-brain__{tool}")))
                })
                .count();
            if entries.iter().any(|s| s == "mcp__rusty-brain__*") {
                (Status::Warn, "wildcard", Some(count))
            } else if count == 0 {
                (Status::Skipped, "absent", Some(0))
            } else if count < rb_mcp::tools::DEFAULT_TOOLS.len() {
                (Status::Warn, "incomplete_allowlist", Some(count))
            } else {
                (Status::Ok, "explicit_allowlist", Some(count))
            }
        }
        _ => (Status::Unknown, "malformed", None),
    };
    report.add(
        "mcp_permissions",
        scope,
        status,
        "claude_settings",
        reason,
        json!({"defaults":defaults}),
        "Allowlist entries do not prove registration or invocation.",
    );
}
fn registration(settings: &Value, bins: &Binaries, namespace: Option<&str>) -> Finding {
    let Some(servers) = settings.get("mcpServers") else {
        return (Status::Skipped, "absent", json!({}));
    };
    if !servers.is_object() {
        return (Status::Unknown, "malformed", json!({}));
    }
    let Some(server) = servers.get(CLI) else {
        return (Status::Skipped, "absent", json!({}));
    };
    let command = server["command"].as_str().map(Path::new);
    let explicit = match server["args"].as_array().map(Vec::as_slice) {
        Some([cmd]) if cmd == "mcp" => None,
        Some([flag, value, cmd]) if cmd == "mcp" && flag == "--namespace" && value.is_string() => {
            Some(value)
        }
        Some([cmd, flag, value]) if cmd == "mcp" && flag == "--namespace" && value.is_string() => {
            Some(value)
        }
        _ => return (Status::Unknown, "unrecognized_entry", json!({})),
    };
    if !command.is_some_and(|p| p == Path::new(CLI) || (p.is_absolute() && p.ends_with(CLI)))
        || server.get("type").is_some_and(|t| t != "stdio")
        || server.get("env").is_some_and(|e| !e.is_object())
        || server.get("url").is_some()
    {
        return (Status::Unknown, "unrecognized_entry", json!({}));
    }
    let target = command.filter(|p| p.is_absolute()).or(bins.cli.as_deref());
    let selection = explicit
        .filter(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
        .unwrap_or(&server["env"][rb_config::NAMESPACE_ENV]);
    let ns = namespace_fact(selection, namespace);
    let comparison = compare(target, bins.running.as_deref());
    let (status, reason) = if ns == "different" {
        (Status::Warn, "namespace_conflict")
    } else if comparison != "same" {
        (Status::Warn, "stdio_target_unverified")
    } else {
        (Status::Ok, "stdio_entry")
    };
    (
        status,
        reason,
        json!({"namespace":ns,"target":state(target),"vs_cli":comparison}),
    )
}
fn native(
    report: &mut Report,
    agent: &'static str,
    scope: &'static str,
    (status, reason, facts): Finding,
) {
    if reason == "static_match" && facts["daemon_vs_cli"] != "same" {
        let hint = "Static match only: verify the hooks sibling daemon or PATH fallback against the trusted CLI.";
        report.add(
            agent,
            scope,
            Status::Warn,
            "static_layout",
            reason,
            facts,
            hint,
        );
    } else {
        report.add(agent, scope, status, "static_layout", reason, facts, REVIEW);
    }
}

pub(super) fn inspect(
    report: &mut Report,
    cwd: &Path,
    root: Option<&Path>,
    namespace: Option<&str>,
) {
    let bins = Binaries::inspect(report);
    for (agent, adapter, capture, retrieval, config) in [
        (
            "claude-code",
            "stable",
            "supported",
            "supported",
            "supported",
        ),
        ("omp", "experimental", "supported", "supported", "supported"),
        ("codex", "experimental", "partial", "unsupported", "partial"),
        (
            "gemini",
            "experimental",
            "partial",
            "unsupported",
            "partial",
        ),
        (
            "opencode",
            "experimental",
            "partial",
            "unsupported",
            "unsupported",
        ),
        ("hermes", "discovery", "unknown", "unknown", "unknown"),
    ] {
        report.add("capability",agent,Status::Ok,"support_matrix","declared_support",json!({"adapter":adapter,"capture":capture,"retrieval":retrieval,"config":config,"delivery":"unknown"}),"Static support does not verify this host version or lifecycle delivery.");
        let (binary, shadow, uncertain) = lookup(if agent == CLAUDE.agent {
            "claude"
        } else {
            agent
        });
        let (status, reason) = if uncertain {
            (Status::Unknown, "path_uncertain")
        } else if binary.is_some() {
            (Status::Ok, "found")
        } else {
            (Status::Skipped, "absent")
        };
        report.add(
            "host_binary",
            agent,
            status,
            "path",
            reason,
            json!({"shadow":shadow}),
            REVIEW,
        );
    }
    for (agent, scope, status, reason) in [
        ("omp", "user", Status::Skipped, "unsupported"),
        ("opencode", "installation", Status::Skipped, "unsupported"),
        (
            "hermes",
            "installation",
            Status::Unknown,
            "discovery_required",
        ),
    ] {
        native(report, agent, scope, (status, reason, json!({})));
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let mut project = [false; 3];
    for (scope, dir) in [
        ("launch", Some(cwd)),
        ("git_root", root.filter(|r| *r != cwd)),
        ("user", home.as_deref()),
    ] {
        let Some(dir) = dir else {
            if scope == "user" {
                report.add(
                    "wiring",
                    scope,
                    Status::Unknown,
                    "environment",
                    "home_unknown",
                    json!({}),
                    REVIEW,
                );
            }
            continue;
        };
        for (host, wired) in [CLAUDE, GEMINI, CODEX].into_iter().zip(&mut project) {
            let settings = settings(&dir.join(host.file));
            if host.agent == CLAUDE.agent {
                match &settings {
                    Ok(s) => permissions(report, scope, s),
                    Err((_, reason, _)) => report.add(
                        "mcp_permissions",
                        scope,
                        if *reason == "absent" {
                            Status::Skipped
                        } else {
                            Status::Unknown
                        },
                        "claude_settings",
                        reason,
                        json!({}),
                        REVIEW,
                    ),
                }
            }
            let finding = match settings {
                Err(f) => f,
                Ok(s) => {
                    let groups = layout::inspect_groups(&s, host);
                    if matches!(groups, Groups::Target(_) | Groups::Drift) {
                        if scope == "user" && *wired {
                            report.add(
                                host.agent,
                                "combined",
                                Status::Warn,
                                "static_layout",
                                "double_wiring",
                                json!({}),
                                "Review overlapping project and user hooks before launching.",
                            );
                        }
                        *wired = true;
                    }
                    match groups {
                        Groups::Absent => (Status::Skipped, "absent", json!({})),
                        Groups::Unknown => (Status::Unknown, "unrecognized_hooks", json!({})),
                        Groups::Drift => (Status::Warn, "group_drift", json!({})),
                        Groups::Target(p) => {
                            let (status, reason, mut facts) = bins.target(&p);
                            let ns = namespace_fact(&s["env"][rb_config::NAMESPACE_ENV], namespace);
                            facts["namespace"] = ns.into();
                            if ns == "different" {
                                (Status::Warn, "namespace_conflict", facts)
                            } else {
                                (status, reason, facts)
                            }
                        }
                    }
                }
            };
            native(report, host.agent, scope, finding);
        }
        if scope == "user" {
            continue;
        }
        let asset = match layout::inspect_omp(dir) {
            Err(e) => unavailable(e),
            Ok(Asset::Target(target)) => bins.target(&target),
            Ok(Asset::Drift) => (Status::Warn, "asset_drift", json!({})),
            Ok(Asset::Stale) => (Status::Warn, "stale_template", json!({})),
            Ok(Asset::Unowned) => (Status::Unknown, "unowned", json!({})),
        };
        native(report, "omp", scope, asset);
        let (status, reason, facts) = match settings(&dir.join(".mcp.json")) {
            Ok(s) => registration(&s, &bins, namespace),
            Err(f) => f,
        };
        report.add(
            "mcp_registration",
            scope,
            status,
            "project_mcp_json",
            reason,
            facts,
            REVIEW,
        );
    }
    let (status, reason, facts) = match env::var_os("RB_OMP_HOOKS_BIN") {
        None => (Status::Skipped, "unset", json!({})),
        Some(path) => (
            Status::Warn,
            "override_present",
            bins.target(Path::new(&path)).2,
        ),
    };
    report.add(
        "omp_override",
        "environment",
        status,
        "environment",
        reason,
        facts,
        REVIEW,
    );
    let full = rb_mcp::tools::full_toolset_enabled();
    report.add(
        "mcp_policy",
        "environment",
        Status::Ok,
        "process",
        if full {
            "full_opt_in"
        } else {
            "default_subset"
        },
        json!({"full":full,"advertised":if full {rb_mcp::tools::tool_definitions().len()} else {rb_mcp::tools::DEFAULT_TOOLS.len()}}),
        "Check the server launch environment separately; restart after policy changes.",
    );
    report.add(
        "mcp_runtime",
        "server",
        Status::Unknown,
        "not_probed",
        "not_tested",
        json!({"environment":"unknown","listing":"unknown","invocation":"unknown"}),
        REVIEW,
    );
}
