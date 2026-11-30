# Follow-up: background anchor verification for the global namespace

- **Date:** 2026-11-29
- **Area:** anchor drift (`crates/rb-agents/src/daemon.rs` `spawn_anchor_verify`,
  `crates/rb-config/src/anchor_verify.rs`, `crates/rusty-brain/src/anchors.rs`,
  migration `017_anchor_hashes.sql`)
- **Status:** Deferred by decision (2026-11-29). The background pass is
  skipped for every namespace that is not a project namespace.
- **Severity:** Gap, not a defect. Nothing is reported wrongly today.

## What is skipped

At session start the hooks launch `rusty-brain anchors verify` as a detached
process so that drift on memories nobody injected still reaches the review
queue. `spawn_anchor_verify` launches it only for `Namespace::Project`. For
`Namespace::Global` (and `Namespace::Session`) it does nothing and returns
success.

So a memory in the global namespace with a content-hashed file anchor:

- is never checked by the background pass, and so never enters the review
  queue as `anchor_changed` unless someone runs the pass by hand;
- never gets the state-bound observations recall staleness needs, so its
  staleness is always decided by the commit rule;
- is still checked at injection time, and by `rusty-brain anchors verify`
  run by hand from a directory outside any repository.

## Why it is skipped

Two reasons, one accidental and one real.

1. **Accidental.** The pass is told its namespace with `--namespace`, and the
   CLI treats that value as a bare project name. There is no way to name the
   global namespace with it. Passing the stored form (`project:name`,
   `global`) was the original bug: the CLI read it as a project literally
   called `project:name` and verified an empty namespace.

2. **Real.** Anchor paths are relative to the git worktree root, or to the
   current directory when there is no repository
   (`anchor_verify::project_root`). The global namespace is what a hook
   resolves to outside a repository, so it is shared by every such directory.
   A pass launched from directory B would look for files anchored from
   directory A under B, find none, and report each as `missing`. That would
   put false `anchor_changed` items in the review queue and, with a state-bound
   observation, mark sound memories stale. A project namespace does not have
   this problem because every checkout resolves paths against its own root.

Fixing only the first reason would turn the gap into wrong results, which is
why the skip was kept.

## The same hazard exists elsewhere

The skip does not remove the hazard from two paths that predate this note and
were left unchanged:

- the injection-time check (`crates/rb-hooks/src/drift.rs`) verifies the
  anchors of injected global memories against the current directory;
- a manual `rusty-brain anchors verify` outside a repository does the same
  for the whole global namespace.

Both can report a global memory's file as missing when the session simply
started somewhere else. Any fix should cover them too.

## What a fix needs

- **Record where an anchor was captured.** Store the capture root with each
  hashed anchor (a new nullable column on `memory_anchors`; existing rows stay
  NULL). Open question: the absolute path is machine-specific and would travel
  in exports and any future sync, so a stable per-directory identifier may be
  better than the path itself.
- **Verify only matching anchors.** A pass, and the injection check, compare
  an anchor only when its capture root equals the root they resolved. An
  anchor from another root is left alone: no observation, never `missing`.
- **Let the pass name any namespace.** Give the launcher a way to pass the
  exact namespace (for example a separate flag taking the stored form) so the
  skip in `spawn_anchor_verify` can be removed.
- **Work-list order.** `hashed_anchors` orders by longest-unverified first.
  Anchors a pass must skip for a root mismatch would stay at the front
  forever; the listing needs to filter by root, or skipped anchors need their
  own ordering.

## When to revisit

- Hashed anchors in the global namespace become common enough to matter
  (count them: `memory_anchors` rows with `file_hash IS NOT NULL` whose
  namespace is `global`).
- A user reports a global memory flagged `missing` after working from another
  directory (the pre-existing hazard above).
- Session namespaces start receiving captures with file anchors.
