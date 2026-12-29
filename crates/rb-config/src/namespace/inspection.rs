//! Evidence for offline project commands. Never serialize a report wholesale:
//! paths, names, pin material and object IDs are not public diagnostics.

use super::{
    default_pins_path, dir_name, explicit_selection, nonblank, project_from_frontmatter,
    repo_config_namespace, select, NamespacePins, Selection, Source, REPO_CONFIG_FILE,
};
use crate::file::read_inspection_file;
use rb_types::Namespace;
use serde::Serialize;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

mod git;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Checkout {
    Worktree,
    Outside,
    Bare,
    Redirected,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Head {
    Valid,
    Invalid,
    Absent,
    Unborn,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Index {
    Clean,
    Absent,
    Staged,
    Deleted,
    Conflicted,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disk {
    Clean,
    Absent,
    Pending,
    Modified,
    Deleted,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pin {
    Missing,
    Unpinned,
    Matched,
    Stale,
    Invalid,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Claim {
    Absent,
    Matching,
    Pinned,
    Rejected,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Eligibility {
    Create,
    Pending,
    Active,
    Blocked(&'static str),
}

/// Retain the bounded store bytes for equality on the publication recheck,
/// without making unrelated pins part of the public report.
#[derive(Default, PartialEq, Eq)]
pub struct PinEvidence {
    unavailable: bool,
    contents: Option<std::sync::Arc<str>>,
    pins: Option<NamespacePins>,
}

impl PinEvidence {
    pub fn load(path: &Path) -> Self {
        match optional_text(path) {
            Ok(Some(text)) => Self {
                pins: toml::from_str(&text).ok(),
                contents: Some(text.into()),
                unavailable: false,
            },
            Ok(None) => Self::default(),
            Err(_) => Self::unavailable(),
        }
    }

    fn unavailable() -> Self {
        Self {
            unavailable: true,
            ..Self::default()
        }
    }
}

/// Compare complete snapshots before publication, not just displayed labels.
#[derive(PartialEq, Eq)]
pub struct ProjectInspection {
    pub root: Option<PathBuf>,
    pub effective: Option<Selection>,
    pub detected: Option<Selection>,
    pub without_flag: Option<Selection>,
    pub flag_active: bool,
    pub env_active: bool,
    pub checkout: Checkout,
    pub head: Head,
    pub index: Index,
    pub disk: Disk,
    pub pin: Pin,
    pub claim: Claim,
    pub committed: Option<Namespace>,
    pub claimed: Option<String>,
    snapshot: Option<git::Snapshot>,
    revision: Option<String>,
    index_entry: Option<String>,
    pin_contents: Option<std::sync::Arc<str>>,
    pinned: Option<String>,
    disk_text: Option<String>,
    staged_matches_disk: bool,
}

impl ProjectInspection {
    pub fn masked(&self) -> bool {
        self.flag_active || self.env_active
    }

    /// Override-free detection if the candidate were committed at the root.
    pub fn projected(&self, name: &str) -> Selection {
        select(Path::new(""), self.root.as_deref(), Some(name), None, None)
    }

    /// The audit must never query a basename guess, global fallback or unknown.
    pub fn probe_namespace(&self) -> Option<&Namespace> {
        let choice = self.effective.as_ref()?;
        match choice.source {
            Source::Flag
            | Source::Environment
            | Source::Committed
            | Source::Pinned
            | Source::Frontmatter => Some(&choice.namespace),
            Source::GitRoot | Source::Cwd | Source::Global => None,
        }
    }

    pub fn blocker(&self) -> Option<&'static str> {
        if self.masked() {
            return Some("clear the namespace flag and environment override before applying");
        }
        if self.checkout != Checkout::Worktree || self.root.as_deref().and_then(dir_name).is_none()
        {
            return Some("use a named physical Git worktree with no redirected Git settings");
        }
        match self.head {
            Head::Unknown | Head::Unborn => {
                return Some("verify a readable local HEAD commit first")
            }
            Head::Invalid => return Some("review the invalid committed identity manually"),
            _ => {}
        }
        if matches!(self.pin, Pin::Invalid | Pin::Unknown | Pin::Stale) {
            return Some("review the unavailable, invalid or stale local namespace pin");
        }
        if self.claim == Claim::Unknown {
            return Some("review unsafe or unreadable frontmatter");
        }
        match (self.head, self.index, self.disk) {
            (Head::Valid, Index::Clean, Disk::Clean) | (Head::Absent, Index::Absent, Disk::Absent | Disk::Pending) => None,
            (Head::Absent, Index::Staged, Disk::Pending) if self.staged_matches_disk => None,
            _ => Some("review conflicting, divergent or unreadable index and worktree identity before applying"),
        }
    }

    /// `encoded` must be the output of `encode_project_name(name)`.
    pub fn eligibility(&self, name: &str, encoded: &str) -> Eligibility {
        if let Some(reason) = self.blocker() {
            return Eligibility::Blocked(reason);
        }
        if self.pinned.as_deref().is_some_and(|pin| pin != name) {
            return Eligibility::Blocked(
                "review the differing local namespace pin before applying",
            );
        }
        match self.disk {
            Disk::Absent => Eligibility::Create,
            Disk::Clean if matches!(&self.committed, Some(Namespace::Project(n)) if n == name) => {
                Eligibility::Active
            }
            Disk::Pending if self.disk_text.as_deref() == Some(encoded) => Eligibility::Pending,
            _ => Eligibility::Blocked(
                "review the existing identity manually; it will not be replaced",
            ),
        }
    }

    /// Open each component without following links and bind the descriptor to
    /// the physical directory inspected before preparing any temporary file.
    pub fn open_root(&self) -> io::Result<File> {
        let root = self.root.as_deref().ok_or(io::ErrorKind::NotFound)?;
        let file = open_directory(root)?;
        if Some(directory_id(&file)?)
            != self.snapshot.as_ref().map(|snapshot| snapshot.directory_id)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(file)
    }
}

fn open_directory(path: &Path) -> io::Result<File> {
    let relative = path
        .strip_prefix("/")
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    let slash = File::open("/")?;
    if relative.as_os_str().is_empty() {
        return Ok(slash);
    }
    crate::anchor_verify::open_relative(&slash, relative, true)
}

#[cfg(unix)]
fn directory_id(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn directory_id(_: &File) -> io::Result<(u64, u64)> {
    Err(io::ErrorKind::Unsupported.into())
}

fn optional_text(path: &Path) -> io::Result<Option<String>> {
    match read_inspection_file(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn nearest(start: &Path, root: &Path) -> io::Result<Option<String>> {
    for dir in start.ancestors().take(128) {
        if let Some(text) = optional_text(&dir.join("CLAUDE.md"))? {
            return Ok(project_from_frontmatter(&text));
        }
        if dir == root {
            return Ok(None);
        }
    }
    Err(io::ErrorKind::InvalidInput.into())
}

pub fn inspect_current(start: &Path, flag: Option<&str>) -> ProjectInspection {
    let env = std::env::var(crate::NAMESPACE_ENV).ok();
    let pins = default_pins_path()
        .map(|path| PinEvidence::load(&path))
        .unwrap_or_else(|_| PinEvidence::unavailable());
    inspect_project(start, flag, env.as_deref(), &pins)
}

/// Inspect the same snapshot with both overrides, without the CLI flag, and
/// with neither. Absent evidence and failed discovery are distinct outcomes.
pub fn inspect_project(
    start: &Path,
    flag: Option<&str>,
    env: Option<&str>,
    pins: &PinEvidence,
) -> ProjectInspection {
    let checkout = git::discover(start);
    let mut report = ProjectInspection {
        checkout: checkout
            .as_ref()
            .err()
            .copied()
            .unwrap_or(Checkout::Worktree),
        root: None,
        snapshot: None,
        revision: None,
        index_entry: None,
        disk_text: None,
        staged_matches_disk: false,
        head: Head::Unknown,
        index: Index::Unknown,
        disk: Disk::Unknown,
        claim: Claim::Absent,
        claimed: None,
        committed: None,
        pin: if pins.unavailable {
            Pin::Unknown
        } else if pins.pins.is_some() {
            Pin::Unpinned
        } else if pins.contents.is_some() {
            Pin::Invalid
        } else {
            Pin::Missing
        },
        pin_contents: pins.contents.clone(),
        pinned: None,
        flag_active: flag.and_then(nonblank).is_some(),
        env_active: env.and_then(nonblank).is_some(),
        effective: None,
        detected: None,
        without_flag: None,
    };
    match checkout {
        Ok((root, snapshot)) => {
            report.snapshot = Some(snapshot);
            report.pinned = pins
                .pins
                .as_ref()
                .and_then(|p| p.pinned(root))
                .map(str::to_owned);
            let pin = report.pinned.as_deref();
            let claim = nearest(start, root);
            let unknown = claim.is_err();
            report.claimed = claim.ok().flatten();
            let claimed = report.claimed.as_deref();
            if let Some(pin) = pin {
                report.pin = if claimed == Some(pin) {
                    Pin::Matched
                } else {
                    Pin::Stale
                };
            }
            let (revision, entry, blob) = git::committed(root);
            report.revision = revision;
            let name = blob
                .as_ref()
                .ok()
                .and_then(|s| s.as_deref())
                .and_then(repo_config_namespace);
            report.head = match &blob {
                Err(()) => Head::Unknown,
                Ok(None) if report.revision.is_none() => Head::Unborn,
                Ok(None) => Head::Absent,
                Ok(Some(_)) if name.is_some() => Head::Valid,
                Ok(Some(_)) => Head::Invalid,
            };
            let fallback = select(start, Some(root), None, claimed, pin);
            // An unreadable pin could authorize a differing claim in ordinary
            // resolution. Do not predict rejection (or a basename) in that case.
            let unknown = unknown
                || (report.pin == Pin::Unknown
                    && claimed.is_some()
                    && fallback.source == Source::GitRoot);
            report.claim = match (unknown, claimed, fallback.source) {
                (true, _, _) => Claim::Unknown,
                (_, None, _) => Claim::Absent,
                (_, _, Source::Frontmatter) => Claim::Matching,
                (_, _, Source::Pinned) => Claim::Pinned,
                _ => Claim::Rejected,
            };
            report.detected = match name.as_deref() {
                Some(name) => Some(select(start, Some(root), Some(name), claimed, pin)),
                None if unknown || report.head == Head::Unknown => None,
                None => Some(fallback),
            };
            report.committed = name.map(Namespace::Project);
            let disk_path = root.join(REPO_CONFIG_FILE);
            let disk = optional_text(&disk_path);
            #[cfg(unix)]
            let mode_matches = {
                use std::os::unix::fs::MetadataExt;
                let expected = entry.as_ref().is_some_and(|e| e.mode == "100755");
                matches!(disk, Ok(Some(_)))
                    && std::fs::symlink_metadata(&disk_path)
                        .is_ok_and(|m| m.is_file() && (m.mode() & 0o100 != 0) == expected)
            };
            #[cfg(not(unix))]
            let mode_matches = false;
            report.disk = match (&disk, &blob) {
                (Ok(None), Ok(None)) => Disk::Absent,
                (Ok(None), Ok(Some(_))) => Disk::Deleted,
                (Ok(Some(_)), Ok(None)) if mode_matches => Disk::Pending,
                (Ok(Some(text)), Ok(Some(old))) if text == old && mode_matches => Disk::Clean,
                (Ok(Some(_)), Ok(Some(_))) => Disk::Modified,
                _ => Disk::Unknown,
            };
            report.disk_text = disk.ok().flatten();
            (report.index, report.index_entry, report.staged_matches_disk) = git::index(
                root,
                entry.as_ref(),
                report.disk_text.as_deref(),
                blob.is_ok(),
            );
            report.root = Some(root.to_owned());
            if report.open_root().is_err() {
                report.checkout = Checkout::Unknown;
                report.detected = None;
            }
        }
        Err(Checkout::Bare | Checkout::Outside) => {
            report.detected = Some(select(start, None, None, None, None))
        }
        Err(_) => report.claim = Claim::Unknown,
    }
    report.without_flag = explicit_selection(None, env).or_else(|| report.detected.clone());
    report.effective = explicit_selection(flag, None).or_else(|| report.without_flag.clone());
    report
}
