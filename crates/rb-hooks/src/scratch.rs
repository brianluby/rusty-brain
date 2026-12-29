//! Per-session capture scratch file (W3.1 capture inversion).
//!
//! PostToolUse writes ZERO memories; it appends a compact observation (a file
//! touched, a command run, a failure seen) to a small per-session JSON file
//! keyed by project, adapter and session. SessionEnd folds it (plus the transcript)
//! into a summary plus confirmed facts and resets activity while retaining identities. The file lives
//! under the shared XDG cache dir, namespaced per project AND per session, with
//! atomic writes and strict fail-open semantics: every error (unreadable /
//! corrupt / unwritable) degrades to an empty/absent scratch. Filesystem I/O
//! has no hard latency guarantee.
//!
//! SECURITY: callers MUST redact before appending — the scratch persists raw
//! observation text to disk (unlike the dedup cache, which stores only hashes),
//! so a secret reaching it would be a leak. The capture flow applies the shared
//! `rb-redact` pass to every value before it gets here (the same discipline the
//! store path uses).

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use rb_types::Namespace;

use crate::cache;

/// Max distinct entries kept per category (bounds the on-disk file and the
/// folded summary). First-seen order is preserved; once full, further DISTINCT
/// entries are dropped — a session's earliest signal is the most
/// context-setting, and repeats always coalesce.
const MAX_FILES: usize = 100;
const MAX_COMMANDS: usize = 100;
const MAX_FAILURES: usize = 50;
/// Max characters retained per entry, so one pathological command/line cannot
/// bloat the file. Head-kept with no marker — the scratch is internal, never
/// shown to the model; the folded summary is what carries forward.
const MAX_ENTRY_CHARS: usize = 500;
/// Most memories kept in a session's read set, by the same priority as links.
const MAX_READ_SET: usize = 500;
/// Most read-set memories a session summary is linked to.
pub const MAX_READ_LINKS: usize = 50;
/// Stale-scratch TTL: a scratch file untouched for this long belongs to an
/// abandoned/crashed session whose SessionEnd never fired; pruned opportunistically.
const STALE_TTL_SECONDS: u64 = 24 * 60 * 60;

/// The one lock file every scratch in a directory shares (see
/// [`Scratch::update`]). Its name keeps it out of the stale-scratch prune.
const LOCK_FILE: &str = "scratch.lock";

/// Per-session exact source dedup; never inferred from embedding similarity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedFact {
    pub source: String,
    pub text: String,
    pub subject: Option<String>,
    pub memory_id: String,
    pub offset: usize,
    #[serde(default)]
    pub block: usize,
    #[serde(default)]
    pub adapter: Option<String>,
    #[serde(default)]
    pub text_line: usize,
    #[serde(default)]
    pub retired: bool,
}

impl CapturedFact {
    pub fn position(&self) -> (usize, usize, usize) {
        (self.offset, self.block, self.text_line)
    }

    pub fn domain(&self) -> &str {
        self.source
            .rsplit_once("; message=")
            .or_else(|| self.source.rsplit_once("; position="))
            .map_or(&self.source, |(domain, _)| domain)
    }

    pub fn same_origin(&self, adapter: Option<&str>, domain: &str) -> bool {
        (self.adapter.is_none() || self.adapter.as_deref() == adapter)
            && ordering_domain(self.domain()) == ordering_domain(domain)
    }

    /// Only durable, ordered corrections in the same source domain can retire facts.
    pub fn corrects(&self, subject: Option<&str>, position: (usize, usize, usize)) -> bool {
        subject.is_some()
            && self.subject.as_deref() == subject
            && position < self.position()
            && self.text.split_once(':').is_some_and(|(marker, _)| {
                marker.eq_ignore_ascii_case("correction") || marker.eq_ignore_ascii_case("reversal")
            })
    }
}

pub const MAX_FACTS: usize = 128;

// Proposal attribution is part of the fact identity, not its ordering domain.
fn ordering_domain(source: &str) -> &str {
    source
        .rsplit_once("; adopted_from=")
        .map_or(source, |(base, _)| base)
}

pub fn fact_scope(adapter: &str, source: &str, subject: Option<&str>) -> String {
    rb_types::derived_request_id(&[
        "hook:fact-scope:v1",
        adapter,
        ordering_domain(source),
        subject.unwrap_or_default(),
    ])
}

/// Never cache a transcript or summary body. Only retry metadata survives here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingFact {
    pub key: String,
    /// A missing statement cannot be replayed. Block only its own correction
    /// chain until it returns. Legacy reservations have no known scope.
    #[serde(default)]
    pub scope: Option<String>,
    pub diagnostics: String,
    pub predecessor: Option<rb_types::MemoryId>,
    pub offset: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Projection {
    /// Unknown when a reused request ID contradicts the reserved projection.
    pub digest: Option<String>,
    pub transcript: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastFold {
    pub summary_id: String,
    pub projection: Projection,
    pub terminal: bool,
    /// Empty after successful linking; never union another selection into this ID.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retry_links: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingFold {
    pub kind: String,
    pub projection: Projection,
    pub diagnostics: String,
    pub targets: Vec<String>,
    pub read_clock: u64,
}

/// How a memory reached the agent during the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadChannel {
    /// The hooks put it into the agent's context at session start or prompt
    /// submission.
    Injected,
    /// A supported Rusty Brain lookup returned this memory to the agent.
    Recalled,
}

/// One member of the session read set (openspec `session-read-set`): a
/// memory id, how it surfaced, and when it last did. Never any content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadEntry {
    pub id: String,
    pub channel: ReadChannel,
    /// Position in the session's order of surfacing; higher is more recent.
    pub at: u64,
}

impl ReadEntry {
    fn priority(&self) -> (bool, u64) {
        (self.channel == ReadChannel::Recalled, self.at)
    }
}

/// The fold-once-per-session capture buffer, persisted as JSON.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScratchData {
    /// Files created/edited this session (deduped, first-seen order).
    #[serde(default)]
    pub files: Vec<String>,
    /// Distinct shell commands run this session (deduped, first-seen order).
    #[serde(default)]
    pub commands: Vec<String>,
    /// Distinct failures/errors observed this session (deduped).
    #[serde(default)]
    pub failures: Vec<String>,
    /// The id of the summary memory last written for THIS session, if any.
    /// SessionEnd supersedes it with the next summary (W3.1 update-as-supersede)
    /// so a resumed-then-re-ended session keeps ONE live summary, not two.
    #[serde(default)]
    pub prior_summary_id: Option<String>,
    /// How many summary folds this session has completed. It is part of the
    /// fold's request id (openspec `idempotent-writes`), so every RETRY of
    /// one fold reuses an id while a resumed session's NEXT fold gets a new
    /// one and is not mistaken for a retry.
    #[serde(default)]
    pub fold_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fold: Option<LastFold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_fold: Option<PendingFold>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_facts: Vec<PendingFact>,
    #[serde(default)]
    pub facts: Vec<CapturedFact>,
    #[serde(default)]
    pub outcomes: Vec<String>,
    /// At most ten prepared context handles/fingerprints; survives capture folds.
    #[serde(default)]
    pub context_delivery: rb_tokens::context::ContextDelivery,
    #[serde(default)]
    pub context_known: bool,
    #[serde(default)]
    pub context_currentness_unknown: bool,
    /// A correction prepared by Rust but not yet acknowledged by the OMP bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_correction: Option<String>,
    /// The memories this session was shown or looked up (openspec
    /// `session-read-set`): ids and channel only. At session end the summary
    /// is linked to them with `derived_from`. Dropped with the observations
    /// when a session end is durably stored; kept through a degraded write
    /// so the retry links to the same set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_set: Vec<ReadEntry>,
    /// Next value of [`ReadEntry::at`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub read_clock: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl ScratchData {
    fn same_fold(&self, snapshot: &Self) -> bool {
        self.fold_generation == snapshot.fold_generation
            && self.prior_summary_id == snapshot.prior_summary_id
            && self.pending_fold == snapshot.pending_fold
            && self.last_fold == snapshot.last_fold
    }

    fn fold_identity(&self, age: u64) -> Self {
        if age > rb_types::REQUEST_ID_RETENTION_SECS as u64 {
            return Self::default();
        }
        Self {
            fold_generation: self.fold_generation,
            prior_summary_id: self.prior_summary_id.clone(),
            // A lost acknowledgement may be the only record of a live receipt.
            // Drop activity, not the reservation or its frozen dependencies.
            pending_fold: self.pending_fold.clone(),
            pending_facts: self.pending_facts.clone(),
            last_fold: self
                .last_fold
                .as_ref()
                // A second expiry must not allow an activity-only replacement.
                .filter(|last| {
                    !last.retry_links.is_empty()
                        || (!last.terminal && last.projection.transcript.is_some())
                })
                .cloned(),
            // An in-flight fold still compares new reads against its pre-expiry clock.
            read_clock: self.read_clock,
            ..Default::default()
        }
    }

    /// The read-set memories a summary is linked to: at most
    /// [`MAX_READ_LINKS`], recalled before injected, and within each the
    /// most recently surfaced first.
    pub fn link_targets(&self) -> Vec<String> {
        let mut entries: Vec<&ReadEntry> = self.read_set.iter().collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.priority()));
        entries
            .into_iter()
            .take(MAX_READ_LINKS)
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// True when nothing worth folding has been recorded (no files, commands,
    /// or failures). A scratch carrying only a `prior_summary_id` is empty.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
            && self.commands.is_empty()
            && self.failures.is_empty()
            && self.outcomes.is_empty()
    }
}

