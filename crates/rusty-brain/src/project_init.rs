//! Offline preview and create-only publication of a repository identity.

use crate::cli::{Cli, Command};
use anyhow::{bail, ensure, Result};
use rb_config::namespace::{
    encode_project_name, inspect_current, Checkout, Eligibility, Head, ProjectInspection,
    Selection, REPO_CONFIG_FILE,
};
use rb_types::Namespace;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;

// Only display names, never paths, raw configuration or a command built
// from repo content. Compare the originals, not these bounded labels.
fn display_scope(ns: &Namespace) -> String {
    match ns {
        Namespace::Global => "global".into(),
        Namespace::Project(name)
            if name.len() <= 128
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_-. '’\"".contains(c))
                && rb_redact::redact(name) == *name =>
        {
            format!("project:{name}")
        }
        _ => "project:[redacted]".into(),
    }
}

fn selection(value: Option<&Selection>) -> Value {
    match value {
        Some(s) => json!({"scope":display_scope(&s.namespace), "source":s.source}),
        None => json!({"scope":null, "source":"unknown"}),
    }
}

fn comparison(
    input: String,
    other: Option<&Namespace>,
    current: Option<&Selection>,
    proposed: Option<&Selection>,
    historical: bool,
) -> Value {
    let risk = |selection: Option<&Selection>| match (other, selection) {
        (Some(ns), Some(s)) => match (historical, ns == &s.namespace) {
            (true, true) => "same_project",
            (true, false) => "possibly_stranded",
            (false, true) => "possible_sharing",
            (false, false) => "possible_split",
        },
        _ => "unknown",
    };
    json!({"input":input, "scope":other.map(display_scope), "current":risk(current),
        "proposed":proposed.map(|s| risk(Some(s)))})
}

fn comparisons(
    here: &ProjectInspection,
    proposal: Option<&Selection>,
    paths: &[PathBuf],
    previous: &[String],
) -> Vec<Value> {
    let mut roots = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for (i, path) in paths.iter().enumerate() {
        let other = path
            .canonicalize()
            .ok()
            .filter(|p| p.is_dir())
            .map(|dir| inspect_current(&dir, None));
        if let Some(root) = other.as_ref().and_then(|o| o.root.as_ref()) {
            if Some(root) == here.root.as_ref() || !roots.insert(root.clone()) {
                continue;
            }
        }
        let other = other
            .as_ref()
            .filter(|o| {
                o.checkout == Checkout::Worktree && !matches!(o.head, Head::Unknown | Head::Unborn)
            })
            .and_then(|o| o.detected.as_ref())
            .map(|s| &s.namespace);
        rows.push(comparison(
            format!("compare {}", i + 1),
            other,
            here.detected.as_ref(),
            proposal,
            false,
        ));
    }
    for (i, old) in previous.iter().enumerate() {
        rows.push(comparison(
            format!("previous-name {}", i + 1),
            Some(&Namespace::Project(old.clone())),
            here.detected.as_ref(),
            proposal,
            true,
        ));
    }
    rows
}

