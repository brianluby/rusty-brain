#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rb_config::namespace::*;
use rb_types::Namespace;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const TEAM: &str = "namespace = \"team\"\n";
const OTHER: &str = "namespace = \"other\"\n";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("/usr/bin/git")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.org",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?} {:?}", out.stderr);
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

fn init(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
}

fn commit(dir: &Path) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "fixture"]);
}

fn fixture(identity: Option<&str>) -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("original");
    init(&root);
    if let Some(text) = identity {
        fs::write(root.join(REPO_CONFIG_FILE), text).unwrap();
    }
    commit(&root);
    (tmp, root)
}

fn inspect(dir: &Path) -> ProjectInspection {
    inspect_project(dir, None, None, &PinEvidence::default())
}

fn eligibility(report: &ProjectInspection) -> Eligibility {
    report.eligibility("team", TEAM)
}

fn blocked(report: &ProjectInspection) {
    assert!(matches!(eligibility(report), Eligibility::Blocked(_)));
}

#[test]
fn committed_clone_fork_linked_and_nested_use_the_containing_checkout() {
    let (_tmp, root) = fixture(Some(TEAM));
    let parent = root.parent().unwrap();
    for name in ["clone", "fork"] {
        git(parent, &["clone", "--local", "-q", "original", name]);
        let dir = parent.join(name).join("sub");
        fs::create_dir(&dir).unwrap();
        let report = inspect(&dir);
        assert_eq!(report.root.as_deref(), dir.parent());
        assert_eq!(
            report.probe_namespace(),
            Some(&Namespace::Project("team".into()))
        );
    }
    git(&root, &["worktree", "add", "--detach", "-q", "../linked"]);
    let linked = parent.join("linked");
    assert_eq!(eligibility(&inspect(&linked)), Eligibility::Active);
    fs::write(linked.join(REPO_CONFIG_FILE), OTHER).unwrap();
    commit(&linked);
    assert_eq!(
        inspect(&linked).committed,
        Some(Namespace::Project("other".into()))
    );
    assert_eq!(eligibility(&inspect(&root)), Eligibility::Active);
    let inner = root.join("nested");
    init(&inner);
    commit(&inner);
    let report = inspect(&inner);
    assert_eq!(report.root.as_ref(), Some(&inner));
    assert_eq!(
        report.detected.unwrap().namespace.as_db_string(),
        "project:nested"
    );
}

#[test]
fn relative_worktree_links_resolve_from_each_pointer_and_reject_redirects() {
    let (_tmp, root) = fixture(Some(TEAM));
    git(&root, &["config", "worktree.useRelativePaths", "true"]);
    git(&root, &["worktree", "add", "--detach", "-q", "../linked"]);
    let linked = root.with_file_name("linked");
    let child = linked.join("child");
    fs::create_dir(&child).unwrap();
    let dot = linked.join(".git");
    let admin = root.join(".git/worktrees/linked");
    let back = admin.join("gitdir");
    // Older Git ignores useRelativePaths; exercise the same link pair there too.
    let forward = "gitdir: ../original/.git/worktrees/linked\n";
    let reverse = "../../../../linked/.git\n";
    fs::write(&dot, forward).unwrap();
    fs::write(&back, reverse).unwrap();
    let report = inspect(&child);
    assert_eq!(report.root.as_ref(), Some(&linked));
    assert_eq!(eligibility(&report), Eligibility::Active);

    let redirected = || {
        let report = inspect(&child);
        assert_eq!(report.checkout, Checkout::Redirected);
        assert_eq!(report.probe_namespace(), None);
        blocked(&report);
    };
    fs::write(&back, "../../../../original/.git\n").unwrap();
    redirected();
    symlink(&child, linked.join("alias")).unwrap();
    fs::write(&back, "../../../../linked/alias/../.git\n").unwrap();
    redirected();
    fs::write(&back, reverse).unwrap();
    fs::write(&dot, "gitdir: alias/../../original/.git/worktrees/linked\n").unwrap();
    redirected();
    fs::write(&dot, "gitdir: child/../../original/.git/worktrees/linked\n").unwrap();
    assert_eq!(eligibility(&inspect(&child)), Eligibility::Active);
    fs::write(admin.join("commondir"), "../../other\n").unwrap();
    redirected();
}

