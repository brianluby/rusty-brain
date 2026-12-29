//! Explicit logger registration is not proof of standalone plugin discovery.
#![allow(clippy::unwrap_used)]

use assert_cmd::Command;
use predicates::str::contains;
use std::fs;

#[test]
fn opencode_is_deferred_without_mutating_project_or_global_config() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let config = project.path().join("opencode.json");
    let user = r#"{"plugin":["./.opencode/plugin/user.mjs"]}"#;
    fs::write(&config, user).unwrap();
    for global in [false, true] {
        for args in [
            &["install", "--dry-run"][..],
            &["install"],
            &["status"],
            &["uninstall", "--dry-run"],
            &["uninstall"],
        ] {
            let mut command = Command::cargo_bin("rusty-brain-install").unwrap();
            command
                .current_dir(project.path())
                .env("HOME", home.path())
                .env("XDG_CONFIG_HOME", home.path())
                .env("PATH", home.path())
                .arg("--json")
                .args(args)
                .args(["--agents", "opencode"]);
            if global {
                command.arg("--global");
            }
            command
                .assert()
                .success()
                .stdout(contains("E_INSTALL_AGENT_DEFERRED"));
            assert_eq!(fs::read_to_string(&config).unwrap(), user);
            assert_eq!(fs::read_dir(project.path()).unwrap().count(), 1);
            assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
        }
    }
}