pub(crate) fn run(cli: &Cli) -> Result<()> {
    let Command::Init {
        project: true,
        name,
        apply,
        compare,
        previous_name,
        ..
    } = &cli.command
    else {
        bail!("expected init --project");
    };
    ensure!(
        compare.len() <= 16 && previous_name.len() <= 16,
        "supply at most 16 --compare and 16 --previous-name inputs"
    );
    for old in previous_name {
        ensure!(
            !old.trim().is_empty()
                && !old.contains([':', '/', '\\'])
                && !old.contains(char::is_control),
            "--previous-name requires a bare historical project name, not a path or scope"
        );
    }
    let encoded = name
        .as_deref()
        .map(|name| {
            let text = encode_project_name(name).map_err(anyhow::Error::msg)?;
            ensure!(
                rb_redact::redact(name) == name,
                "choose a non-secret project name"
            );
            Ok::<_, anyhow::Error>(text)
        })
        .transpose()?;
    let cwd = std::env::current_dir()
        .map_err(|_| anyhow::anyhow!("cannot inspect the current directory"))?;
    let inspect = || inspect_current(&cwd, cli.namespace.as_deref());
    let here = inspect();
    let proposal = name.as_deref().map(|name| here.projected(name));
    let rows = comparisons(&here, proposal.as_ref(), compare, previous_name);
    let coverage = if rows.iter().any(|row| row["current"] == "unknown") {
        "limited: unknown comparison evidence; check supplied paths and identities manually"
    } else if rows.is_empty() {
        "limited: no other checkouts or previous names compared"
    } else {
        "limited to explicit inputs; not a store inventory or a uniqueness check"
    };
    let stranded = here
        .detected
        .as_ref()
        .zip(proposal.as_ref())
        .is_some_and(|(a, b)| a.namespace != b.namespace);
    let mut blocker = here.blocker();
    let mut decision = "preview";
    let mut next = "Review this checkout and supply --name NAME to preview a post-commit project.";
    let mut uncertain = false;
    if let (Some(name), Some(encoded)) = (name, encoded) {
        match here.eligibility(name, &encoded) {
            Eligibility::Blocked(reason) => blocker = Some(reason),
            Eligibility::Active => {
                decision = "active";
                next = "Already active; check each client's environment and restart MCP after changes.";
            }
            Eligibility::Pending => {
                decision = "pending";
                next = "Review the pending file and commit manually to activate; re-preview each checkout and restart MCP.";
            }
            Eligibility::Create if !apply => {
                decision = "would_create";
                next = "Review affected scopes and verify original-namespace backups before --apply; activation requires a manual commit.";
            }
            Eligibility::Create => {
                match publish(
                    &here,
                    encoded.as_bytes(),
                    |mut file| file.write_all(encoded.as_bytes()),
                    inspect,
                    File::sync_all,
                ) {
                    Ok(()) => {
                        decision = "created_pending";
                        next = "Review the new file and commit manually to activate; re-preview each checkout and restart MCP.";
                    }
                    Err(Publication::Refused(reason)) => blocker = Some(reason),
                    Err(Publication::Uncertain) => {
                        uncertain = true;
                        blocker = Some("publication uncertain: file may exist; do not retry or remove it automatically");
                    }
                }
            }
        }
    }
    if blocker.is_some() {
        decision = if uncertain { "uncertain" } else { "blocked" };
        next = if here.masked() {
            "Clear --namespace and RUSTY_BRAIN_NAMESPACE and preview again before applying."
        } else {
            "Inspect the checkout, pins and target manually; resolve the blocker and preview again."
        };
    }
    let post_commit_effective = if here.masked() {
        here.effective.as_ref()
    } else {
        proposal.as_ref()
    };
    let report = json!({
        "decision":decision, "target":REPO_CONFIG_FILE, "target_base":"worktree_root",
        "effective":selection(here.effective.as_ref()), "detected":selection(here.detected.as_ref()),
        "flag_override":here.flag_active, "env_override":here.env_active, "masked":here.masked(),
        "post_commit":proposal.as_ref().map(|s| selection(Some(s))),
        "post_commit_effective":proposal.as_ref().map(|_| selection(post_commit_effective)),
        "global_fallback":here.detected.as_ref().is_some_and(|s| s.namespace == Namespace::Global),
        "checkout":here.checkout, "head":here.head, "index":here.index, "disk":here.disk,
        "evidence_at":"inspection_before_any_write",
        "pin":here.pin, "claim":here.claim,
        "blockers":blocker.into_iter().collect::<Vec<_>>(), "next_action":next,
        "possibly_stranded":stranded, "comparisons":rows, "coverage":coverage,
        "impact":"Only a valid identity committed at HEAD activates. No memories moved. A fork can share a project unintentionally; decide which checkouts belong together. Different names may leave history behind. Check each client's Git, directory and environment separately.",
        "cutover":"Verify backups under the original namespaces before switching. Restart MCP and check hooks from each session directory. Roll back only an unchanged new untracked file, or undo staging or revert manually. Select the previous project with --namespace OLD. Separate trust domains need protected stores, sockets and OS access isolation."
    });
    if cli.json {
        println!("{report}");
    } else {
        print_text(&report);
    }
    if *apply && blocker.is_some() {
        bail!("project apply {decision}; {}", next);
    }
    if here.checkout == Checkout::Unknown {
        bail!("could not verify checkout; inspect the Git environment");
    }
    Ok(())
}

