//! Local plumbing only. Never run status, checkout filters, a remote helper,
//! or an executable found through the caller's PATH.

use super::{directory_id, open_directory, optional_text, Checkout, Index, REPO_CONFIG_FILE};
use crate::git_proc::inspection_git;
use crate::namespace::MAX_NAMESPACE_FILE_BYTES;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

const META_LIMIT: u64 = 16 * 1024;

fn probe(root: &Path, args: &[&str], limit: u64) -> Option<String> {
    match inspection_git(root, args, limit)? {
        (0, out) => String::from_utf8(out).ok(),
        _ => None,
    }
}

fn line(root: &Path, args: &[&str]) -> Option<String> {
    let mut out = probe(root, args, META_LIMIT)?;
    (out.pop() == Some('\n') && !out.contains(['\n', '\r'])).then_some(out)
}

fn coordinates_redirected() -> bool {
    [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
        "GIT_NAMESPACE",
        "GIT_CONFIG",
        "GIT_PREFIX",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_GRAFT_FILE",
        "GIT_QUARANTINE_PATH",
        "GIT_ATTR_SOURCE",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_REPLACE_REF_BASE",
        "GIT_SHALLOW_FILE",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some())
}

/// The base is already physical. Check any descent erased by `..` before
/// popping it; the caller checks the surviving path without following links.
fn link_path(base: &Path, target: &str) -> Option<PathBuf> {
    if target.is_empty() || target.len() as u64 > META_LIMIT || target.contains(['\r', '\n']) {
        return None;
    }
    let mut path = base.to_owned();
    let mut descended = false;
    let mut budget = META_LIMIT;
    for component in Path::new(target).components() {
        if component == Component::ParentDir {
            if descended {
                // Bound repeated walks of a long prefix in hostile metadata.
                budget = budget.checked_sub(path.as_os_str().len() as u64)?;
                open_directory(&path).ok()?;
                descended = false;
            }
            if !path.pop() {
                return None;
            }
        } else {
            path.push(component.as_os_str());
            descended = true;
        }
    }
    Some(path)
}

/// A linked worktree's pointer and its administrative back-pointer must agree.
/// A standalone gitfile pointing at another checkout is not equivalent.
fn linked_directory(dot: &Path) -> Option<PathBuf> {
    let text = optional_text(dot).ok()??;
    let target = text
        .strip_prefix("gitdir: ")?
        .trim_end_matches(['\r', '\n']);
    let dir = link_path(dot.parent()?, target)?;
    if dir.parent()?.file_name()? != "worktrees" {
        return None;
    }
    open_directory(&dir).ok()?;
    let backlink = optional_text(&dir.join("gitdir")).ok()??;
    let backlink = backlink.trim_end_matches(['\r', '\n']);
    if !backlink.ends_with("/.git") || link_path(&dir, backlink)? != dot {
        return None;
    }
    let common = optional_text(&dir.join("commondir")).ok()??;
    (common.trim_end_matches(['\r', '\n']) == "../..").then_some(dir)
}

/// Git can open a loose object (including an intermediate tree) or a pack
/// before it reports the OID. Check directory-entry types, never file contents,
/// before launching Git. Bound the total work even with hostile fanout.
fn safe_objects(objects: &Path) -> io::Result<()> {
    const ENTRY_LIMIT: usize = 16_384;
    fn check(dir: &Path, depth: u8, remaining: &mut usize) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            *remaining = remaining.checked_sub(1).ok_or(io::ErrorKind::InvalidData)?;
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_file() {
                continue;
            }
            if !kind.is_dir() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let name = entry.file_name();
            let name = name.as_encoded_bytes();
            let descend = match depth {
                0 => {
                    matches!(name, b"info" | b"pack")
                        || (name.len() == 2 && name.iter().all(u8::is_ascii_hexdigit))
                }
                1 => matches!(name, b"commit-graphs" | b"multi-pack-index.d"),
                _ => false,
            };
            if descend {
                check(&entry.path(), depth + 1, remaining)?;
            }
        }
        Ok(())
    }
    let mut remaining = ENTRY_LIMIT;
    check(objects, 0, &mut remaining)
}

