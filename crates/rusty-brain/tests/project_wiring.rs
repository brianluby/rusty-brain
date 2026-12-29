#![cfg(unix)]
#![allow(clippy::unwrap_used)]
use rb_config::layout::{self, CLAUDE, CODEX, GEMINI};
use serde_json::{json, Value};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn write(path: &Path, content: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}
fn inspect(root: &Path, full: &str) -> Value {
    inspect_with(root, full, Path::new(env!("CARGO_BIN_EXE_rusty-brain")))
}
fn inspect_with(root: &Path, full: &str, cli: &Path) -> Value {
    let out = Command::new(cli)
        .env_clear()
        .current_dir(root)
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env(
            "PATH",
            std::env::join_paths([root.join("shadow"), root.join("bin")]).unwrap(),
        )
        .env("RB_MCP_FULL_TOOLSET", full)
        .env("RB_OMP_HOOKS_BIN", root.join("bin/rusty-brain-hooks"))
        .args([
            "--namespace",
            "project-name",
            "--json",
            "doctor",
            "--project",
        ])
        .output()
        .unwrap();
    for stream in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains("SECRET"));
    }
    assert!(!root.join("trap").exists());
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["checks"].take()
}
fn check<'a>(checks: &'a Value, name: &str, scope: &str) -> &'a Value {
    checks
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == name && v["scope"] == scope)
        .unwrap()
}
#[test]
fn renamed_cli_compares_itself_not_the_stale_sibling() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let stale = root.join("bin/rusty-brain");
    write(&stale, "#!/bin/sh\n: > trap");
    fs::set_permissions(stale, fs::Permissions::from_mode(0o700)).unwrap();
    let trusted = root.join("bin/rb-current");
    let exe = env!("CARGO_BIN_EXE_rusty-brain");
    if fs::hard_link(exe, &trusted).is_err() {
        fs::copy(exe, &trusted).unwrap();
    }
    let checks = inspect_with(&root, "0", &trusted);
    assert_eq!(
        check(&checks, "binary", "rusty-brain")["reason"],
        "binary_skew"
    );
}

#[test]
fn permissions_require_matching_default_tools() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let all = rb_mcp::tools::DEFAULT_TOOLS.map(|tool| format!("mcp__rusty-brain__{tool}"));
    for (entries, status, reason) in [
        (json!([]), "skipped", "absent"),
        (json!(["Bash"]), "skipped", "absent"),
        (json!([all[0], all[0]]), "warn", "incomplete_allowlist"),
        (json!(all), "ok", "explicit_allowlist"),
    ] {
        write(
            &root.join(CLAUDE.file),
            json!({"permissions":{"allow":entries}}).to_string(),
        );
        let checks = inspect(&root, "0");
        let finding = check(&checks, "mcp_permissions", "launch");
        assert_eq!(finding["status"], status);
        assert_eq!(finding["reason"], reason);
    }
}