/// Which category an observation appends to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Command,
    Failure,
    Outcome,
}

/// A file-backed, per-(namespace, agent, session) capture scratch.
pub struct Scratch {
    path: PathBuf,
    /// Stable namespace + agent + session digest, independent of cache location.
    binding: String,
    /// Native session identity remains part of the existing fact key.
    session: String,
    preparation: Option<String>,
    accepted: Option<String>,
}

#[derive(Debug)]
pub enum ScratchError {
    /// Legacy state exists or cannot be ruled out. Refuse the entire event.
    Legacy,
    /// No legacy state, but no lock for capture or delivery tracking.
    Unavailable,
}

impl Scratch {
    /// Check the exact legacy location under the same lock as old writers.
    /// Never import an unbound session, even when its acknowledgement was lost.
    pub fn for_session(
        directory: &std::path::Path,
        agent: rb_agents::AgentId,
        namespace: &Namespace,
        session_id: &str,
    ) -> Result<Self, ScratchError> {
        let agent = agent.as_str();
        let namespace = namespace.as_db_string();
        let digest =
            rb_types::derived_request_id(&["hook:scratch:v2", &namespace, agent, session_id]);
        let scratch = Self {
            path: directory.join(format!(
                "scratch-v2-{agent}-{}.json",
                digest.trim_start_matches("d:")
            )),
            binding: digest,
            session: session_id.to_owned(),
            preparation: None,
            accepted: None,
        };
        let legacy = Self::unbound(directory.join(cache::legacy_file(&namespace, session_id)));
        let Some(_lock) = scratch.lock() else {
            // Without the lock never expire, compact or read session data. Only
            // definite absence permits stateless preparation, not a new identity.
            return match legacy.path.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotADirectory || legacy.absent(&e) => {
                    Err(ScratchError::Unavailable)
                }
                _ => Err(ScratchError::Legacy),
            };
        };
        if legacy.retained() {
            return Err(ScratchError::Legacy);
        }
        Ok(scratch)
    }

    fn unbound(path: PathBuf) -> Self {
        Self {
            path,
            binding: String::new(),
            session: String::new(),
            preparation: None,
            accepted: None,
        }
    }

    /// Construct a scratch at an explicit path (tests).
    #[cfg(test)]
    pub fn at(path: PathBuf) -> Self {
        let session = path.to_string_lossy().into_owned();
        Self {
            path,
            session,
            binding: String::new(),
            preparation: None,
            accepted: None,
        }
    }

    /// Deterministic request id for summary fold number `generation` of
    /// `kind` (e.g. `session_end`) in this session. The caller passes the
    /// generation from the SAME scratch snapshot it is folding, so the id
    /// always describes the content being sent: every retry of that snapshot
    /// shares it, and the next fold gets a new one.
    pub fn fold_request_id(&self, kind: &str, generation: u64) -> String {
        rb_types::derived_request_id(&[
            "hook:fold:v2",
            &self.binding,
            &self.session,
            kind,
            &generation.to_string(),
        ])
    }

    pub fn fact_request_id(&self, adapter: &str, source: &str, text: &str) -> String {
        rb_types::derived_request_id(&["hook:fact:v1", &self.session, adapter, source, text])
    }

    /// Reserve before the first send. A losing contender must not change the
    /// winner's boundary kind, diagnostics, or selected dependencies.
    pub fn reserve_fold(&self, snapshot: &mut ScratchData, pending: PendingFold) -> bool {
        let reserved = self.update(|mut current| {
            if !current.same_fold(snapshot) || current.pending_fold.is_some() {
                return None;
            }
            current.pending_fold = Some(pending.clone());
            Some(current)
        });
        if reserved {
            snapshot.pending_fold = Some(pending);
        }
        reserved
    }

    /// A successful terminal fold consumes only the prefixes it observed. Late
    /// observations and refreshed reads survive even when no generation moved.
    pub fn settle_fold(
        &self,
        snapshot: &ScratchData,
        summary_id: Option<&str>,
        last_fold: Option<LastFold>,
        clear: bool,
    ) -> bool {
        self.update(|mut current| {
            if !current.same_fold(snapshot) {
                return None;
            }
            if clear {
                for (items, prefix) in [
                    (&mut current.files, &snapshot.files),
                    (&mut current.commands, &snapshot.commands),
                    (&mut current.outcomes, &snapshot.outcomes),
                    (&mut current.failures, &snapshot.failures),
                ] {
                    if !items.starts_with(prefix) {
                        return None;
                    }
                    items.drain(..prefix.len());
                }
                let cutoff = snapshot
                    .pending_fold
                    .as_ref()
                    .map_or(snapshot.read_clock, |p| p.read_clock);
                current.read_set.retain(|entry| entry.at >= cutoff);
                if current.read_set.is_empty() {
                    current.read_clock = 0;
                }
            }
            current.fold_generation = current.fold_generation.checked_add(1)?;
            if let Some(id) = summary_id {
                current.prior_summary_id = Some(id.into());
            }
            current.pending_fold = None;
            current.last_fold = last_fold;
            Some(current)
        })
    }

    /// One read-modify-write round under the cross-process scratch lock:
    /// read the latest state, apply `change`, and write what it returns
    /// (`None` writes nothing). Returns whether a write was made.
    ///
    /// Hook processes of one session overlap, and every writer replaces the
    /// whole file. Without the lock a writer could put back a copy it read
    /// before another writer's update, losing that update: a lookup recorded
    /// while a fold settles, or a settled generation undone by a stale write.
    /// Every writer goes through here, so none can.
    ///
    /// The lock is an advisory lock on one file shared by the scratch
    /// directory, held only for local file I/O (never across a daemon call)
    /// and released when the handle closes. Skip the round rather than
    /// overwrite another writer's changes if the lock cannot be taken.
    fn update(&self, change: impl FnOnce(ScratchData) -> Option<ScratchData>) -> bool {
        let Some(_lock) = self.lock() else {
            return false;
        };
        change(self.read()).is_some_and(|data| self.write(&data))
    }

    /// Allow overlapping writers a short turn without waiting on a stalled hook.
    fn lock(&self) -> Option<std::fs::File> {
        let directory = self.path.parent()?;
        create_private_dir(directory).ok()?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(directory.join(LOCK_FILE)).ok()?;
        for deadline in self.lock_deadlines() {
            loop {
                match file.try_lock() {
                    Ok(()) => return Some(file),
                    Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(std::fs::TryLockError::WouldBlock) => break,
                    Err(_) => return None,
                }
            }
        }
        None
    }

    /// Extend the wait only when this session made progress during the last turn.
    fn lock_deadlines(&self) -> impl Iterator<Item = Instant> + '_ {
        let start = Instant::now();
        let mut last_write = None;
        (1..=5).map_while(move |turn| {
            let current = self.path.metadata().and_then(|m| m.modified()).ok();
            if turn > 1 && (current.is_none() || current == last_write) {
                return None;
            }
            last_write = current;
            Some(start + Duration::from_millis(100 * turn))
        })
    }

    /// Append one observation of `kind`. Repeats coalesce; the per-category cap
    /// bounds growth; an over-long entry is head-truncated. Best-effort: any
    /// error is swallowed (fail-open). The caller is responsible for redaction.
    /// Returns true only if the scratch file was replaced.
    #[cfg(test)]
    pub fn append(&self, kind: Kind, value: &str) -> bool {
        self.append_many([(kind, value.to_string())])
    }

    /// Append a batch of observations in ONE read-modify-write round. A
    /// multi-file `apply_patch` event would otherwise pay a full
    /// read-redact-serialize-write-rename per path, multiplying disk I/O and
    /// lock rounds. Per-entry semantics
    /// match repeated `append` calls exactly: trim, blank-skip, head-truncate,
    /// coalesce, per-category cap, first-seen order, fail-open. A batch with no
    /// effective entries performs no write.
    pub fn append_many(&self, entries: impl IntoIterator<Item = (Kind, String)>) -> bool {
        self.update(|mut data| {
            let mut changed = false;
            for (kind, value) in entries {
                let value = truncate(value.trim());
                if value.is_empty() {
                    continue;
                }
                let (list, cap) = match kind {
                    Kind::File => (&mut data.files, MAX_FILES),
                    Kind::Command => (&mut data.commands, MAX_COMMANDS),
                    Kind::Failure => (&mut data.failures, MAX_FAILURES),
                    Kind::Outcome => (&mut data.outcomes, MAX_COMMANDS),
                };
                if list.len() < cap && !list.iter().any(|e| e == &value) {
                    list.push(value);
                    changed = true;
                }
            }
            changed.then_some(data)
        })
    }

    /// A busy cleanup lock must never make an expired payload usable again.
    pub fn read(&self) -> ScratchData {
        let Some((data, age)) = self.load() else {
            return ScratchData::default();
        };
        if age > STALE_TTL_SECONDS {
            data.fold_identity(age)
        } else {
            data
        }
    }

    fn load(&self) -> Option<(ScratchData, u64)> {
        if !self.path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        use std::io::Read as _;
        std::fs::File::open(&self.path)
            .and_then(|file| {
                let age = file
                    .metadata()?
                    .modified()?
                    .elapsed()
                    .unwrap_or_default()
                    .as_secs();
                let mut text = String::new();
                file.take(4 * 1024 * 1024 + 1).read_to_string(&mut text)?;
                if text.len() > 4 * 1024 * 1024 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "scratch too large",
                    ));
                }
                Ok((serde_json::from_str(&text)?, age))
            })
            .ok()
    }

    fn absent(&self, err: &std::io::Error) -> bool {
        if err.kind() == std::io::ErrorKind::NotFound {
            return true;
        }
        // ENAMETOOLONG can also mean the whole path is too long. Only rule out
        // a legacy entry if its basename alone exceeds this directory's limit.
        #[cfg(unix)]
        if err.raw_os_error() == Some(libc::ENAMETOOLONG) {
            use std::os::unix::ffi::OsStrExt;
            let (Some(parent), Some(name)) = (self.path.parent(), self.path.file_name()) else {
                return false;
            };
            let Ok(dir) = std::ffi::CString::new(parent.as_os_str().as_bytes()) else {
                return false;
            };
            // SAFETY: dir is NUL-terminated and lives through the call.
            #[allow(unsafe_code)]
            let max = unsafe { libc::pathconf(dir.as_ptr(), libc::_PC_NAME_MAX) };
            return max > 0 && name.len() > max as usize;
        }
        false
    }

    /// Caller holds the directory lock. Only definite absence or expiry
    /// permits a fresh identity; an unreadable file may contain a reservation.
    fn retained(&self) -> bool {
        let meta = match self.path.symlink_metadata() {
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => return true,
            Err(err) => return !self.absent(&err),
        };
        let Ok(modified) = meta.modified() else {
            return true;
        };
        let age = modified.elapsed().unwrap_or_default().as_secs();
        if age <= STALE_TTL_SECONDS {
            return true;
        }
        if age <= rb_types::REQUEST_ID_RETENTION_SECS as u64 {
            let Some((data, _)) = self.load() else {
                return true;
            };
            let identity = data.fold_identity(age);
            if identity.fold_generation != 0
                || identity.prior_summary_id.is_some()
                || identity.pending_fold.is_some()
                || !identity.pending_facts.is_empty()
                || identity.last_fold.is_some()
            {
                if data != identity {
                    self.write_at(&identity, Some(modified));
                }
                return true;
            }
        }
        std::fs::remove_file(&self.path).is_err()
    }

    /// Reset the scratch after SessionEnd folds it: drop the buffered
    /// observations but RETAIN `summary_id` as the new `prior_summary_id`, so a
    /// resumed session supersedes this summary instead of duplicating it. A
    /// `None` summary id (the fold produced no memory) still clears the buffer.
    #[cfg(test)]
    pub fn mark_folded(&self, summary_id: Option<&str>) {
        self.update(|prior| {
            Some(ScratchData {
                prior_summary_id: summary_id.map(str::to_string),
                fold_generation: prior.fold_generation.saturating_add(1),
                facts: prior.facts,
                context_delivery: prior.context_delivery,
                context_known: prior.context_known,
                context_currentness_unknown: prior.context_currentness_unknown,
                pending_correction: prior.pending_correction,
                ..Default::default()
            })
        });
    }

    /// Record the latest checkpoint summary id while retaining observations.
    /// Used by non-Claude fallback boundaries where no true session terminus is
    /// available: later checkpoints supersede the live summary without losing
    /// early-session scratch entries.
    ///
    #[cfg(test)]
    pub fn mark_checkpointed(&self, summary_id: &str) {
        self.update(|mut data| {
            data.prior_summary_id = Some(summary_id.to_string());
            data.fold_generation = data.fold_generation.saturating_add(1);
            Some(data)
        });
    }

    /// Count in-flight identities too: concurrent writers cannot overbook the ledger.
    pub fn reserve_fact(&self, snapshot: &ScratchData, fact: &PendingFact) -> bool {
        self.update(|mut data| {
            if data.facts != snapshot.facts
                || data.pending_facts != snapshot.pending_facts
                || data.facts.len() + data.pending_facts.len() >= MAX_FACTS
            {
                return None;
            }
            data.pending_facts.push(fact.clone());
            Some(data)
        })
    }

    pub fn record_fact(&self, key: &str, fact: CapturedFact) -> bool {
        self.update(|mut data| {
            let index = data.pending_facts.iter().position(|p| p.key == key)?;
            data.pending_facts.swap_remove(index);
            data.facts.push(fact);
            Some(data)
        })
    }

    #[cfg(test)]
    pub fn seed_fact(&self, fact: CapturedFact) {
        let pending = PendingFact {
            key: fact.source.clone(),
            scope: None,
            diagnostics: String::new(),
            predecessor: None,
            offset: fact.offset,
        };
        if self.reserve_fact(&self.read(), &pending) {
            assert!(self.record_fact(&pending.key, fact));
        }
    }

    /// Keep source identities, and retry retirement until its durable archive succeeds.
    pub fn mark_fact_retired(&self, memory_id: &str) {
        self.update(|mut data| {
            let fact = data
                .facts
                .iter_mut()
                .find(|fact| fact.memory_id == memory_id)?;
            fact.retired = true;
            Some(data)
        });
    }

    /// Add `ids` to the session read set as surfaced through `channel`, in
    /// ONE read-modify-write round. A memory is held once: surfacing it
    /// again refreshes its position, and a recalled memory stays recalled
    /// even if it is later injected. Ids only; nothing about the memory's
    /// content is written. Best-effort like every scratch write: an
    /// unwritable scratch loses the record and nothing else.
    /// Returns whether the file was replaced, not whether every ID was retained.
    pub fn record_reads(
        &self,
        channel: ReadChannel,
        ids: impl IntoIterator<Item = String>,
    ) -> bool {
        let mut ids = ids.into_iter().peekable();
        if ids.peek().is_none() {
            return false;
        }
        self.update(|mut data| {
            for id in ids {
                // An id is a UUID; anything else is not a memory id and is not
                // worth a slot (and keeps arbitrary text out of the file).
                if id.parse::<rb_types::MemoryId>().is_err() {
                    continue;
                }
                let at = data.read_clock;
                data.read_clock = data.read_clock.saturating_add(1);
                match data.read_set.iter().position(|entry| entry.id == id) {
                    Some(index) => {
                        let entry = &mut data.read_set[index];
                        entry.at = at;
                        if channel == ReadChannel::Recalled {
                            entry.channel = ReadChannel::Recalled;
                        }
                    }
                    None => {
                        let new = ReadEntry { id, channel, at };
                        if data.read_set.len() < MAX_READ_SET {
                            data.read_set.push(new);
                        } else if let Some(weakest) = data
                            .read_set
                            .iter_mut()
                            .min_by_key(|entry| entry.priority())
                            .filter(|entry| entry.priority() < new.priority())
                        {
                            *weakest = new;
                        }
                    }
                }
            }
            Some(data)
        })
    }

    /// Only keep bounded digests of bridge IDs, never arbitrary host payloads.
    pub fn bind_preparation(&mut self, raw: &serde_json::Value) {
        let token = |key: &str| {
            raw.get(key)?
                .as_str()
                .filter(|s| rb_types::validate_request_id(s).is_ok())
                .map(|s| rb_types::derived_request_id(&["omp:preparation", s]))
        };
        self.preparation = token("preparation_id");
        self.accepted = token("accepted_preparation");
    }

    pub fn correction_unconfirmed(&self, prior: &ScratchData) -> bool {
        prior.pending_correction.is_some() && prior.pending_correction != self.accepted
    }

    pub fn record_context(&self, delivery: rb_tokens::context::ContextDelivery) {
        self.record_preparation(delivery, false);
    }

    /// Persist the pending notice atomically with removal of obsolete fingerprints.
    pub fn record_preparation(
        &self,
        delivery: rb_tokens::context::ContextDelivery,
        correction: bool,
    ) {
        self.update(|mut data| {
            data.context_delivery = delivery;
            data.pending_correction = if correction {
                self.preparation.clone()
            } else {
                None
            };
            data.context_known = true;
            data.context_currentness_unknown = false;
            Some(data)
        });
    }

    /// Missing/expired scratch cannot prove the currentness of retained host text.
    pub fn mark_resumed(&self) {
        self.update(|mut data| {
            (!data.context_known && data.context_delivery.entries.is_empty()).then(|| {
                data.context_currentness_unknown = true;
                data
            })
        });
    }

    /// Atomically write (temp file 0600 + rename), creating the parent 0700.
    /// Best-effort. The scratch holds best-effort-redacted plaintext, so it gets
    /// the same at-rest posture as the DB and socket: `docs/THREAT_MODEL.md`
    /// names file permissions (0600) as THE backstop for secrets that slip
    /// redaction, and the rename preserves the temp file's 0600 mode.
    pub(crate) fn write(&self, data: &ScratchData) -> bool {
        self.write_at(data, None)
    }

    fn write_at(&self, data: &ScratchData, modified: Option<SystemTime>) -> bool {
        if let Some(parent) = self.path.parent() {
            if create_private_dir(parent).is_err() {
                return false;
            }
        }
        let Ok(json) = serde_json::to_string(data) else {
            return false;
        };
        let tmp = self
            .path
            .with_extension(format!("tmp.{}", std::process::id()));
        if write_private_file(&tmp, json.as_bytes(), modified).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return false;
        }
        if std::fs::rename(&tmp, &self.path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return false;
        }
        true
    }
}

