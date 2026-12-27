# session-capture Specification

## Purpose

Capture what the current session actually established without turning host scaffolding, another session's work or a previous memory into new human decisions.

## Requirements

### Requirement: Own-session evidence only
Claude Code and OMP SHALL establish the active session from the hook and classify origin and ownership before selecting any goal, proposal, decision, correction or tool observation. They SHALL exclude foreign, copied, delegated and subagent records. A missing or ambiguous ownership boundary in a known fork SHALL NOT be treated as verified local history.

#### Scenario: Copied Claude parent prefix
- **WHEN** a fork contains unstamped parent prompts, queued text and assistant lines stamped with another request session or a foreign fork source, then a local exchange
- **THEN** the entire inherited prefix through the last foreign copy marker is excluded, including its otherwise unmarked turns
- **AND** only the attributable local exchange contributes evidence, even when the copied lines use the child's session ID

#### Scenario: Continuation and missing boundary
- **WHEN** lines identify another session, or a known fork's ownership boundary falls in the omitted middle of a bounded window
- **THEN** explicitly foreign and ambiguous inherited records contribute no goal, fact, adoption, correction or outcome
- **AND** identifiable local records survive and uncertainty is reported without claiming the unseen interval was examined

#### Scenario: OMP branch transition, cancellation and resume
- **WHEN** the host checkpoints a branch or switch, cancels one transition, later opens a child containing parent history, then resumes the original session
- **THEN** the old session keeps accepting its own queued captures until it actually closes, the child excludes the inherited prefix and the original retains its own evidence
- **AND** a branch whose origin cannot be disambiguated never converts ambiguous history into human policy

### Requirement: Structural noise exclusion
The adapters SHALL exclude system, developer, agent assignment, internal instruction, task notification, sidechain, compaction and injected-memory material even inside user-role records. They SHALL keep separately attributable surrounding human text. Untrusted fields and stripped text SHALL NOT create new statements, consume the initial-goal slot, or enter stored metadata.

#### Scenario: Host records look like policy
- **WHEN** meta or compact-summary messages, sidechains, assigned work, custom recall messages, operational instructions, nonhuman queued commands or task events contain labeled decisions or corrections
- **THEN** those messages produce no facts, summaries, supersession or retirement, even with a user role or a valid message ID
- **AND** an owned human queued command and genuine one-off human task remain eligible goals without becoming standing policy

#### Scenario: Mixed wrappers and recalled data
- **WHEN** a real question and a separate human decision surround a host wrapper or a rendered Rusty Brain injection containing other apparent decisions
- **THEN** only the human question and decision survive, with original source order and attribution
- **AND** nested, split or unfinished wrappers cannot leak a decision or splice fragments into a new confirmation

#### Scenario: Initial OMP goal follows machine traffic
- **WHEN** the oldest branch records contain an assignment and a recalled message, followed by a genuine prompt and enough later activity to exceed the window
- **THEN** the retained initial goal is the genuine prompt, not either machine record, and recent complete evidence remains eligible

### Requirement: Attribution does not grant authority
Only a complete, attributable human statement or an explicit adoption of one complete, uniquely named retained assistant proposal SHALL confirm a fact. Capture SHALL preserve actual source positions and status, scoped corrections, curation protection, redaction and agent-attested trust. Assistant claims, tool observations, rejected proposals, fenced examples and truncated statements SHALL NOT become confirmed decisions.

#### Scenario: Scoped adoption and literal wording
- **WHEN** a human adopts one complete named proposal inside an incomplete window, confirms a quoted error string, or labels a preference containing constraint language
- **THEN** qualification, proposal source, human source and correct fact type survive
- **AND** ambiguous, excluded, partial or fenced proposals and a bare yes do not authorize adoption

#### Scenario: Only genuine corrections retire facts
- **WHEN** a checkpoint stores two decisions and a subsequent message includes a delegated correction followed by a genuine later correction for the same subject
- **THEN** only the genuine correction can supersede a matching earlier decision and only after a durable write
- **AND** a refused retirement remains pending for retry even if a later window omits the correction, a curated fact is not retired, and corrected evidence is not reintroduced as a goal