#[test]
fn passive_discovery_does_not_trust_versions_or_run_commands() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for bin in [
        "rusty-brain",
        "rusty-brain-hooks",
        "rusty-brain-install",
        "git",
        "claude",
        "gemini",
        "codex",
        "omp",
        "opencode",
        "hermes",
    ] {
        write(&root.join("shadow").join(bin), "not executable");
        let path = root.join("bin").join(bin);
        write(
            &path,
            format!("#!/bin/sh\n: > trap\necho {}\n", env!("CARGO_PKG_VERSION")),
        );
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for host in [CLAUDE, CODEX, GEMINI] {
        let mut settings = json!({"hooks":{}});
        for &event in host.events {
            let mut group = json!({"rusty-brain":true,"hooks":[{"type":"command","command":format!("'{}' --agent {}",root.join("bin/rusty-brain-hooks").display(),host.agent)}]});
            if event == host.tool {
                group["matcher"] = "*".into();
            }
            settings["hooks"][event] = json!([group]);
        }
        write(&root.join(host.file), settings.to_string());
        write(&root.join("home").join(host.file), settings.to_string());
    }
    let checks = inspect(&root, "TRUE");
    let cli = check(&checks, "binary", "rusty-brain");
    assert_eq!(cli["status"], "warn");
    assert_eq!(cli["facts"]["comparison"], "different");
    assert_eq!(cli["facts"]["shadow"], true);
    assert_eq!(cli["facts"]["features"], "unknown");
    for cap in rb_agents::agent_capabilities() {
        let facts = &check(&checks, "capability", cap.agent)["facts"];
        assert_eq!(
            facts["adapter"],
            format!("{:?}", cap.adapter_status).to_lowercase()
        );
        for (name, level) in [
            ("capture", cap.capture),
            ("retrieval", cap.retrieval),
            ("config", cap.config),
        ] {
            assert_eq!(facts[name], format!("{level:?}").to_lowercase());
        }
        assert_eq!(facts["delivery"], "unknown");
    }
    for host in [CLAUDE, GEMINI, CODEX] {
        for scope in ["launch", "user"] {
            assert_eq!(check(&checks, host.agent, scope)["reason"], "static_match");
        }
        assert_eq!(
            check(&checks, host.agent, "combined")["reason"],
            "double_wiring"
        );
    }
    assert_eq!(check(&checks, "omp", "launch")["reason"], "absent");
    assert_eq!(
        check(&checks, "omp_override", "environment")["status"],
        "warn"
    );
    assert_eq!(
        check(&checks, "mcp_policy", "environment")["facts"]["full"],
        true
    );
    // Root may execute a regular file with any execute bit set.
    // SAFETY: geteuid takes no arguments and has no preconditions.
    #[allow(unsafe_code)]
    let mode = if unsafe { libc::geteuid() } == 0 {
        0o600
    } else {
        0o601
    };
    fs::set_permissions(
        root.join("bin/rusty-brain-hooks"),
        fs::Permissions::from_mode(mode),
    )
    .unwrap();
    let checks = inspect(&root, "0");
    assert_eq!(
        check(&checks, "binary", "rusty-brain-hooks")["reason"],
        "path_missing"
    );
    assert_eq!(
        check(&checks, "installer_hooks", "projection")["facts"]["target"],
        "not_executable"
    );
    assert_eq!(
        check(&checks, "codex", "launch")["reason"],
        "target_not_executable"
    );
    fs::remove_file(root.join("bin/rusty-brain-hooks")).unwrap();
    let checks = inspect(&root, "no");
    assert_eq!(
        check(&checks, "codex", "launch")["reason"],
        "target_missing"
    );
}
#[test]
fn launch_and_git_root_are_separate_and_unreadable_is_not_absent() {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let launch = root.join("nested");
    fs::create_dir(&launch).unwrap();
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture",
        ],
    ] {
        assert!(Command::new("git")
            .args(args)
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
    }
    let target = root.join("SECRET");
    write(&target, "#!/bin/sh\n: > trap");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
    let body = layout::OMP_SOURCE.replace(
        layout::HOOKS_DECLARATION,
        &format!("const INSTALLED_HOOKS_BINARY = {};", json!(target)),
    );
    write(
        &root.join(layout::OMP_FILE),
        format!(
            "// rusty-brain-owned-asset:v1 sha256={:x}\n{body}",
            Sha256::digest(&body)
        ),
    );
    write(&launch.join(CLAUDE.file), vec![b' '; 1024 * 1024 + 1]);
    std::os::unix::fs::symlink(&root, launch.join(".gemini")).unwrap();
    let checks = inspect(&launch, "1");
    assert_eq!(check(&checks, "omp", "launch")["reason"], "absent");
    assert_eq!(check(&checks, "omp", "git_root")["reason"], "static_match");
    for agent in ["claude-code", "gemini"] {
        assert_eq!(
            check(&checks, agent, "launch")["reason"],
            "unsafe_or_unreadable"
        );
    }
    assert_eq!(
        check(&checks, "mcp_policy", "environment")["facts"]["advertised"],
        rb_mcp::tools::tool_definitions().len()
    );
}

#[test]
fn explicit_stdio_flag_wins_over_entry_environment() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    write(&root.join(".mcp.json"),json!({"mcpServers":{"rusty-brain":{"command":"rusty-brain","args":["--namespace","SECRET","mcp"],"env":{"RUSTY_BRAIN_NAMESPACE":"project-name"}}}}).to_string());
    let checks = inspect(&root, "0");
    assert_eq!(
        check(&checks, "mcp_registration", "launch")["reason"],
        "namespace_conflict"
    );
}

#[test]
fn mcp_is_not_permission_or_native_wiring() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    write(
        &root.join(CLAUDE.file),
        json!({"permissions":{"allow":["mcp__rusty-brain__recall"]}}).to_string(),
    );
    write(&root.join(".mcp.json"),json!({"mcpServers":{"rusty-brain":{"command":"rusty-brain","args":["mcp"],"env":{"RUSTY_BRAIN_NAMESPACE":"SECRET"}}}}).to_string());
    write(&root.join(GEMINI.file), "{SECRET");
    write(&root.join(layout::OMP_FILE), "// SECRET");
    let mut settings = json!({"hooks":{}});
    for &event in CODEX.events {
        let mut group = json!({"rusty-brain":true,"hooks":[{"type":"command","command":"SECRET; : > trap --agent codex"}]});
        if event == CODEX.tool {
            group["matcher"] = "*".into();
        }
        settings["hooks"][event] = json!([group]);
    }
    write(&root.join(CODEX.file), settings.to_string());
    let checks = inspect(&root, "yes");
    assert_eq!(check(&checks, "claude-code", "launch")["reason"], "absent");
    assert_eq!(check(&checks, "gemini", "launch")["reason"], "malformed");
    assert_eq!(check(&checks, "codex", "launch")["status"], "unknown");
    assert_eq!(
        check(&checks, "mcp_permissions", "launch")["facts"]["defaults"],
        1
    );
    assert_eq!(
        check(&checks, "mcp_registration", "launch")["facts"]["namespace"],
        "different"
    );
    assert_eq!(
        check(&checks, "mcp_policy", "environment")["facts"]["advertised"],
        6
    );
    assert_eq!(check(&checks, "mcp_runtime", "server")["status"], "unknown");
}