fn print_text(report: &Value) {
    fn show(v: &Value) -> &str {
        v.as_str().unwrap_or("unknown")
    }
    println!(
        "Project: {} (worktree root: {REPO_CONFIG_FILE})",
        show(&report["decision"])
    );
    for (key, title) in [
        ("effective", "Effective"),
        ("detected", "Without overrides"),
        ("post_commit", "After manual commit without overrides"),
        (
            "post_commit_effective",
            "After manual commit with current overrides",
        ),
    ] {
        let item = &report[key];
        if !item.is_null() {
            println!(
                "{title}: {} ({})",
                show(&item["scope"]),
                show(&item["source"])
            );
        }
    }
    println!(
        "--namespace: {}; RUSTY_BRAIN_NAMESPACE: {}; masked: {}; global fallback: {}",
        report["flag_override"],
        report["env_override"],
        report["masked"],
        report["global_fallback"]
    );
    println!("At inspection: checkout: {}; HEAD: {}; index: {}; disk: {}; CLAUDE.md claim: {}; local pin: {}",
        show(&report["checkout"]),show(&report["head"]),show(&report["index"]),show(&report["disk"]),show(&report["claim"]),show(&report["pin"]));
    for reason in report["blockers"].as_array().into_iter().flatten() {
        println!("Blocked: {}", show(reason));
    }
    println!("{}", show(&report["impact"]));
    if report["possibly_stranded"] == true {
        println!("History may be stranded under the current project after commit.");
    }
    for row in report["comparisons"].as_array().into_iter().flatten() {
        println!(
            "{}: {}; current: {}; proposed: {}",
            show(&row["input"]),
            show(&row["scope"]),
            show(&row["current"]),
            row["proposed"].as_str().unwrap_or("not proposed")
        );
    }
    println!(
        "Coverage: {}\nCutover: {}\nNext: {}",
        show(&report["coverage"]),
        show(&report["cutover"]),
        show(&report["next_action"])
    );
}

#[derive(Debug)]
enum Publication {
    Refused(&'static str),
    Uncertain,
}

#[cfg(unix)]
fn same_entry(directory: &File, name: &std::ffi::CStr, held: &File) -> bool {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    let Ok(metadata) = held.metadata() else {
        return false;
    };
    let mut entry = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the descriptor and basename are live, and only success initializes stat.
    #[allow(unsafe_code)]
    unsafe {
        if libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            entry.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        ) != 0
        {
            return false;
        }
        let entry = entry.assume_init();
        entry.st_dev as i128 == metadata.dev() as i128 && entry.st_ino == metadata.ino()
    }
}

#[cfg(unix)]
fn intact(file: &File, expected: &[u8]) -> bool {
    use std::os::unix::fs::{FileExt, MetadataExt};
    // The encoded form of a 128-byte name fits here even with TOML escaping.
    let mut bytes = [0u8; 1024];
    let Some(contents) = bytes.get_mut(..expected.len()) else {
        return false;
    };
    file.read_exact_at(contents, 0).is_ok()
        && contents == expected
        && file.metadata().is_ok_and(|m| {
            m.len() == expected.len() as u64 && m.nlink() == 1 && m.mode() & 0o077 == 0
        })
}