#### Scenario: Protected predecessor blocks replacement
- **WHEN** the newest matching predecessor is human-curated and the daemon refuses a correction
- **THEN** the hook signals an unresolved correction without storing a competing decision or claiming it took effect, and the prior fact remains protected

#### Scenario: Multiple tool results share a status
- **WHEN** two calls return identical status text in different blocks of one message and a third result has no unambiguous matching call
- **THEN** the first two remain distinguishable by actual message location, block and call identity; the third is not attributed to a guessed call
- **AND** statuses distinguish observed failure, success and unknown, independent of assistant claims, with no raw result bodies or fabricated IDs

### Requirement: Substantive summaries only
Folds SHALL admit a summary only when at least one filtered human goal, decision or concrete session observation will actually be rendered. Read IDs, generic statuses, unconfirmed assistant prose, diagnostics, omitted-window metadata and ambient working-tree changes alone SHALL NOT create or replace a summary. File anchors SHALL describe only admitted session-attributed paths.

#### Scenario: Noise-only fold after useful work
- **WHEN** a checkpoint stored a useful summary and a later fold sees only unavailable, oversize, incomplete-header, all-filtered, notification, tool-status or injection data, possibly with unrelated dirty files
- **THEN** no new summary or links are written from that noise, no prior summary is superseded, and recoverable work is not acknowledged as stored

#### Scenario: Independent useful scratch
- **WHEN** the transcript is unavailable but a real session write or command is the only evidence in a first fold
- **THEN** a redacted summary of the observed activity can be stored with honest coverage, without attributing unrelated dirty files
- **AND** listed admitted file anchors retain the existing project-bound hashing and unhashed fallback rules

### Requirement: Idempotent lifecycle folds
Checkpoints, pre-compaction and session end SHALL reuse an acknowledged unchanged projection within active session state. Material changes SHALL remain eligible for a superseding fold. Repetition SHALL NOT duplicate confirmed facts or bypass pending retirement, retry, eligibility or read-set work. Stop SHALL remain a no-op for capture.

#### Scenario: Repeated checkpoint then shutdown
- **WHEN** identical retained evidence, file hashes and selected dependencies are folded at a checkpoint, another checkpoint, pre-compaction and shutdown, varying only timestamps and diagnostic counts
- **THEN** there is one summary write and one set of facts with stable IDs, not an archive chain of duplicates
- **AND** checkpoint activity is retained until the successful terminal settlement; repeating that end without new work does not replace the summary with a smaller transcript-only copy

#### Scenario: Material work changes
- **WHEN** a statement changes without changing transcript length, a late correction appears, an admitted file's hash changes, or the selected dependency membership changes during an active checkpoint sequence
- **THEN** the new evidence or dependency set is processed without suppressing the changed fold and only one current session summary remains after successful supersession

#### Scenario: Unacknowledged or racing fold
- **WHEN** a write loses its response, its next boundary is of a different kind, or a late reply arrives after another settlement
- **THEN** unacknowledged work is not mistaken for successful capture, a retry of the same pending write uses its original request identity, and stale settlement does not discard newer work
- **AND** changed retries preserve the existing bounded refold and most recent known predecessor on a second collision

### Requirement: Bounded fail-open capture
Hooks SHALL continue the agent on errors, preserve existing time and byte budgets and process no additional unbounded transcript history. They SHALL redact persistent evidence and diagnostics, retain no raw transcript or successful tool body in capture state, and disclose partial coverage without inventing counts or source handles.

#### Scenario: Mixed failures and clipping
- **WHEN** a branch getter throws, a line is torn, a multi-block message clips, a daemon or scratch update fails, or the hook exhausts its budget
- **THEN** the agent continues, no clipped policy is confirmed, no failed write is marked acknowledged, and retained values expose neither planted secrets nor hidden reasoning
- **AND** an aligned file tail keeps its complete reversal and adapter omissions remain unknown rather than becoming zero