#[test]
fn outside_bare_unborn_and_broken_head_are_not_verified_absence() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let outside = inspect(&dir);
    assert_eq!(outside.checkout, Checkout::Outside);
    assert_eq!(outside.detected.as_ref().unwrap().source, Source::Cwd);
    assert_eq!(outside.probe_namespace(), None);
    blocked(&outside);
    git(&dir, &["init", "--bare", "-q", "bare"]);
    let bare = inspect(&dir.join("bare"));
    assert_eq!(bare.checkout, Checkout::Bare);
    blocked(&bare);
    let root = dir.join("empty");
    init(&root);
    let unborn = inspect(&root);
    assert_eq!(unborn.head, Head::Unborn);
    assert_eq!(unborn.detected.as_ref().unwrap().source, Source::GitRoot);
    blocked(&unborn);
    fs::write(
        root.join(".git/HEAD"),
        "1111111111111111111111111111111111111111\n",
    )
    .unwrap();
    let broken = inspect(&root);
    assert_eq!(broken.head, Head::Unknown);
    assert_eq!(broken.detected, None);
    blocked(&broken);
}

#[test]
fn masking_and_divergence_are_independent_and_do_not_mutate_git() {
    let (_tmp, root) = fixture(Some(TEAM));
    let path = root.join(REPO_CONFIG_FILE);
    fs::write(&path, OTHER).unwrap();
    let state =
        || [".git/config", ".git/index", ".git/HEAD"].map(|p| fs::read(root.join(p)).unwrap());
    let before = state();
    let report = inspect_project(
        &root,
        Some(" global "),
        Some("environment"),
        &PinEvidence::default(),
    );
    assert_eq!(state(), before);
    assert!(report.flag_active && report.env_active && report.masked());
    assert_eq!(report.effective.as_ref().unwrap().source, Source::Flag);
    assert_eq!(
        report.probe_namespace().unwrap().as_db_string(),
        "project:global"
    );
    assert_eq!(
        report
            .without_flag
            .as_ref()
            .unwrap()
            .namespace
            .as_db_string(),
        "project:environment"
    );
    assert_eq!(
        report.detected.as_ref().unwrap().namespace.as_db_string(),
        "project:team"
    );
    assert_eq!(
        report.projected("next").namespace.as_db_string(),
        "project:next"
    );
    assert_eq!(
        (report.head, report.index, report.disk),
        (Head::Valid, Index::Clean, Disk::Modified)
    );
    blocked(&report);
    git(&root, &["add", REPO_CONFIG_FILE]);
    let staged = inspect(&root);
    assert_eq!(staged.index, Index::Staged);
    assert_eq!(staged.committed, report.committed);
    blocked(&staged);
    fs::remove_file(&path).unwrap();
    assert_eq!(inspect(&root).disk, Disk::Deleted);
    git(&root, &["add", "-u"]);
    let deleted = inspect(&root);
    assert_eq!(deleted.index, Index::Deleted);
    blocked(&deleted);
    let oid = git(&root, &["rev-parse", "HEAD:.rusty-brain.toml"]);
    let mut child = Command::new("/usr/bin/git")
        .env_clear()
        .current_dir(&root)
        .args(["update-index", "--index-info"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write as _;
    writeln!(
        child.stdin.take().unwrap(),
        "100644 {oid} 2\t{REPO_CONFIG_FILE}"
    )
    .unwrap();
    assert!(child.wait().unwrap().success());
    let conflict = inspect(&root);
    assert_eq!(conflict.index, Index::Conflicted);
    assert_eq!(conflict.committed, report.committed);
    blocked(&conflict);
}

#[test]
fn pending_requires_exact_generated_bytes_in_worktree_and_any_index_entry() {
    let (_tmp, root) = fixture(None);
    fs::write(root.join("unrelated"), "dirty").unwrap();
    let start = inspect_project(&root, Some("  "), Some(""), &PinEvidence::default());
    assert!(!start.masked());
    assert_eq!(start.probe_namespace(), None);
    assert_eq!(eligibility(&start), Eligibility::Create);
    let masked = inspect_project(&root, None, Some("team"), &PinEvidence::default());
    blocked(&masked);
    let path = root.join(REPO_CONFIG_FILE);
    fs::write(&path, "namespace='team'").unwrap();
    blocked(&inspect(&root));
    fs::write(&path, TEAM).unwrap();
    assert_eq!(eligibility(&inspect(&root)), Eligibility::Pending);
    git(&root, &["add", REPO_CONFIG_FILE]);
    let staged = inspect(&root);
    assert_eq!(
        (staged.head, staged.index, staged.disk),
        (Head::Absent, Index::Staged, Disk::Pending)
    );
    assert_eq!(staged.detected, start.detected);
    assert_eq!(eligibility(&staged), Eligibility::Pending);
    fs::remove_file(&path).unwrap();
    blocked(&inspect(&root));
    fs::write(&path, OTHER).unwrap();
    git(&root, &["add", REPO_CONFIG_FILE]);
    fs::write(&path, TEAM).unwrap();
    blocked(&inspect(&root));
    commit(&root);
    let active = inspect(&root);
    assert_eq!((active.index, active.disk), (Index::Clean, Disk::Clean));
    assert_eq!(eligibility(&active), Eligibility::Active);
}

#[test]
fn pin_is_path_and_value_bound_and_nearest_file_stops_the_walk() {
    let (_tmp, root) = fixture(None);
    let sub = root.join("src");
    fs::create_dir(&sub).unwrap();
    fs::write(root.join("CLAUDE.md"), "---\nproject: team\n---").unwrap();
    let path = sub.join("CLAUDE.md");
    let store = root.parent().unwrap().join("pins");
    let report = || inspect_project(&sub, None, None, &PinEvidence::load(&store));
    assert_eq!(report().pin, Pin::Missing);
    let mut pins = NamespacePins::default();
    pins.insert(&sub, "team");
    pins.save_to(&store).unwrap();
    let ignored = report();
    assert_eq!(
        (ignored.claim, ignored.pin),
        (Claim::Rejected, Pin::Unpinned)
    );
    assert_eq!(ignored.probe_namespace(), None);
    pins.insert(&root, "team");
    pins.save_to(&store).unwrap();
    let accepted = report();
    assert_eq!(
        (accepted.claim, accepted.pin),
        (Claim::Pinned, Pin::Matched)
    );
    assert_eq!(
        accepted.probe_namespace().unwrap().as_db_string(),
        "project:team"
    );
    assert!(matches!(
        accepted.eligibility("other", OTHER),
        Eligibility::Blocked(_)
    ));
    fs::write(&path, "---\nproject: changed\n---").unwrap();
    let stale = report();
    assert_eq!((stale.claim, stale.pin), (Claim::Rejected, Pin::Stale));
    blocked(&stale);
    fs::write(&path, "# heading").unwrap();
    let absent = report();
    assert_eq!(absent.claim, Claim::Absent);
    assert_eq!(absent.detected.unwrap().source, Source::GitRoot);
    fs::write(&store, "not toml").unwrap();
    fs::write(&path, "---\nproject: original\n---").unwrap();
    let invalid = report();
    assert_eq!(
        (invalid.pin, invalid.claim),
        (Pin::Invalid, Claim::Matching)
    );
    assert_eq!(
        invalid.detected.as_ref().unwrap().source,
        Source::Frontmatter
    );
    blocked(&invalid);
    fs::remove_file(&path).unwrap();
    assert_eq!(report().detected.unwrap().source, Source::GitRoot);
}

#[test]
fn unsafe_special_and_oversized_inputs_never_supply_a_prefix_or_a_pin() {
    let (_tmp, root) = fixture(Some("namespace = ["));
    let invalid = inspect(&root);
    assert_eq!(invalid.head, Head::Invalid);
    assert_eq!(invalid.detected.as_ref().unwrap().source, Source::GitRoot);
    blocked(&invalid);
    let path = root.join(REPO_CONFIG_FILE);
    fs::write(&path, "namespace = ''").unwrap();
    commit(&root);
    assert_eq!(inspect(&root).head, Head::Invalid);
    fs::write(&path, format!("{TEAM}#{}", "x".repeat(1024 * 1024))).unwrap();
    commit(&root);
    let too_large = inspect(&root);
    assert_eq!(
        (too_large.head, too_large.disk),
        (Head::Unknown, Disk::Unknown)
    );
    assert_eq!(too_large.detected, None);
    blocked(&too_large);
    fs::remove_file(&path).unwrap();
    commit(&root);
    let outside = root.parent().unwrap().join("external");
    fs::write(&outside, TEAM).unwrap();
    symlink(&outside, &path).unwrap();
    let linked = inspect(&root);
    assert_eq!(linked.disk, Disk::Unknown);
    blocked(&linked);
    commit(&root);
    assert_eq!(inspect(&root).head, Head::Unknown);
    fs::remove_file(&path).unwrap();
    commit(&root);
    let _socket = std::os::unix::net::UnixListener::bind(&path).unwrap();
    assert_eq!(inspect(&root).disk, Disk::Unknown);
    fs::remove_file(&path).unwrap();
    let claim = root.join("CLAUDE.md");
    symlink(&outside, &claim).unwrap();
    let bad_claim = inspect(&root);
    assert_eq!(bad_claim.claim, Claim::Unknown);
    assert_eq!(bad_claim.detected, None);
    blocked(&bad_claim);
    fs::remove_file(&claim).unwrap();
    fs::write(
        &claim,
        format!("---\nproject: original\n---\n{}", "x".repeat(1024 * 1024)),
    )
    .unwrap();
    assert_eq!(inspect(&root).claim, Claim::Unknown);
    fs::remove_file(&claim).unwrap();
    let pins = root.join("pins");
    symlink(&outside, &pins).unwrap();
    let unsafe_pins = inspect_project(&root, None, None, &PinEvidence::load(&pins));
    assert_eq!(unsafe_pins.pin, Pin::Unknown);
    blocked(&unsafe_pins);
    fs::remove_file(&pins).unwrap();
    fs::write(&pins, format!("[pins]\n#{}", "x".repeat(1024 * 1024))).unwrap();
    let excessive = inspect_project(&root, None, None, &PinEvidence::load(&pins));
    assert_eq!(excessive.pin, Pin::Unknown);
    blocked(&excessive);
}

#[test]
fn no_path_git_helpers_redirects_or_lazy_fetch() {
    let (_tmp, root) = fixture(Some(TEAM));
    let marker = root.join("trap-ran");
    let trap = root.join("git");
    fs::write(
        &trap,
        format!("#!/bin/sh\n: > '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&trap, fs::Permissions::from_mode(0o755)).unwrap();
    git(&root, &["config", "core.fsmonitor", trap.to_str().unwrap()]);
    git(
        &root,
        &["config", "filter.bad.clean", trap.to_str().unwrap()],
    );
    fs::write(root.join(".gitattributes"), "* filter=bad\n").unwrap();
    for redirected in [false, true] {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.env_clear()
            .current_dir(&root)
            .env("PATH", &root)
            .env("HOME", &root)
            .env("XDG_STATE_HOME", &root)
            .env("RUSTY_BRAIN_NAMESPACE", "env")
            .env("RB_FIXTURE_CHILD", "1")
            .args(["--exact", "isolated_inspection"]);
        if redirected {
            cmd.env("GIT_DIR", root.join(".git"));
        }
        assert!(cmd.status().unwrap().success());
    }
    let oid = git(&root, &["rev-parse", "HEAD:.rusty-brain.toml"]);
    fs::remove_file(root.join(".git/objects").join(&oid[..2]).join(&oid[2..])).unwrap();
    git(&root, &["config", "remote.origin.promisor", "true"]);
    git(
        &root,
        &[
            "config",
            "remote.origin.url",
            &format!("ext::{}", trap.display()),
        ],
    );
    git(&root, &["config", "protocol.ext.allow", "always"]);
    git(
        &root,
        &["config", "remote.origin.uploadpack", trap.to_str().unwrap()],
    );
    let missing = inspect(&root);
    assert_eq!(missing.head, Head::Unknown);
    assert_eq!(missing.probe_namespace(), None);
    blocked(&missing);
    assert!(!marker.exists());
}

#[test]
fn isolated_inspection() {
    if std::env::var_os("RB_FIXTURE_CHILD").is_none() {
        return;
    }
    let report = inspect_current(&std::env::current_dir().unwrap(), None);
    assert_eq!(report.effective.unwrap().source, Source::Environment);
    if std::env::var_os("GIT_DIR").is_some() {
        assert_eq!(report.checkout, Checkout::Redirected);
        assert_eq!(report.detected, None);
    } else {
        assert_eq!(report.detected.unwrap().source, Source::Committed);
    }
}

#[test]
fn redirected_loose_objects_and_packs_never_supply_identity() {
    let (_tmp, root) = fixture(Some(TEAM));
    let objects = root.join(".git/objects");
    let oid = git(&root, &["rev-parse", "HEAD:.rusty-brain.toml"]);
    let fanout = objects.join(&oid[..2]);
    let outside = root.with_file_name("external");
    let check_redirect = |path: &Path| {
        fs::rename(path, &outside).unwrap();
        symlink(&outside, path).unwrap();
        let report = inspect(&root);
        assert_eq!(report.detected, None);
        assert_eq!(report.probe_namespace(), None);
        blocked(&report);
        fs::remove_file(path).unwrap();
        fs::rename(&outside, path).unwrap();
    };
    check_redirect(&fanout);
    check_redirect(&fanout.join(&oid[2..]));
    git(&root, &["repack", "-ad"]);
    assert_eq!(eligibility(&inspect(&root)), Eligibility::Active);
    for extension in ["pack", "idx"] {
        let file = fs::read_dir(objects.join("pack"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|ext| ext == extension))
            .unwrap();
        check_redirect(&file);
    }
}

#[test]
fn unavailable_pin_only_obscures_a_differing_claim() {
    let (_tmp, root) = fixture(None);
    let store = root.with_file_name("external-pins");
    let mut pins = NamespacePins::default();
    pins.insert(&root, "team");
    pins.save_to(&store).unwrap();
    let link = root.with_file_name("pins");
    symlink(&store, &link).unwrap();
    let inspect = || inspect_project(&root, Some("flag"), None, &PinEvidence::load(&link));
    let path = root.join("CLAUDE.md");
    fs::write(&path, "---\nproject: team\n---\n").unwrap();
    let ambiguous = inspect();
    assert_eq!(ambiguous.pin, Pin::Unknown);
    assert_eq!(ambiguous.claim, Claim::Unknown);
    assert_eq!(ambiguous.detected, None);
    assert_eq!(ambiguous.without_flag, None);
    assert_eq!(ambiguous.effective.as_ref().unwrap().source, Source::Flag);
    fs::write(&path, "---\nproject: original\n---\n").unwrap();
    assert_eq!(inspect().detected.unwrap().source, Source::Frontmatter);
    fs::write(&path, "---\nproject: team\n---\n").unwrap();
    fs::write(root.join(REPO_CONFIG_FILE), OTHER).unwrap();
    commit(&root);
    let known = inspect();
    assert_eq!(known.claim, Claim::Unknown);
    assert_eq!(
        known.detected.unwrap().namespace,
        Namespace::Project("other".into())
    );
}

#[test]
fn publication_snapshot_tracks_index_branch_and_pin_drift() {
    let (_tmp, root) = fixture(None);
    let store = root.with_file_name("local-pins");
    let report = || inspect_project(&root, None, None, &PinEvidence::load(&store));
    let initial = report();
    git(&root, &["checkout", "-q", "-b", "other-branch"]);
    let switched = report();
    assert!(initial != switched);
    fs::write(root.join("unrelated"), "dirty").unwrap();
    assert!(switched == report());
    git(&root, &["add", "unrelated"]);
    let staged = report();
    assert!(switched != staged);
    assert_eq!(eligibility(&staged), Eligibility::Create);
    fs::write(&store, "[pins]\n").unwrap();
    let pins = report();
    fs::write(&store, "[pins]\n# changed\n").unwrap();
    assert!(pins != report());
}

#[test]
fn replace_refs_cannot_silently_disagree_with_ordinary_resolution() {
    let (_tmp, root) = fixture(Some(TEAM));
    fs::write(root.join(REPO_CONFIG_FILE), OTHER).unwrap();
    commit(&root);
    git(&root, &["replace", "-f", "HEAD", "HEAD~1"]);
    let replaced = inspect(&root);
    assert_eq!(replaced.detected, None);
    assert_eq!(replaced.probe_namespace(), None);
    blocked(&replaced);
}

#[test]
fn compound_git_headers_cannot_redirect_inspection() {
    let (_tmp, root) = fixture(Some(TEAM));
    for name in ["config", "config.worktree"] {
        let path = root.join(".git").join(name);
        let base = fs::read_to_string(&path).unwrap_or_default();
        for extra in [
            "[core] [include]\npath = ../external-config",
            "[core][includeIf \"gitdir:**\"]\npath = ../external-config",
            "[remote \"branch]name\"]\t[core]\nworktree = .",
            "[core] [core] worktree = .",
        ] {
            fs::write(&path, format!("{base}\n{extra}\n")).unwrap();
            let report = inspect(&root);
            assert_eq!(report.checkout, Checkout::Redirected, "{name}: {extra}");
            assert!(report.probe_namespace().is_none());
            blocked(&report);
        }
        fs::write(
            &path,
            format!("{base}\n[remote \"branch]name\"] # [include]\n"),
        )
        .unwrap();
        assert_eq!(eligibility(&inspect(&root)), Eligibility::Active);
    }
}

#[test]
fn hidden_git_redirects_and_executable_changes_are_not_clean() {
    let (_tmp, root) = fixture(Some(TEAM));
    let file = root.join(REPO_CONFIG_FILE);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    let changed = inspect(&root);
    assert_eq!(changed.disk, Disk::Modified);
    blocked(&changed);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let common = root.join(".git/commondir");
    fs::write(&common, ".\n").unwrap();
    assert_eq!(inspect(&root).checkout, Checkout::Redirected);
    fs::remove_file(common).unwrap();
    git(&root, &["config", "core.worktree", root.to_str().unwrap()]);
    assert_eq!(inspect(&root).checkout, Checkout::Redirected);
    git(&root, &["config", "--unset", "core.worktree"]);
    git(&root, &["config", "include.path", "../external-git-config"]);
    assert_eq!(inspect(&root).checkout, Checkout::Redirected);
    git(&root, &["config", "--unset", "include.path"]);
    let head = root.join(".git/HEAD");
    let original = fs::read_to_string(&head).unwrap();
    let branch = root
        .join(".git")
        .join(original.trim().strip_prefix("ref: ").unwrap());
    let external = root.with_file_name("external-ref");
    fs::rename(&branch, &external).unwrap();
    symlink(external, branch).unwrap();
    assert_eq!(inspect(&root).checkout, Checkout::Redirected);
}

#[test]
fn redirected_or_replaced_roots_and_changed_snapshots_cannot_publish() {
    let (_tmp, root) = fixture(None);
    let initial = inspect(&root);
    assert!(initial.open_root().is_ok());
    commit(&root);
    let changed = inspect(&root);
    assert!(changed != initial);
    let old = root.with_file_name("old");
    fs::rename(&root, &old).unwrap();
    symlink(&old, &root).unwrap();
    assert!(initial.open_root().is_err());
    blocked(&inspect(&root));
    fs::remove_file(&root).unwrap();
    fs::create_dir(&root).unwrap();
    assert!(initial.open_root().is_err());
    symlink(old.join(".git"), root.join(".git")).unwrap();
    assert_eq!(inspect(&root).checkout, Checkout::Redirected);
    fs::remove_file(root.join(".git")).unwrap();
    fs::write(root.join(".git"), "gitdir: ../old/.git\n").unwrap();
    assert_eq!(inspect(&root).checkout, Checkout::Redirected);
    git(&old, &["config", "core.worktree", root.to_str().unwrap()]);
    assert_eq!(inspect(&old).checkout, Checkout::Redirected);
}
