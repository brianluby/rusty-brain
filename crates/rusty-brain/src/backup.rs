//! Local operator commands. Never ask a daemon to open a client-provided file.
use crate::export::{write_portable, ExportFilters, ExportFormat};
use anyhow::{ensure, Context, Result};
use rb_store::{RecoverySnapshot, SnapshotReader};
use rb_types::{content_hash, Namespace};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

/// An explicit socket can refer to a different store. Never silently export
/// the local default instead of what the user's running daemon is serving.
pub async fn check_source(socket: &Path, db: &Path, ns: &Namespace) -> Result<Option<(u64, u64)>> {
    let probe = async {
        let mut client = match rb_proto::Client::connect(socket, ns.clone()).await {
            Ok(client) => client,
            Err(e)
                if matches!(
                    e.io_kind(),
                    Some(io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
                ) =>
            {
                return Ok(None)
            }
            Err(e) => return Err(e.into()),
        };
        let (stats, _, _) = client.stats(None).await?;
        let expected = db.canonicalize()?;
        let metadata = expected.metadata()?;
        let identity = stats.db_file_identity.context("daemon does not report its database identity; upgrade and restart it before backup or recovery")?;
        ensure!(
            Path::new(&stats.db_path).canonicalize()? == expected
                && identity == (metadata.dev(), metadata.ino()),
            "daemon and configured backup database differ"
        );
        Ok(Some(identity))
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), probe).await?
}

fn open_reader(db: &Path, expected: Option<(u64, u64)>) -> Result<SnapshotReader> {
    let reader = SnapshotReader::open(db)?;
    if let Some(expected) = expected {
        ensure!(
            reader.file_identity()? == expected,
            "daemon and open backup database differ"
        );
    }
    Ok(reader)
}

fn owned(md: &fs::Metadata) -> bool {
    // SAFETY: geteuid has no arguments or failure mode.
    #[allow(unsafe_code)]
    let uid = unsafe { libc::geteuid() };
    md.uid() == uid && md.mode() & 0o077 == 0
}

fn private_dir(path: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => File::open(path.parent().context("missing backup parent")?)?.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let md = path.symlink_metadata()?;
    ensure!(
        md.is_dir() && owned(&md),
        "backup directory must be a private, owner-only directory: {}",
        path.display()
    );
    Ok(())
}

fn private_file(path: &Path) -> Result<File> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let md = file.metadata()?;
    ensure!(
        md.is_file() && owned(&md),
        "trusted recovery requires a regular, owner-only file (0600)"
    );
    Ok(file)
}

fn root(db: &Path) -> Result<PathBuf> {
    Ok(db
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .join("backups"))
}
fn bucket(db: &Path, site: &str, ns: &Namespace) -> Result<PathBuf> {
    let db_hash = content_hash(db.canonicalize()?.as_os_str().as_encoded_bytes());
    Ok(root(db)?.join(format!(
        "{site}-{db_hash}-{}",
        content_hash(ns.as_db_string().as_bytes())
    )))
}

pub fn export(
    db: &Path,
    expected: Option<(u64, u64)>,
    ns: &Namespace,
    filters: &ExportFilters,
    format: ExportFormat,
) -> Result<()> {
    let mut stage = tempfile::tempfile()?;
    write_portable(&open_reader(db, expected)?, ns, filters, format, &mut stage)?;
    stage.rewind()?;
    let mut stdout = io::stdout().lock();
    io::copy(&mut stage, &mut stdout)?;
    stdout.flush()?;
    Ok(())
}

fn verify(file: &mut File, ns: &Namespace, site: &str) -> Result<usize> {
    file.rewind()?;
    let dir = tempfile::tempdir()?;
    let snapshot = RecoverySnapshot::read(BufReader::new(file), ns, &dir.path().join("check.db"))?;
    ensure!(snapshot.site_id() == site, "snapshot source changed");
    Ok(snapshot.count())
}