/// Create `dir` (and missing parents) private to the user (0700 on unix). An
/// already-existing dir is left as-is — the file's own 0600 is the binding
/// protection. Mirrors the 0700 the daemon enforces on its runtime dir.
fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    if dir.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// Write `bytes` to `path` mode 0600 (unix), truncating. The 0600 is set at
/// create time and survives the subsequent rename onto the real scratch path,
/// mirroring rb-store's 0600 DB enforcement.
fn write_private_file(
    path: &std::path::Path,
    bytes: &[u8],
    modified: Option<SystemTime>,
) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.write(true).create(true).truncate(true).open(path)?;
    file.write_all(bytes)?;
    if let Some(time) = modified {
        file.set_modified(time)?;
    }
    Ok(())
}

/// Head-truncate an entry to [`MAX_ENTRY_CHARS`], UTF-8 safe (boundary taken on
/// `char_indices`, never a raw byte offset).
fn truncate(value: &str) -> String {
    match value.char_indices().nth(MAX_ENTRY_CHARS) {
        Some((idx, _)) => value[..idx].to_string(),
        None => value.to_string(),
    }
}

/// Drop stale capture data, retaining settled and pending identities while a request
/// can still replay. Compaction must not refresh the expiration clock.
pub fn prune_stale() {
    prune_stale_in(&cache::cache_dir());
}