fn safe_metadata(git: &Path, common: &Path) -> bool {
    if git == common && !matches!(optional_text(&git.join("commondir")), Ok(None)) {
        return false;
    }
    for path in [git.join("config.worktree"), common.join("config")] {
        let Ok(text) = optional_text(&path) else {
            return false;
        };
        // Reject includes and worktree overrides before Git setup can read
        // additional files or change directory, even for same-root aliases.
        if text.is_some_and(|text| {
            text.lines().any(|line| {
                let mut line = line.trim_start_matches('\u{feff}').trim_start();
                if let Some(section) = line.strip_prefix('[') {
                    if section
                        .trim_start()
                        .get(..7)
                        .is_some_and(|s| s.eq_ignore_ascii_case("include"))
                    {
                        return true;
                    }
                    // Git accepts adjacent headers. A quoted subsection can
                    // contain ']', so only an unquoted bracket ends the header.
                    let mut quoted = false;
                    let mut chars = section.chars();
                    loop {
                        match chars.next() {
                            Some('\\') if quoted => {
                                chars.next();
                            }
                            Some('"') => quoted = !quoted,
                            Some(']') if !quoted => break,
                            Some(_) => (),
                            None => return true,
                        }
                    }
                    line = chars.as_str().trim_start();
                    if line.starts_with('[') {
                        return true;
                    }
                }
                line.split([' ', '\t', '='])
                    .next()
                    .is_some_and(|key| key.eq_ignore_ascii_case("worktree"))
            })
        }) {
            return false;
        }
    }
    let Ok(Some(head)) = optional_text(&git.join("HEAD")) else {
        return false;
    };
    if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        if !reference.starts_with("refs/heads/") {
            return false;
        }
        match optional_text(&common.join(reference)) {
            Ok(Some(oid)) if valid_oid(oid.trim_end()) => {}
            Ok(None) => {}
            _ => return false,
        }
    }
    for path in [git.join("index"), common.join("packed-refs")] {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return false,
        }
    }
    for path in [common.join("objects"), common.join("refs")] {
        if open_directory(&path).is_err() {
            return false;
        }
    }
    let objects = common.join("objects");
    safe_objects(&objects).is_ok()
        && matches!(fs::symlink_metadata(objects.join("info/alternates")), Err(err) if err.kind() == io::ErrorKind::NotFound)
}

#[derive(PartialEq, Eq)]
pub(super) struct Snapshot {
    pub directory_id: (u64, u64),
    git_dir: PathBuf,
    head: String,
    index: Option<(u64, u64, u64, std::time::SystemTime)>,
}

fn index_stamp(path: &Path) -> io::Result<Option<(u64, u64, u64, std::time::SystemTime)>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() => Ok(Some((m.dev(), m.ino(), m.len(), m.modified()?))),
            Ok(_) => Err(io::ErrorKind::InvalidData.into()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn is_bare_candidate(path: &Path) -> bool {
    ["HEAD", "objects", "refs"]
        .iter()
        .all(|p| fs::symlink_metadata(path.join(p)).is_ok())
}

pub(super) fn discover(start: &Path) -> Result<(&Path, Snapshot), Checkout> {
    if coordinates_redirected() {
        return Err(Checkout::Redirected);
    }
    open_directory(start).map_err(|_| Checkout::Unknown)?;
    for root in start.ancestors().take(128) {
        let dot = root.join(".git");
        let meta = match fs::symlink_metadata(&dot) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if is_bare_candidate(root) {
                    if !safe_metadata(root, root) {
                        return Err(Checkout::Redirected);
                    }
                    return match line(start, &["rev-parse", "--is-bare-repository"]).as_deref() {
                        Some("true") => Err(Checkout::Bare),
                        _ => Err(Checkout::Unknown),
                    };
                }
                if root.parent().is_none() {
                    return match inspection_git(
                        start,
                        &["rev-parse", "--is-inside-work-tree"],
                        META_LIMIT,
                    ) {
                        Some((128, out)) if out.is_empty() => Err(Checkout::Outside),
                        _ => Err(Checkout::Unknown),
                    };
                }
                continue;
            }
            Err(_) => return Err(Checkout::Unknown),
        };
        let linked;
        let (git, common) = if meta.is_dir() {
            (&dot, dot.as_path())
        } else if meta.is_file() {
            linked = linked_directory(&dot).ok_or(Checkout::Redirected)?;
            (
                &linked,
                linked
                    .parent()
                    .and_then(Path::parent)
                    .ok_or(Checkout::Redirected)?,
            )
        } else {
            return Err(Checkout::Redirected);
        };
        if !safe_metadata(git, common) {
            return Err(Checkout::Redirected);
        }
        let directory = open_directory(root).map_err(|_| Checkout::Unknown)?;
        let id = directory_id(&directory).map_err(|_| Checkout::Unknown)?;
        let top = line(start, &["rev-parse", "--show-toplevel"]).ok_or(Checkout::Unknown)?;
        if Path::new(&top) != root || top.trim() != top {
            return Err(Checkout::Redirected);
        }
        // The ordinary resolver honors replacement refs. Disabling replacements
        // protects raw probes, but with any active we cannot predict parity.
        match probe(
            root,
            &[
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                "refs/replace/",
            ],
            META_LIMIT,
        )
        .as_deref()
        {
            Some("") => {}
            Some(_) => return Err(Checkout::Redirected),
            None => return Err(Checkout::Unknown),
        }
        let snapshot = Snapshot {
            directory_id: id,
            git_dir: git.to_owned(),
            head: crate::file::read_inspection_file(&git.join("HEAD"))
                .map_err(|_| Checkout::Unknown)?,
            index: index_stamp(&git.join("index")).map_err(|_| Checkout::Unknown)?,
        };
        return Ok((root, snapshot));
    }
    Err(Checkout::Unknown)
}

fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

fn unborn(root: &Path) -> bool {
    let Some(reference) = line(root, &["symbolic-ref", "--quiet", "HEAD"]) else {
        return false;
    };
    reference.starts_with("refs/heads/")
        && matches!(
            inspection_git(
                root,
                &["show-ref", "--verify", "--quiet", &reference],
                META_LIMIT
            ),
            Some((1, _))
        )
}

#[derive(PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) mode: String,
    oid: String,
}

fn entry(mode: &str, oid: &str) -> Option<Entry> {
    (matches!(mode, "100644" | "100755") && valid_oid(oid)).then(|| Entry {
        mode: mode.to_owned(),
        oid: oid.to_owned(),
    })
}

fn record(raw: &str) -> Option<(&str, &str, &str)> {
    let (info, path) = raw.split_once('\t')?;
    if path != REPO_CONFIG_FILE {
        return None;
    }
    let (mode, rest) = info.split_once(' ')?;
    let (second, third) = rest.split_once(' ')?;
    Some((mode, second, third))
}

fn tree_entry(root: &Path, rev: &str) -> Result<Option<Entry>, ()> {
    let out = probe(
        root,
        &["ls-tree", "-z", rev, "--", REPO_CONFIG_FILE],
        META_LIMIT,
    )
    .ok_or(())?;
    if out.is_empty() {
        return Ok(None);
    }
    let (mode, kind, oid) = record(out.strip_suffix('\0').ok_or(())?).ok_or(())?;
    if kind != "blob" {
        return Err(());
    }
    entry(mode, oid).map(Some).ok_or(())
}

fn blob(root: &Path, entry: &Entry) -> Option<String> {
    probe(
        root,
        &["cat-file", "blob", &entry.oid],
        MAX_NAMESPACE_FILE_BYTES,
    )
}

pub(super) fn committed(
    root: &Path,
) -> (Option<String>, Option<Entry>, Result<Option<String>, ()>) {
    let Some(rev) =
        line(root, &["rev-parse", "--verify", "HEAD^{commit}"]).filter(|s| valid_oid(s))
    else {
        return (None, None, if unborn(root) { Ok(None) } else { Err(()) });
    };
    match tree_entry(root, &rev) {
        Ok(Some(entry)) => {
            let text = blob(root, &entry).map(Some).ok_or(());
            (Some(rev), Some(entry), text)
        }
        Ok(None) => (Some(rev), None, Ok(None)),
        Err(()) => (Some(rev), None, Err(())),
    }
}

pub(super) fn index(
    root: &Path,
    head: Option<&Entry>,
    disk: Option<&str>,
    known: bool,
) -> (Index, Option<String>, bool) {
    let Some(out) = probe(
        root,
        &["ls-files", "--stage", "-z", "--", REPO_CONFIG_FILE],
        META_LIMIT,
    ) else {
        return (Index::Unknown, None, false);
    };
    let state = if out.is_empty() {
        if head.is_some() {
            Index::Deleted
        } else {
            Index::Absent
        }
    } else if let Some((mode, oid, stage)) =
        out.split_once('\0').and_then(|(first, _)| record(first))
    {
        match stage {
            "1" | "2" | "3" => Index::Conflicted,
            "0" if out.ends_with('\0') && !out[..out.len() - 1].contains('\0') => {
                let Some(index) = entry(mode, oid) else {
                    return (Index::Unknown, Some(out), false);
                };
                if Some(&index) == head {
                    Index::Clean
                } else if !known {
                    Index::Unknown
                } else {
                    let Some(text) = blob(root, &index) else {
                        return (Index::Unknown, Some(out), false);
                    };
                    return (
                        Index::Staged,
                        Some(out),
                        index.mode == "100644" && Some(text.as_str()) == disk,
                    );
                }
            }
            _ => Index::Unknown,
        }
    } else {
        Index::Unknown
    };
    (state, Some(out), false)
}