// Portable files cannot carry an envelope. Put their content receipt in
// the atomically published name, never infer ownership from a prefix.
fn portable_digest(file: &mut File) -> Result<String> {
    use sha2::{Digest, Sha256};
    file.rewind()?;
    let mut hash = Sha256::new();
    io::copy(file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

// Names reserve serials even when damaged. Only verified contents count for retention.
fn backup_name(name: &str) -> Option<(u64, &str, Option<&str>)> {
    let (serial, suffix) = name.strip_prefix("backup-")?.split_once('.')?;
    if serial.len() != 20 || !serial.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sequence = serial.parse().ok()?;
    if suffix == "json" {
        return Some((sequence, suffix, None));
    }
    let (digest, ext) = suffix.split_once('.')?;
    (matches!(ext, "md" | "csv") && rb_types::is_content_hash(digest)).then_some((
        sequence,
        ext,
        Some(digest),
    ))
}

fn entries(dir: &Path, extension: &str, retain: bool) -> Result<(u64, Vec<PathBuf>)> {
    let mut last = 0;
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some((sequence, ext, _)) = name.to_str().and_then(backup_name) else {
            continue;
        };
        if ext != extension || !entry.file_type()?.is_file() {
            continue;
        }
        last = last.max(sequence);
        if retain {
            files.push(entry.path());
        }
    }
    // Fixed-width serials are the first variable part of every filename.
    files.sort_unstable_by(|a, b| b.file_name().cmp(&a.file_name()));
    Ok((last, files))
}

fn verified_kind(
    path: &Path,
    ns: &Namespace,
    site: &str,
) -> Result<Option<(&'static str, fs::Metadata)>> {
    let Some((_, _, digest)) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(backup_name)
    else {
        return Ok(None);
    };
    let mut file = private_file(path)?;
    let kind = if let Some(digest) = digest {
        if portable_digest(&mut file)? != digest {
            return Ok(None);
        }
        "portable"
    } else if verify(&mut file, ns, site).is_ok() {
        "recovery-v2"
    } else {
        "invalid"
    };
    Ok(Some((kind, file.metadata()?)))
}

#[cfg(test)]
thread_local! {
    static FAILURE: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
    static AFTER_PIN: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
fn fault(point: &str) -> Result<()> {
    ensure!(
        !FAILURE.with(|slot| slot.get() == Some(point)),
        "simulated failure: {point}"
    );
    Ok(())
}

pub fn backup(
    db: &Path,
    expected: Option<(u64, u64)>,
    ns: &Namespace,
    format: ExportFormat,
    retention: Option<usize>,
    json: bool,
) -> Result<()> {
    ensure!(retention != Some(0), "--retention must be at least one");
    let site = SnapshotReader::source_id(db)?;
    let dir = bucket(db, &site, ns)?;
    let parent = root(db)?;
    // Older versions created the backups directory with the user's umask.
    if let Ok(md) = parent.symlink_metadata() {
        ensure!(md.is_dir(), "refusing non-directory backup root");
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(&parent)?;
        if md.mode() & 0o077 != 0 {
            file.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    }
    private_dir(&parent)?;
    private_dir(&dir)?;
    let lock = File::open(&dir)?;
    lock.lock()?;
    let ext = format.extension();
    let (last, previous) = entries(&dir, ext, retention.is_some())?;
    let now = u64::try_from(
        chrono::Utc::now()
            .timestamp_nanos_opt()
            .context("timestamp out of range")?,
    )?;
    let serial = now.max(last.checked_add(1).context("backup sequence exhausted")?);
    let mut tmp = NamedTempFile::new_in(&dir)?;
    let reader = open_reader(db, expected)?;
    ensure!(
        reader.site_id() == site && bucket(db, &site, ns)? == dir,
        "backup source changed"
    );
    #[cfg(test)]
    if let Some(after_pin) = AFTER_PIN.take() {
        after_pin();
    }
    #[cfg(test)]
    fault("write")?;
    let count = if format == ExportFormat::Json {
        reader.write_recovery(ns, BufWriter::new(tmp.as_file_mut()))?
    } else {
        write_portable(
            &reader,
            ns,
            &ExportFilters::default(),
            format,
            tmp.as_file_mut(),
        )?
    };
    drop(reader);
    #[cfg(test)]
    fault("sync")?;
    tmp.as_file().sync_all()?;
    let recoverable = format == ExportFormat::Json;
    #[cfg(test)]
    if FAILURE.with(|slot| slot.get() == Some("verify")) {
        tmp.as_file().set_len(1)?;
    }
    if recoverable {
        ensure!(
            verify(tmp.as_file_mut(), ns, &site)? == count,
            "backup verification count mismatch"
        );
    }
    let suffix = if recoverable {
        ext.to_string()
    } else {
        format!("{}.{ext}", portable_digest(tmp.as_file_mut())?)
    };
    let path = dir.join(format!("backup-{serial:020}.{suffix}"));
    #[cfg(test)]
    if FAILURE.with(|slot| slot.get() == Some("collision")) {
        fs::write(&path, "another publisher")?;
    }
    tmp.persist_noclobber(&path)?;
    lock.sync_all()
        .context("published backup but directory sync failed; not pruning")?;
    let mut pruned = 0;
    let cleanup = (|| -> Result<()> {
        if let Some(keep) = retention {
            let mut valid = 1;
            for old in previous {
                if !matches!(
                    verified_kind(&old, ns, &site)?,
                    Some(("recovery-v2" | "portable", _))
                ) {
                    continue;
                }
                if valid < keep {
                    valid += 1;
                    continue;
                }
                #[cfg(test)]
                fault("prune")?;
                fs::remove_file(&old)?;
                pruned += 1;
            }
            if pruned > 0 {
                lock.sync_all()?;
            }
        }
        Ok(())
    })();
    let kind = if recoverable {
        "recovery-v2"
    } else {
        "portable"
    };
    if json {
        println!(
            "{}",
            serde_json::json!({"path":path,"namespace":ns.as_db_string(),"memories":count,"pruned":pruned,"kind":kind,"verified":recoverable,"prune_error":cleanup.as_ref().err().map(ToString::to_string)})
        );
    } else {
        println!(
            "Backup written: {} ({count} memories, {kind}; pruned {pruned})",
            path.display()
        );
    }
    cleanup.context("backup published; rotation incomplete")
}

// A dangling final symlink still identifies the original bucket. Resolve its
// target relative to the link's parent, without requiring the lost file.
fn discovery_path(db: &Path) -> Result<PathBuf> {
    match db.canonicalize() {
        Ok(path) => return Ok(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut path = db.to_path_buf();
    // Bound traversal even if a link changes after canonicalize returned NotFound.
    for _ in 0..=40 {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        match fs::read_link(&path) {
            Ok(target) => path = parent.join(target),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(parent
                    .canonicalize()?
                    .join(path.file_name().context("missing database name")?));
            }
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("too many database symlinks during backup discovery")
}

pub fn list(db: &Path, ns: &Namespace, json: bool) -> Result<()> {
    let mut items = Vec::new();
    let parent = root(db)?;
    if parent.try_exists()? {
        ensure!(parent.symlink_metadata()?.is_dir(), "invalid backup root");
        for entry in fs::read_dir(&parent)? {
            let entry = entry?;
            let name = entry.file_name();
            if entry.file_type()?.is_file()
                && name.to_str().is_some_and(|n| {
                    n.starts_with("backup-")
                        && [".md", ".csv", ".json"].iter().any(|e| n.ends_with(e))
                })
            {
                let metadata = entry.metadata()?;
                items.push((metadata.modified()?, serde_json::json!({"path":entry.path(),"bytes":metadata.len(),"kind":"legacy-unscoped"})));
            }
        }
        // Find previous store incarnations even after loss or corruption of
        // the database. Never require a successful SQLite open for discovery.
        let resolved = discovery_path(db)?;
        let suffix = format!(
            "-{}-{}",
            content_hash(resolved.as_os_str().as_encoded_bytes()),
            content_hash(ns.as_db_string().as_bytes())
        );
        for entry in fs::read_dir(&parent)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(site) = name.to_str().and_then(|s| s.strip_suffix(&suffix)) else {
                continue;
            };
            if !entry.file_type()?.is_dir()
                || !owned(&entry.metadata()?)
                || site.parse::<rb_types::MemoryId>().is_err()
            {
                continue;
            }
            for file in fs::read_dir(entry.path())? {
                let file = file?;
                if !file.file_type()?.is_file() {
                    continue;
                }
                let path = file.path();
                let Some((kind, metadata)) = verified_kind(&path, ns, site)? else {
                    continue;
                };
                items.push((metadata.modified()?, serde_json::json!({"path":path,"bytes":metadata.len(),"kind":kind,"source_site":site})));
            }
        }
    }
    items.sort_unstable_by(|(a_time, a), (b_time, b)| {
        b_time
            .cmp(a_time)
            .then_with(|| b["path"].as_str().cmp(&a["path"].as_str()))
    });
    if json {
        let items: Vec<_> = items.into_iter().map(|(_, item)| item).collect();
        println!(
            "{}",
            serde_json::json!({"backups":items,"database":db,"namespace":ns.as_db_string()})
        );
    } else if items.is_empty() {
        println!("No backups found.");
    } else {
        for (_, entry) in items {
            println!(
                "{} ({} bytes, {})",
                entry["path"], entry["bytes"], entry["kind"]
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "backup_tests.rs"]
mod tests;

pub fn recover(db: &Path, ns: &Namespace, path: &Path, dry_run: bool, json: bool) -> Result<()> {
    ensure!(
        path != Path::new("-"),
        "recovery requires a trusted private file, not stdin"
    );
    let dir = tempfile::tempdir()?;
    let snapshot = RecoverySnapshot::read(
        BufReader::new(private_file(path)?),
        ns,
        &dir.path().join("stage.db"),
    )?;
    let (new, identical) = rb_daemon::recover_snapshot(db, &snapshot, ns, dry_run)?;
    if json {
        println!(
            "{}",
            serde_json::json!({"kind":"recovery-v2","dry_run":dry_run,"new":new,"identical":identical,"namespace":ns.as_db_string(),"database":db,"source_site":snapshot.site_id()})
        );
    } else {
        println!(
            "{} at {}: {new} new, {identical} identical",
            if dry_run {
                "Recovery preview"
            } else {
                "Recovered"
            },
            db.display()
        );
    }
    Ok(())
}