#[cfg(unix)]
fn publish(
    original: &ProjectInspection,
    expected: &[u8],
    write: impl FnOnce(&File) -> io::Result<()>,
    inspect: impl FnOnce() -> ProjectInspection,
    sync_dir: impl FnOnce(&File) -> io::Result<()>,
) -> Result<(), Publication> {
    use std::ffi::CString;
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;
    use Publication::{Refused, Uncertain};

    const CHANGED: &str =
        "checkout, pin evidence or prepared identity changed; inspect again before applying";
    const PREPARE: &str = "could not prepare a private file; check worktree permissions and space";
    const CLEANUP: &str =
        "private staging entry changed or could not be removed; inspect the worktree manually";
    let root = original.open_root().map_err(|_| Refused(CHANGED))?;
    let dir = root.as_raw_fd();
    let target = CString::new(REPO_CONFIG_FILE).map_err(|_| Refused(PREPARE))?;
    // Keep the source name out of the shared directory. All access to it,
    // including cleanup after a parent swap, is relative to the held private dir.
    let mut nonce = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut nonce))
        .map_err(|_| Refused(PREPARE))?;
    let name = CString::new(format!(
        ".rusty-brain-init.{:032x}",
        u128::from_ne_bytes(nonce)
    ))
    .map_err(|_| Refused(PREPARE))?;
    // SAFETY: the open root and NUL-terminated basename outlive both calls.
    // No symlink traversal, no adoption of a failed descriptor.
    #[allow(unsafe_code)]
    let staging = unsafe {
        if libc::mkdirat(dir, name.as_ptr(), 0o700) != 0 {
            return Err(Refused(PREPARE));
        }
        let fd = libc::openat(
            dir,
            name.as_ptr(),
            libc::O_DIRECTORY | libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        );
        if fd < 0 {
            return Err(Refused(CLEANUP));
        }
        File::from_raw_fd(fd)
    };
    // SAFETY: geteuid takes no arguments and has no preconditions.
    #[allow(unsafe_code)]
    let uid = unsafe { libc::geteuid() };
    if !staging
        .metadata()
        .is_ok_and(|m| m.uid() == uid && m.mode() & 0o077 == 0)
    {
        return Err(Refused(CLEANUP));
    }
    let stage = staging.as_raw_fd();
    let remove_stage = || {
        // SAFETY: only remove the empty private directory; never traverse a
        // replacement or recursively delete unexpected contents.
        #[allow(unsafe_code)]
        let removed = same_entry(&root, &name, &staging)
            && unsafe { libc::unlinkat(dir, name.as_ptr(), libc::AT_REMOVEDIR) == 0 };
        removed
    };
    let flags = libc::O_RDWR | libc::O_CLOEXEC | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
    // SAFETY: the private directory and basename remain live, with mode
    // promoted to C int. Adopt only a freshly created descriptor.
    #[allow(unsafe_code)]
    let file = unsafe {
        let fd = libc::openat(stage, target.as_ptr(), flags, 0o600 as libc::c_int);
        if fd < 0 {
            return Err(Refused(if remove_stage() { PREPARE } else { CLEANUP }));
        }
        File::from_raw_fd(fd)
    };
    let linked = (|| {
        write(&file)
            .and_then(|()| file.sync_all())
            .map_err(|_| Refused(PREPARE))?;
        if inspect() != *original
            || original.open_root().is_err()
            || !same_entry(&root, &name, &staging)
            || !intact(&file, expected)
            || !same_entry(&staging, &target, &file)
        {
            return Err(Refused(CHANGED));
        }
        // SAFETY: both descriptors and the basename remain live. Link from the
        // held private directory only; no symlink following or replacement.
        #[allow(unsafe_code)]
        let result = unsafe { libc::linkat(stage, target.as_ptr(), dir, target.as_ptr(), 0) };
        if result != 0 {
            return Err(Refused(
                "cannot publish without replacement; check the target and hard-link support",
            ));
        }
        Ok(())
    })();
    // SAFETY: only unlink our verified entry inside the private staging dir.
    // Never unlink the public target, even on ambiguous failure.
    #[allow(unsafe_code)]
    let removed = same_entry(&staging, &target, &file)
        && unsafe { libc::unlinkat(stage, target.as_ptr(), 0) == 0 }
        && remove_stage();
    if linked.is_err() && !removed {
        return Err(Refused(CLEANUP));
    }
    linked?;
    if sync_dir(&root).is_err()
        || !removed
        || original.open_root().is_err()
        || !intact(&file, expected)
        || !same_entry(&root, &target, &file)
    {
        return Err(Uncertain);
    }
    Ok(())
}