pub(crate) fn prune_stale_in(directory: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("scratch-") || !name.ends_with(".json") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        let age = now.duration_since(modified).unwrap_or_default().as_secs();
        if age <= STALE_TTL_SECONDS {
            continue;
        }
        let scratch = Scratch::unbound(entry.path());
        let Some(_lock) = scratch.lock() else { return };
        // Recheck age after locking: the file may have been replaced.
        scratch.retained();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn scratch() -> (tempfile::TempDir, Scratch) {
        let dir = tempfile::tempdir().unwrap();
        let s = Scratch::at(dir.path().join("scratch.json"));
        (dir, s)
    }

    #[test]
    fn a_stalled_lock_holder_does_not_block_or_allow_an_unlocked_update() {
        let (_dir, s) = scratch();
        s.append(Kind::File, "keep.rs");
        let before = s.read();
        let lock = s.lock().unwrap();
        let (done, watchdog) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let result = watchdog.recv_timeout(Duration::from_secs(1));
            drop(lock);
            result
        });

        let settled = s.settle_fold(&s.read(), None, None, true);
        let _ = done.send(());
        holder
            .join()
            .unwrap()
            .expect("update waited for the watchdog");
        assert!(!settled);
        assert_eq!(s.read(), before);
    }

    #[test]
    fn a_busy_scratch_gets_another_turn_while_writes_are_landing() {
        let (_dir, s) = scratch();
        let mut turns = s.lock_deadlines();
        let first = turns.next().unwrap();
        s.append(Kind::File, "first.rs");
        assert_eq!(turns.next(), Some(first + Duration::from_millis(100)));
        assert_eq!(turns.next(), None, "no progress since the last turn");

        let file = std::fs::File::options().write(true).open(&s.path).unwrap();
        let mut busy = s.lock_deadlines();
        let first = busy.next().unwrap();
        for turn in 1..=5 {
            file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(turn))
                .unwrap();
            let expected = (turn < 5).then_some(first + Duration::from_millis(100 * turn));
            assert_eq!(busy.next(), expected);
        }
    }

    #[test]
    fn failed_rename_does_not_report_a_successful_update() {
        let (_dir, s) = scratch();
        std::fs::create_dir(&s.path).unwrap();
        assert!(!s.settle_fold(&s.read(), None, None, true));
    }

    #[test]
    fn an_unopenable_lock_file_skips_the_update() {
        let (dir, s) = scratch();
        std::fs::create_dir(dir.path().join(LOCK_FILE)).unwrap();
        assert!(!s.append(Kind::File, "unlocked.rs"));
        assert!(!s.record_reads(ReadChannel::Recalled, [id()]));
        assert!(!s.path.exists());
    }

    /// Each writer opens its own handle. Contention can skip a write, but a
    /// later writer must never overwrite an acknowledged update.
    #[test]
    fn overlapping_writers_preserve_every_successful_update() {
        let (_dir, s) = scratch();
        let path = s.path.clone();
        let writers: Vec<_> = (0..8)
            .map(|writer| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let s = Scratch::at(path);
                    let mut files = Vec::new();
                    let mut reads = Vec::new();
                    for n in 0..10 {
                        let file = format!("src/w{writer}_{n}.rs");
                        let id = format!("00000000-0000-4000-8000-0000000{writer}00{n:02}");
                        if s.append(Kind::File, &file) {
                            files.push(file);
                        }
                        if s.record_reads(ReadChannel::Recalled, [id.clone()]) {
                            reads.push(id);
                        }
                    }
                    (files, reads)
                })
            })
            .collect();
        let (mut files, mut reads) = (Vec::new(), Vec::new());
        for writer in writers {
            let (written, recorded) = writer.join().unwrap();
            files.extend(written);
            reads.extend(recorded);
        }
        assert!(!files.is_empty() && !reads.is_empty());
        let mut data = s.read();
        assert_eq!(data.read_clock, reads.len() as u64);
        let mut ids: Vec<_> = data.read_set.into_iter().map(|entry| entry.id).collect();
        files.sort();
        reads.sort();
        data.files.sort();
        ids.sort();
        assert_eq!(data.files, files);
        assert_eq!(ids, reads);
    }

    /// PR #121 review: a session end with nothing to summarise settles like
    /// any other fold, so a read recorded after its snapshot is kept.
    #[test]
    fn an_empty_fold_keeps_a_read_recorded_after_its_snapshot() {
        let (_dir, s) = scratch();
        let before = "00000000-0000-4000-8000-000000000001".to_string();
        let late = "00000000-0000-4000-8000-000000000002".to_string();
        s.record_reads(ReadChannel::Injected, [before]);
        let snapshot = s.read();
        s.record_reads(ReadChannel::Recalled, [late.clone()]);
        assert!(s.settle_fold(&snapshot, None, None, true));
        let data = s.read();
        assert_eq!(
            data.read_set
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            [late.as_str()]
        );
        assert_eq!(data.fold_generation, snapshot.fold_generation + 1);
    }

    #[test]
    fn fresh_scratch_reads_empty() {
        let (_d, s) = scratch();
        let data = s.read();
        assert!(data.is_empty());
        assert!(data.files.is_empty() && data.commands.is_empty() && data.failures.is_empty());
        assert_eq!(data.prior_summary_id, None);
    }

    #[test]
    fn context_delivery_survives_capture_folds_without_cross_session_state() {
        let (dir, first) = scratch();
        let second = Scratch::at(dir.path().join("another-session.json"));
        let delivery = rb_tokens::context::ContextDelivery {
            entries: vec![(rb_types::MemoryId::new(), 42)],
        };
        first.append(Kind::Command, "cargo check");
        first.record_context(delivery.clone());
        assert_eq!(first.read().commands, vec!["cargo check"]);
        assert!(second.read().context_delivery.entries.is_empty());
        first.mark_folded(Some("summary-id"));
        let folded = first.read();
        assert!(folded.is_empty());
        assert_eq!(folded.prior_summary_id.as_deref(), Some("summary-id"));
        assert_eq!(folded.context_delivery, delivery);
        first.mark_checkpointed("next-summary");
        assert_eq!(first.read().context_delivery, delivery);
    }

    #[test]
    fn append_records_each_category() {
        let (_d, s) = scratch();
        s.append(Kind::File, "src/main.rs");
        s.append(Kind::Command, "cargo test");
        s.append(Kind::Failure, "assertion failed: x == y");
        let data = s.read();
        assert_eq!(data.files, vec!["src/main.rs"]);
        assert_eq!(data.commands, vec!["cargo test"]);
        assert_eq!(data.failures, vec!["assertion failed: x == y"]);
        assert!(!data.is_empty());
    }

    #[test]
    fn append_coalesces_repeats_and_preserves_order() {
        let (_d, s) = scratch();
        for f in ["a.rs", "b.rs", "a.rs", "c.rs", "b.rs"] {
            s.append(Kind::File, f);
        }
        // Distinct, first-seen order — a file edited repeatedly appears once.
        assert_eq!(s.read().files, vec!["a.rs", "b.rs", "c.rs"]);
    }

    #[test]
    fn append_ignores_blank_values() {
        let (_d, s) = scratch();
        s.append(Kind::Command, "   ");
        s.append(Kind::File, "");
        assert!(s.read().is_empty());
    }

    #[test]
    fn append_many_records_batch_with_single_append_semantics() {
        // One multi-file apply_patch event batches all its observations into ONE
        // read-modify-write round; per-entry semantics (trim, blank-skip,
        // coalesce, first-seen order) match repeated `append` calls exactly.
        let (_d, s) = scratch();
        s.append(Kind::File, "pre.rs");
        s.append_many([
            (Kind::File, "a.rs".to_string()),
            (Kind::File, "b.rs".to_string()),
            (Kind::File, "a.rs".to_string()), // in-batch repeat coalesces
            (Kind::File, "pre.rs".to_string()), // on-disk repeat coalesces
            (Kind::File, "   ".to_string()),  // blank skipped
            (Kind::Command, "cargo test".to_string()),
        ]);
        let data = s.read();
        assert_eq!(data.files, vec!["pre.rs", "a.rs", "b.rs"]);
        assert_eq!(data.commands, vec!["cargo test"]);
    }

    #[test]
    fn append_many_respects_category_cap_across_the_batch() {
        // MAX_FILES semantics are preserved within a single batch: first-seen
        // entries win, overflow is dropped, exactly as repeated appends would.
        let (_d, s) = scratch();
        let batch: Vec<(Kind, String)> = (0..(MAX_FILES + 25))
            .map(|i| (Kind::File, format!("f{i}.rs")))
            .collect();
        s.append_many(batch);
        let data = s.read();
        assert_eq!(data.files.len(), MAX_FILES, "files capped within a batch");
        assert_eq!(data.files[0], "f0.rs");
        assert!(!data.files.contains(&format!("f{}.rs", MAX_FILES + 10)));
    }

    #[test]
    fn append_many_with_no_effective_entries_writes_nothing() {
        // An all-blank/empty batch performs no write: no scratch file appears.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scratch.json");
        let s = Scratch::at(path.clone());
        s.append_many([]);
        s.append_many([(Kind::File, "   ".to_string())]);
        assert!(!path.exists(), "no-op batches must not create the file");
    }

    #[test]
    fn append_respects_category_cap() {
        let (_d, s) = scratch();
        for i in 0..(MAX_FILES + 25) {
            s.append(Kind::File, &format!("f{i}.rs"));
        }
        let data = s.read();
        assert_eq!(data.files.len(), MAX_FILES, "files capped");
        // The cap keeps the FIRST-seen entries (earliest context).
        assert_eq!(data.files[0], "f0.rs");
        assert!(!data.files.contains(&format!("f{}.rs", MAX_FILES + 10)));
    }

    #[test]
    fn append_truncates_overlong_entry() {
        let (_d, s) = scratch();
        s.append(Kind::Command, &"x".repeat(MAX_ENTRY_CHARS + 500));
        assert_eq!(s.read().commands[0].chars().count(), MAX_ENTRY_CHARS);
    }

    #[test]
    fn mark_folded_clears_buffer_but_keeps_summary_id() {
        let (_d, s) = scratch();
        s.append(Kind::File, "src/lib.rs");
        s.append(Kind::Command, "cargo build");
        s.mark_folded(Some("mem-123"));
        let data = s.read();
        assert!(data.is_empty(), "buffer cleared after fold");
        assert_eq!(data.prior_summary_id.as_deref(), Some("mem-123"));

        // A later append accumulates afresh while the prior id is retained.
        s.append(Kind::File, "src/new.rs");
        let data = s.read();
        assert_eq!(data.files, vec!["src/new.rs"]);
        assert_eq!(
            data.prior_summary_id.as_deref(),
            Some("mem-123"),
            "prior summary id survives a post-fold append"
        );
    }

    #[test]
    fn mark_checkpointed_keeps_buffer_and_updates_summary_id() {
        let (_d, s) = scratch();
        s.append(Kind::File, "src/lib.rs");
        s.append(Kind::Command, "cargo test");
        s.mark_checkpointed("mem-123");
        let data = s.read();
        assert_eq!(data.files, vec!["src/lib.rs"]);
        assert_eq!(data.commands, vec!["cargo test"]);
        assert_eq!(data.prior_summary_id.as_deref(), Some("mem-123"));

        s.append(Kind::File, "src/main.rs");
        s.mark_checkpointed("mem-456");
        let data = s.read();
        assert_eq!(data.files, vec!["src/lib.rs", "src/main.rs"]);
        assert_eq!(data.prior_summary_id.as_deref(), Some("mem-456"));
    }

    #[test]
    fn mark_checkpointed_on_fresh_scratch_sets_id_without_creating_stray_entries() {
        // mark_checkpointed on a completely empty scratch (no appends, no prior
        // id) must only set prior_summary_id — the observation buffer stays empty
        // (is_empty considers the buffers, not the id).
        let (_d, s) = scratch();
        s.mark_checkpointed("mem-000");
        let data = s.read();
        assert!(data.files.is_empty());
        assert!(data.commands.is_empty());
        assert!(data.failures.is_empty());
        assert_eq!(data.prior_summary_id.as_deref(), Some("mem-000"));
        assert!(data.is_empty(), "no observations recorded");
    }

    #[test]
    fn mark_checkpointed_after_mark_folded_updates_the_id_without_restoring_buffer() {
        // A SessionEnd (mark_folded) followed by a SessionCheckpoint
        // (mark_checkpointed) with no new work: the buffer stays clear and only
        // the id advances.
        let (_d, s) = scratch();
        s.append(Kind::File, "src/first.rs");
        s.mark_folded(Some("end-id-1"));
        let d1 = s.read();
        assert!(d1.is_empty());
        assert_eq!(d1.prior_summary_id.as_deref(), Some("end-id-1"));

        s.mark_checkpointed("cp-id-2");
        let d2 = s.read();
        assert!(
            d2.is_empty(),
            "buffer stays empty after mark_checkpointed with no new appends"
        );
        assert_eq!(d2.prior_summary_id.as_deref(), Some("cp-id-2"));
    }

    #[test]
    fn mark_checkpointed_supersedes_prior_id_from_mark_folded_with_new_appends() {
        // Resume-after-fold: mark_folded clears + sets the id; a new append then a
        // checkpoint must keep BOTH the post-fold entry AND the latest id, while
        // the pre-fold entries stay cleared.
        let (_d, s) = scratch();
        s.append(Kind::Command, "cargo build");
        s.mark_folded(Some("old-end-id"));
        s.append(Kind::File, "src/new.rs");
        s.mark_checkpointed("cp-id-after-resume");
        let data = s.read();
        assert_eq!(
            data.files,
            vec!["src/new.rs"],
            "the post-fold append is retained"
        );
        assert!(
            data.commands.is_empty(),
            "pre-fold commands were cleared by mark_folded"
        );
        assert_eq!(
            data.prior_summary_id.as_deref(),
            Some("cp-id-after-resume"),
            "mark_checkpointed advances the id from the prior mark_folded value"
        );
    }

    #[test]
    fn mark_folded_with_none_clears_buffer() {
        let (_d, s) = scratch();
        s.append(Kind::Failure, "boom");
        s.mark_folded(None);
        let data = s.read();
        assert!(data.is_empty());
        assert_eq!(data.prior_summary_id, None);
    }

    #[test]
    fn corrupt_scratch_fails_open_to_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scratch.json");
        std::fs::write(&path, b"{ not valid json").unwrap();
        let s = Scratch::at(path);
        assert!(s.read().is_empty());
        // And a subsequent append still works (overwrites the garbage).
        s.append(Kind::File, "ok.rs");
        assert_eq!(s.read().files, vec!["ok.rs"]);
    }

    #[cfg(unix)]
    #[test]
    fn scratch_file_and_dir_are_private() {
        // THREAT_MODEL backstop: the scratch persists best-effort-redacted
        // plaintext, so the file is 0600 and the dir it creates is 0700.
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("rusty-brain");
        let s = Scratch::at(sub.join("scratch.json"));
        s.append(Kind::Command, "echo hi");
        let file_mode = std::fs::metadata(sub.join("scratch.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            file_mode, 0o600,
            "scratch file must be 0600, got {file_mode:o}"
        );
        let dir_mode = std::fs::metadata(&sub).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            dir_mode, 0o700,
            "scratch dir must be 0700, got {dir_mode:o}"
        );
    }

    #[test]
    fn cross_agent_sessions_isolate_context_and_version_fold_but_not_fact_keys() {
        use rb_agents::AgentId::{ClaudeCode, Omp};
        let tmp = tempfile::tempdir().unwrap();
        let ns = Namespace::Project("proj".into());
        let open = |agent, ns, sid| Scratch::for_session(tmp.path(), agent, ns, sid).unwrap();
        let a = open(ClaudeCode, &ns, "shared");
        a.record_context(Default::default());
        let resumed = open(ClaudeCode, &ns, "shared");
        assert!(resumed.read().context_known);
        let original = a.fold_request_id("session_end", 0);
        assert_eq!(original, resumed.fold_request_id("session_end", 0));
        assert_ne!(
            original,
            rb_types::derived_request_id(&["shared", "session_end", "0"])
        );
        assert_eq!(
            a.fact_request_id("claude-code", "origin", "body"),
            rb_types::derived_request_id(&[
                "hook:fact:v1",
                "shared",
                "claude-code",
                "origin",
                "body"
            ])
        );
        for other in [
            open(Omp, &ns, "shared"),
            open(ClaudeCode, &ns, "another"),
            open(ClaudeCode, &Namespace::Project("other".into()), "shared"),
        ] {
            assert_ne!(a.path, other.path);
            assert_ne!(original, other.fold_request_id("session_end", 0));
            assert!(!other.read().context_known);
        }
    }

    #[test]
    fn durable_fact_sources_survive_end_and_identity_budget_does_not_evict() {
        let (_dir, scratch) = scratch();
        for index in 0..129 {
            scratch.seed_fact(CapturedFact {
                source: format!("actual-transcript; message=source-{index}"),
                text: format!("Decision: component-{index}: SQLite"),
                subject: Some(format!("component-{index}")),
                memory_id: format!("stored-{index}"),
                offset: index,
                block: 0,
                adapter: None,
                text_line: 0,
                retired: false,
            });
        }
        let before = scratch.read().facts;
        assert_eq!(before.len(), 128);
        assert_eq!(before[0].source, "actual-transcript; message=source-0");
        scratch.mark_checkpointed("summary-1");
        assert_eq!(scratch.read().facts, before);
        scratch.mark_folded(Some("summary-2"));
        assert_eq!(scratch.read().facts, before);
        assert!(scratch.read().is_empty());
    }

    #[test]
    fn old_fold_json_preserves_prior_and_rejects_a_losing_reservation() {
        let (dir, s) = scratch();
        let prior = id();
        let legacy = serde_json::json!({"prior_summary_id":prior,"fold_generation":7,"commands":["cargo test"]});
        std::fs::write(dir.path().join("scratch.json"), legacy.to_string()).unwrap();
        let mut winner = s.read();
        let mut loser = winner.clone();
        assert_eq!(winner.prior_summary_id.as_ref(), Some(&prior));
        let mut pending = PendingFold {
            kind: "session_checkpoint".into(),
            projection: Projection {
                digest: Some("A".into()),
                transcript: None,
            },
            diagnostics: String::new(),
            targets: vec![id()],
            read_clock: 0,
        };
        assert!(s.reserve_fold(&mut winner, pending.clone()));
        pending.kind = "session_end".into();
        pending.targets = vec![id()];
        assert!(!s.reserve_fold(&mut loser, pending));
        assert!(!s.settle_fold(&loser, None, None, true));
        assert_eq!(s.read(), winner);
    }

    fn add_active_retry_state(s: &Scratch) {
        let mut data = s.read();
        let projection = Projection {
            digest: Some("active".into()),
            transcript: Some("source".into()),
        };
        data.last_fold = Some(LastFold {
            summary_id: data.prior_summary_id.clone().unwrap(),
            projection: projection.clone(),
            terminal: false,
            retry_links: vec![id()],
        });
        data.pending_fold = Some(PendingFold {
            kind: "session_checkpoint".into(),
            projection,
            diagnostics: String::new(),
            targets: vec![id()],
            read_clock: data.read_clock,
        });
        data.pending_facts.push(PendingFact {
            key: "pending".into(),
            scope: None,
            predecessor: None,
            diagnostics: String::new(),
            offset: 1,
        });
        assert!(s.write(&data));
    }

    const LEGACY: &str = "scratch-project_proj-c98083a0dc633cf7-80a026ee7d87df4.json";

    #[cfg(unix)]
    #[test]
    fn a_long_path_alone_does_not_prove_a_legacy_entry_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = Scratch::unbound(dir.path().join(LEGACY));
        let err = std::io::Error::from_raw_os_error(libc::ENAMETOOLONG);
        assert!(!legacy.absent(&err));
    }

    #[cfg(unix)]
    #[test]
    fn oversized_legacy_basename_does_not_block_bounded_scratch_or_recall() {
        let dir = tempfile::tempdir().unwrap();
        let ns = Namespace::Project("p".repeat(240));
        let open = || Scratch::for_session(dir.path(), rb_agents::AgentId::Omp, &ns, "shared");
        let scratch = open().unwrap();
        scratch.record_context(Default::default());
        assert!(open().unwrap().read().context_known);
        let _held = scratch.lock().unwrap();
        assert!(matches!(open(), Err(ScratchError::Unavailable)));
    }

    #[test]
    fn legacy_scratch_refuses_pending_settled_retry_only_and_malformed_until_expiry() {
        use rb_agents::AgentId::{ClaudeCode, Omp};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LEGACY);
        let ns = Namespace::Project("proj".into());
        let open = |agent, session| Scratch::for_session(dir.path(), agent, &ns, session);
        for bytes in [
            r#"{"commands":["private"]}"#,
            r#"{"prior_summary_id":"summary"}"#,
            r#"{"fold_generation":2}"#,
            r#"{"pending_fold":{"kind":"session_checkpoint","projection":{},"diagnostics":"","targets":[],"read_clock":0}}"#,
            r#"{"pending_facts":[{"key":"k","diagnostics":"","offset":1}]}"#,
            "{malformed",
        ] {
            std::fs::write(&path, bytes).unwrap();
            for agent in [ClaudeCode, Omp] {
                assert!(matches!(open(agent, "shared"), Err(ScratchError::Legacy)));
                assert!(open(agent, "fresh").is_ok());
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
        }
        let age = |days| {
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(days * 86400))
                .unwrap()
        };
        age(2u64);
        prune_stale_in(dir.path());
        assert!(
            matches!(open(Omp, "shared"), Err(ScratchError::Legacy)),
            "corruption cannot prove absence of a retry"
        );
        age(31u64);
        assert!(open(Omp, "shared").is_ok());
        std::fs::write(&path, r#"{"commands":["expired"]}"#).unwrap();
        age(2u64);
        let fresh = open(Omp, "shared").unwrap();
        assert_eq!(fresh.read(), ScratchData::default());
        let _held = fresh.lock().unwrap();
        assert!(matches!(
            open(ClaudeCode, "shared"),
            Err(ScratchError::Unavailable)
        ));
        std::fs::write(&path, "{malformed").unwrap();
        age(31u64);
        assert!(matches!(
            open(ClaudeCode, "shared"),
            Err(ScratchError::Legacy)
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{malformed");
    }

    #[test]
    fn legacy_scratch_retains_ambiguous_retries_but_not_activity_after_one_day() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = Scratch::at(tmp.path().join(LEGACY));
        let mut snapshot = ScratchData {
            commands: vec!["private".into()],
            ..Default::default()
        };
        let pending = PendingFold {
            kind: "session_checkpoint".into(),
            projection: Projection {
                digest: Some("digest".into()),
                transcript: None,
            },
            diagnostics: String::new(),
            targets: vec![id()],
            read_clock: 1,
        };
        let aged = SystemTime::now() - Duration::from_secs(25 * 3600);
        snapshot.pending_fold = Some(pending.clone());
        assert!(legacy.write_at(&snapshot, Some(aged)));
        prune_stale_in(tmp.path());
        let compacted: ScratchData =
            serde_json::from_slice(&std::fs::read(&legacy.path).unwrap()).unwrap();
        assert!(compacted.commands.is_empty());
        assert_eq!(compacted.pending_fold, Some(pending));
        assert!(
            legacy.path.metadata().unwrap().modified().unwrap() <= aged + Duration::from_secs(1)
        );
        snapshot.pending_fold = None;
        snapshot.pending_facts.push(PendingFact {
            key: "retry".into(),
            scope: None,
            diagnostics: String::new(),
            predecessor: None,
            offset: 0,
        });
        assert!(legacy.write_at(&snapshot, Some(aged)));
        prune_stale_in(tmp.path());
        let compacted: ScratchData =
            serde_json::from_slice(&std::fs::read(&legacy.path).unwrap()).unwrap();
        assert_eq!(compacted.pending_facts, snapshot.pending_facts);
        let expired = SystemTime::now() - Duration::from_secs(31 * 86400);
        assert!(legacy.write_at(&snapshot, Some(expired)));
        prune_stale_in(tmp.path());
        assert!(!legacy.path.exists());
    }

    #[test]
    fn busy_pruning_cannot_resurrect_an_expired_payload() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("scratch-contended.json");
        let s = Scratch::at(path.clone());
        let previous = id();
        assert!(s.settle_fold(&s.read(), Some(&previous), None, true));
        s.record_context(Default::default());
        s.append(Kind::Command, "expired command");
        s.record_reads(ReadChannel::Injected, [id()]);
        add_active_retry_state(&s);
        let reserved = s.read();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(25 * 3600))
            .unwrap();
        let held = s.lock().unwrap();
        prune_stale_in(tmp.path());
        drop(held);
        assert!(s.read().commands.is_empty());
        s.mark_resumed();
        s.append(Kind::Command, "new command");
        let resumed = s.read();
        assert_eq!(resumed.commands, ["new command"]);
        assert_eq!(resumed.prior_summary_id, Some(previous));
        assert!(resumed.context_currentness_unknown && resumed.read_set.is_empty());
        assert_eq!(resumed.last_fold, reserved.last_fold);
        assert_eq!(resumed.pending_fold, reserved.pending_fold);
        assert_eq!(resumed.pending_facts, reserved.pending_facts);
    }

    #[test]
    fn expiry_during_a_fold_keeps_later_reads_but_prunes_clock_only_files() {
        for prune in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let s = Scratch::at(tmp.path().join("scratch-fold.json"));
            let clock_only = Scratch::at(tmp.path().join("scratch-clock.json"));
            assert!(s.settle_fold(&s.read(), Some(&id()), None, true));
            assert!(s.record_reads(ReadChannel::Injected, [id(), id()]));
            let snapshot = s.read();
            assert!(clock_only.write(&ScratchData {
                read_clock: 3,
                ..Default::default()
            }));
            for path in [&s.path, &clock_only.path] {
                std::fs::File::options()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_modified(SystemTime::now() - Duration::from_secs(25 * 3600))
                    .unwrap();
            }
            if prune {
                prune_stale_in(tmp.path());
                assert!(!clock_only.path.exists());
            }
            let late = id();
            assert!(s.record_reads(ReadChannel::Recalled, [late.clone()]));
            assert!(s.settle_fold(&snapshot, Some(&id()), None, true));
            assert_eq!(s.read().link_targets(), [late]);
        }
    }

    #[test]
    fn expiry_preserves_the_nonterminal_transcript_guard_after_link_recovery() {
        let summary_id = id();
        let data = ScratchData {
            prior_summary_id: Some(summary_id.clone()),
            last_fold: Some(LastFold {
                summary_id,
                projection: Projection {
                    digest: None,
                    transcript: Some("source".into()),
                },
                terminal: false,
                retry_links: vec![],
            }),
            ..Default::default()
        };
        assert_eq!(
            data.fold_identity(STALE_TTL_SECONDS + 1).last_fold,
            data.last_fold
        );
    }

    #[test]
    fn aged_fold_identity_survives_pruning() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("scratch-v2-resumed.json");
        let s = Scratch::at(path.clone());
        let previous = id();
        assert!(s.settle_fold(&s.read(), Some(&previous), None, true));
        s.append(Kind::Command, "private command");
        s.record_reads(ReadChannel::Injected, [id()]);
        add_active_retry_state(&s);
        let reserved = s.read();
        let age = |hours| {
            let modified = SystemTime::now() - Duration::from_secs(hours * 3600);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            modified
        };
        let modified = age(25_u64);
        prune_stale_in(tmp.path());
        // Verify physical compaction, not just the read-time projection.
        let data: ScratchData = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(data.prior_summary_id, Some(previous));
        assert_ne!(
            s.fold_request_id("session_end", data.fold_generation),
            s.fold_request_id("session_end", 0)
        );
        assert!(data.commands.is_empty() && data.read_set.is_empty() && !data.context_known);
        assert_eq!(data.last_fold, reserved.last_fold);
        assert_eq!(data.pending_fold, reserved.pending_fold);
        assert_eq!(data.pending_facts, reserved.pending_facts);
        assert!(path.metadata().unwrap().modified().unwrap() <= modified + Duration::from_secs(1));
        age(31_u64 * 24);
        prune_stale_in(tmp.path());
        assert!(!path.exists());
    }

    #[test]
    fn fold_request_ids_are_stable_per_generation_and_distinct_across_them() {
        let dir = tempfile::tempdir().unwrap();
        let s = Scratch::at(dir.path().join("scratch.json"));
        let first = s.fold_request_id("session_end", 0);
        assert_eq!(first, s.fold_request_id("session_end", 0));
        rb_types::validate_request_id(&first).unwrap();
        assert_ne!(first, s.fold_request_id("session_end", 1));
        assert_ne!(first, s.fold_request_id("session_checkpoint", 0));
        let other = Scratch::at(dir.path().join("other.json"));
        assert_ne!(first, other.fold_request_id("session_end", 0));
    }

    #[test]
    fn settling_a_fold_records_the_summary_and_optionally_clears() {
        let dir = tempfile::tempdir().unwrap();
        let s = Scratch::at(dir.path().join("scratch.json"));
        s.append(Kind::File, "src/lib.rs");
        // A checkpoint keeps the buffer.
        let before = s.read();
        assert!(s.settle_fold(&before, Some("cp"), None, false));
        let kept = s.read();
        assert_eq!(kept.files, vec!["src/lib.rs"]);
        assert_eq!(kept.prior_summary_id.as_deref(), Some("cp"));
        assert_eq!(kept.fold_generation, 1);
        // Settling with no id leaves the recorded summary in place.
        assert!(s.settle_fold(&kept, None, None, false));
        assert_eq!(s.read().prior_summary_id.as_deref(), Some("cp"));
        // A session end clears the buffer; a stale generation is refused.
        assert!(!s.settle_fold(&before, Some("stale"), None, true));
        assert!(s.settle_fold(&s.read(), Some("end"), None, true));
        let cleared = s.read();
        assert!(cleared.is_empty());
        assert_eq!(cleared.prior_summary_id.as_deref(), Some("end"));
        assert_eq!(cleared.fold_generation, 3);
    }

    // --- session read set ------------------------------------------------------

    fn id() -> String {
        rb_types::MemoryId::new().to_string()
    }

    #[test]
    fn a_memory_is_held_once_and_a_recalled_one_stays_recalled() {
        let (_d, s) = scratch();
        let (a, b) = (id(), id());
        s.record_reads(ReadChannel::Injected, [a.clone(), b.clone()]);
        s.record_reads(ReadChannel::Injected, [a.clone()]);
        s.record_reads(ReadChannel::Recalled, [b.clone()]);
        // Injected again later: still recalled, but its position is refreshed.
        s.record_reads(ReadChannel::Injected, [b.clone()]);
        let data = s.read();
        assert_eq!(data.read_set.len(), 2);
        let entry = |wanted: &str| data.read_set.iter().find(|e| e.id == wanted).unwrap();
        assert_eq!(entry(&a).channel, ReadChannel::Injected);
        assert_eq!(entry(&b).channel, ReadChannel::Recalled);
        assert!(entry(&b).at > entry(&a).at, "b surfaced last");
        // Not a memory id: not recorded, so no arbitrary text reaches the file.
        s.record_reads(
            ReadChannel::Recalled,
            ["the pool is opened lazily".to_string(), String::new()],
        );
        assert_eq!(s.read().read_set.len(), 2);
        // Nothing to record: no write at all.
        let (_d2, untouched) = scratch();
        untouched.record_reads(ReadChannel::Injected, Vec::<String>::new());
        assert!(!untouched.path.exists());
    }

    #[test]
    fn link_targets_put_recalled_first_then_the_most_recent_up_to_the_cap() {
        let (_d, s) = scratch();
        let injected: Vec<String> = (0..MAX_READ_LINKS + 10).map(|_| id()).collect();
        let recalled: Vec<String> = (0..5).map(|_| id()).collect();
        s.record_reads(ReadChannel::Injected, injected.clone());
        s.record_reads(ReadChannel::Recalled, recalled.clone());
        let targets = s.read().link_targets();
        assert_eq!(targets.len(), MAX_READ_LINKS);
        // Recalled first, most recent first...
        let mut expected: Vec<String> = recalled.iter().rev().cloned().collect();
        // ...then the most recently injected.
        expected.extend(injected.iter().rev().take(MAX_READ_LINKS - 5).cloned());
        assert_eq!(targets, expected);
        assert!(ScratchData::default().link_targets().is_empty());
    }

    #[test]
    fn a_full_read_set_evicts_the_oldest_injection_for_a_new_recall() {
        let (_d, s) = scratch();
        let injected: Vec<_> = (0..MAX_READ_SET).map(|_| id()).collect();
        s.record_reads(ReadChannel::Injected, injected.clone());
        let new_id = id();
        s.record_reads(ReadChannel::Recalled, [new_id.clone()]);
        let data = s.read();
        assert_eq!(data.link_targets()[0], new_id);
        assert_eq!(data.read_set.len(), MAX_READ_SET);
        assert!(!data.read_set.iter().any(|entry| entry.id == injected[0]));

        // Refresh the oldest injection before adding another distinct one.
        let latest = id();
        s.record_reads(ReadChannel::Injected, [injected[1].clone(), latest.clone()]);
        let data = s.read();
        assert_eq!(data.read_set.len(), MAX_READ_SET);
        assert!(!data.read_set.iter().any(|entry| entry.id == injected[2]));
        assert_eq!(
            data.link_targets()[..3],
            [new_id, latest, injected[1].clone()]
        );
    }

    #[test]
    fn a_full_recalled_set_rejects_injections_but_keeps_newer_recalls() {
        let (_d, s) = scratch();
        let recalled: Vec<_> = (0..MAX_READ_SET).map(|_| id()).collect();
        s.record_reads(ReadChannel::Recalled, recalled.clone());
        let before = s.read();
        s.record_reads(ReadChannel::Injected, [id()]);
        assert_eq!(s.read().read_set, before.read_set);

        let latest = id();
        s.record_reads(ReadChannel::Recalled, [latest.clone()]);
        let data = s.read();
        assert_eq!(data.link_targets()[0], latest);
        assert_eq!(data.read_set.len(), MAX_READ_SET);
        assert!(!data.read_set.iter().any(|entry| entry.id == recalled[0]));
    }

    #[test]
    fn the_read_set_is_bounded() {
        let (_d, s) = scratch();
        s.record_reads(ReadChannel::Injected, (0..MAX_READ_SET + 25).map(|_| id()));
        let data = s.read();
        assert_eq!(data.read_set.len(), MAX_READ_SET);
        // A member already present is still refreshed when the set is full.
        let first = data.read_set[0].id.clone();
        s.record_reads(ReadChannel::Recalled, [first.clone()]);
        let data = s.read();
        assert_eq!(data.read_set.len(), MAX_READ_SET);
        assert_eq!(data.link_targets()[0], first);
    }

    /// PR #121 review: a read recorded by another hook process after the
    /// fold took its snapshot was not linked, so a session end keeps it.
    #[test]
    fn a_read_recorded_after_the_folded_snapshot_survives_the_session_end() {
        let (_d, s) = scratch();
        let (folded, late) = (id(), id());
        s.append(Kind::File, "src/lib.rs");
        s.record_reads(ReadChannel::Injected, [folded.clone()]);
        let snapshot = s.read();
        // A late write and a refreshed ID both belong to the next fold.
        s.append(Kind::File, "src/new.rs");
        s.append(Kind::Command, "cargo check");
        s.record_reads(ReadChannel::Recalled, [late.clone(), folded.clone()]);
        assert!(s.settle_fold(&snapshot, Some("summary"), None, true));
        let after = s.read();
        assert_eq!(
            after
                .read_set
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec![folded.as_str(), late.as_str()]
        );
        assert_eq!(after.files, ["src/new.rs"]);
        assert_eq!(after.commands, ["cargo check"]);
        // The clock keeps counting, so the kept read stays the oldest.
        s.record_reads(ReadChannel::Recalled, [id()]);
        let later = s.read();
        assert!(later.read_set[0].at < later.read_set[2].at);
        // The next end, with nothing recorded after its snapshot, clears it.
        assert!(s.settle_fold(&later, None, None, true));
        let done = s.read();
        assert!(done.read_set.is_empty() && done.read_clock == 0);
    }

    #[test]
    fn the_read_set_goes_with_a_settled_session_end_and_stays_through_a_checkpoint() {
        let (_d, s) = scratch();
        s.append(Kind::File, "src/lib.rs");
        s.record_reads(ReadChannel::Injected, [id(), id()]);
        // A checkpoint keeps the buffer and the read set.
        assert!(s.settle_fold(&s.read(), Some("summary-1"), None, false));
        assert_eq!(s.read().read_set.len(), 2);
        // A session end clears both.
        assert!(s.settle_fold(&s.read(), Some("summary-2"), None, true));
        let data = s.read();
        assert!(data.read_set.is_empty() && data.read_clock == 0);
        assert_eq!(data.prior_summary_id.as_deref(), Some("summary-2"));
        // So does folding a session that had nothing to summarize.
        s.record_reads(ReadChannel::Recalled, [id()]);
        s.mark_folded(None);
        assert!(s.read().read_set.is_empty());
    }

    /// Task 5.5: the documentation shows the scratch's read-set format. The
    /// example in `docs/AGENTS.md` must be exactly what this code writes.
    #[test]
    fn the_documented_read_set_format_is_the_one_on_disk() {
        let doc = include_str!("../../../docs/AGENTS.md");
        let marker = "<!-- read-set-example -->";
        let after = doc
            .split_once(marker)
            .expect("docs/AGENTS.md carries the read-set example marker")
            .1;
        let example = after
            .split_once("```json\n")
            .expect("a json block follows the marker")
            .1
            .split_once("\n```")
            .expect("the json block is closed")
            .0;
        // The documented example parses as scratch data...
        let documented: ScratchData = serde_json::from_str(example).unwrap();
        assert_eq!(documented.read_set.len(), 2);
        // ...and writing the same read set produces the same JSON.
        let (dir, s) = scratch();
        s.record_reads(
            ReadChannel::Injected,
            documented
                .read_set
                .iter()
                .filter(|e| e.channel == ReadChannel::Injected)
                .map(|e| e.id.clone()),
        );
        s.record_reads(
            ReadChannel::Recalled,
            documented
                .read_set
                .iter()
                .filter(|e| e.channel == ReadChannel::Recalled)
                .map(|e| e.id.clone()),
        );
        let written: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("scratch.json")).unwrap(),
        )
        .unwrap();
        let documented_json: serde_json::Value = serde_json::from_str(example).unwrap();
        assert_eq!(written["read_set"], documented_json["read_set"]);
        assert_eq!(written["read_clock"], documented_json["read_clock"]);
        // Ids, channel and order of surfacing: nothing else is kept.
        for entry in written["read_set"].as_array().unwrap() {
            assert_eq!(entry.as_object().unwrap().len(), 3);
        }
    }
}