#[cfg(not(unix))]
fn publish(
    _: &ProjectInspection,
    _: &[u8],
    _: impl FnOnce(&File) -> io::Result<()>,
    _: impl FnOnce() -> ProjectInspection,
    _: impl FnOnce(&File) -> io::Result<()>,
) -> Result<(), Publication> {
    Err(Publication::Refused(
        "safe publication is unavailable on this platform",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use rb_config::namespace::{inspect_project, PinEvidence};
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::process::Command;

    const BODY: &[u8] = b"namespace = \"team\"\n";

    fn git(root: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("checkout");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["commit", "--allow-empty", "-qm", "base"]);
        (temp, root)
    }

    fn inspect(root: &Path) -> ProjectInspection {
        inspect_project(root, None, None, &PinEvidence::load(&root.join("pins")))
    }

    fn temp_entry(root: &Path) -> Option<PathBuf> {
        fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".rusty-brain-init.")
            })
    }

    #[test]
    fn root_head_index_and_pins_must_still_match_before_link() {
        for change in ["root", "symlink", "head", "index", "pins"] {
            let (temp, root) = fixture();
            let original = inspect(&root);
            assert!(matches!(
                original.eligibility("team", std::str::from_utf8(BODY).unwrap()),
                Eligibility::Create
            ));
            let moved = temp.path().join("moved");
            let result = publish(
                &original,
                BODY,
                |mut f| {
                    f.write_all(BODY)?;
                    match change {
                        "root" | "symlink" => {
                            fs::rename(&root, &moved)?;
                            if change == "root" {
                                fs::create_dir(&root)?;
                            } else {
                                symlink(&moved, &root)?;
                            }
                        }
                        "head" => git(&root, &["commit", "--allow-empty", "-qm", "changed"]),
                        "index" => {
                            fs::write(root.join(REPO_CONFIG_FILE), BODY)?;
                            git(&root, &["add", REPO_CONFIG_FILE]);
                            fs::remove_file(root.join(REPO_CONFIG_FILE))?;
                        }
                        _ => fs::write(root.join("pins"), "[pins]\n")?,
                    }
                    Ok(())
                },
                || inspect(&root),
                File::sync_all,
            );
            assert!(matches!(result, Err(Publication::Refused(_))), "{change}");
            for dir in [&root, &moved].into_iter().filter(|p| p.exists()) {
                assert!(!dir.join(REPO_CONFIG_FILE).exists());
                assert!(temp_entry(dir).is_none());
            }
        }
    }

    #[test]
    fn racing_target_or_temporary_symlink_is_not_overwritten_or_removed() {
        for change in ["winner", "symlink", "temp"] {
            let (temp, root) = fixture();
            let original = inspect(&root);
            let target = root.join(REPO_CONFIG_FILE);
            let other = temp.path().join("private");
            fs::write(&other, "private").unwrap();
            let result = publish(
                &original,
                BODY,
                |mut f| f.write_all(BODY),
                || {
                    let fresh = inspect(&root);
                    match change {
                        "winner" => fs::write(&target, "winner").unwrap(),
                        "symlink" => symlink(&other, &target).unwrap(),
                        _ => {
                            let path = temp_entry(&root).unwrap().join(REPO_CONFIG_FILE);
                            fs::remove_file(&path).unwrap();
                            symlink(&other, path).unwrap();
                        }
                    }
                    fresh
                },
                File::sync_all,
            );
            assert!(matches!(result, Err(Publication::Refused(_))));
            assert_eq!(fs::read_to_string(&other).unwrap(), "private");
            if change == "temp" {
                assert!(temp_entry(&root)
                    .unwrap()
                    .join(REPO_CONFIG_FILE)
                    .is_symlink());
                assert!(!target.exists());
            } else {
                assert!(temp_entry(&root).is_none());
                if change == "winner" {
                    assert_eq!(fs::read_to_string(&target).unwrap(), "winner");
                } else {
                    assert!(target.is_symlink());
                }
            }
        }
    }

    #[test]
    fn staging_directory_replacement_is_never_used_or_cleaned() {
        use std::os::unix::fs::MetadataExt;
        let (temp, root) = fixture();
        let original = inspect(&root);
        let moved = temp.path().join("moved");
        let result = publish(
            &original,
            BODY,
            |mut f| f.write_all(BODY),
            || {
                let fresh = inspect(&root);
                let stage = temp_entry(&root).unwrap();
                assert_eq!(stage.metadata().unwrap().mode() & 0o077, 0);
                fs::rename(&stage, &moved).unwrap();
                fs::create_dir(&stage).unwrap();
                fs::write(stage.join(REPO_CONFIG_FILE), b"other writer").unwrap();
                fresh
            },
            File::sync_all,
        );
        assert!(matches!(result, Err(Publication::Refused(_))));
        assert!(!root.join(REPO_CONFIG_FILE).exists());
        assert!(!moved.join(REPO_CONFIG_FILE).exists());
        assert_eq!(
            fs::read(temp_entry(&root).unwrap().join(REPO_CONFIG_FILE)).unwrap(),
            b"other writer"
        );
    }

    #[test]
    fn in_place_changes_before_publication_never_become_a_successful_identity() {
        use std::os::unix::fs::FileExt;
        let (_temp, root) = fixture();
        let target = root.join(REPO_CONFIG_FILE);
        for change in ["truncate", "modify", "append"] {
            let original = inspect(&root);
            let retained = std::cell::OnceCell::new();
            let result = publish(
                &original,
                BODY,
                |mut f| {
                    f.write_all(BODY)?;
                    retained.set(f.try_clone()?).unwrap();
                    Ok(())
                },
                || {
                    let fresh = inspect(&root);
                    let held = retained.get().unwrap();
                    match change {
                        "truncate" => held.set_len(0).unwrap(),
                        "modify" => held.write_all_at(b"evil", 13).unwrap(),
                        _ => held.write_all_at(b"extra", BODY.len() as u64).unwrap(),
                    }
                    fresh
                },
                File::sync_all,
            );
            assert!(matches!(result, Err(Publication::Refused(_))), "{change}");
            assert!(!target.exists());
            assert!(temp_entry(&root).is_none());
        }
    }

    #[test]
    fn in_place_change_or_replacement_during_directory_sync_is_uncertain() {
        for replaced in [false, true] {
            let (_temp, root) = fixture();
            let original = inspect(&root);
            let target = root.join(REPO_CONFIG_FILE);
            let result = publish(
                &original,
                BODY,
                |mut f| f.write_all(BODY),
                || inspect(&root),
                |root_dir| {
                    if replaced {
                        fs::remove_file(&target)?;
                    }
                    fs::write(&target, b"namespace = \"evil\"\n")?;
                    root_dir.sync_all()
                },
            );
            assert!(matches!(result, Err(Publication::Uncertain)));
            assert_eq!(fs::read(&target).unwrap(), b"namespace = \"evil\"\n");
            assert!(temp_entry(&root).is_none());
        }
    }

    #[test]
    fn partial_write_is_private_but_late_sync_failure_preserves_destination() {
        let (_temp, root) = fixture();
        let target = root.join(REPO_CONFIG_FILE);
        let original = inspect(&root);
        let result = publish(
            &original,
            BODY,
            |mut f| {
                f.write_all(b"partial")?;
                assert!(!target.exists());
                Err(io::Error::other("write failed"))
            },
            || inspect(&root),
            File::sync_all,
        );
        assert!(matches!(result, Err(Publication::Refused(_))));
        assert!(!target.exists());
        assert!(temp_entry(&root).is_none());
        let result = publish(
            &original,
            BODY,
            |mut f| f.write_all(BODY),
            || inspect(&root),
            |_| Err(io::Error::other("sync failed")),
        );
        assert!(matches!(result, Err(Publication::Uncertain)));
        assert_eq!(fs::read(&target).unwrap(), BODY);
        assert!(temp_entry(&root).is_none());
    }
}
