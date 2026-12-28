# Spec Delta

## Purpose

Help operators predict which project memory a checkout will use and prepare a portable identity without changing history, importing data or trusting a worktree edit.

## ADDED Requirements

### Requirement: Offline preview distinct from seeding
`rusty-brain init --project` SHALL preview by default, with optional `--name NAME` and the existing `--json` output mode. Project mode SHALL NOT seed, contact or start a daemon, access memory storage, fetch remote data, run inference, install anything or change Git, user pins or configuration. Only explicit project apply can create the repository identity file.

#### Scenario: Preview before installation
- **WHEN** the operator previews a named project with no daemon, socket or database
- **THEN** text and JSON report the current scope and source, target, proposed scope after commit, blockers and next action without writing files or prompting
- **AND** the report omits raw file contents, unrelated pins, credentials, unescaped control characters and full personal paths

#### Scenario: Existing seed calls stay distinct
- **WHEN** `init` is called without project-mode options
- **THEN** existing seed, dry-run, list and undo behavior remains unchanged
- **AND** project options without `--project`, or project mode combined with seed options or `--accept-namespace-override`, fail before any pin, seed or connection attempt

### Requirement: Explain actual resolution and masking
Project preview and project audit SHALL derive the same scope, source and comparisons for matching inputs; the audit omits literal names. They SHALL distinguish effective resolution from detection without overrides. Nonblank CLI flag wins over environment, then root identity committed at HEAD, eligible nearest frontmatter, Git root basename, start directory basename, then global. Unknown evidence SHALL NOT be presented as verified absence.

#### Scenario: Explicit override hides the checkout
- **WHEN** `--namespace chosen` and `RUSTY_BRAIN_NAMESPACE=env` mask a committed name `shared`
- **THEN** the report gives `project:chosen` from the flag, identifies the environment override and shows `project:shared` without overrides
- **AND** apply refuses with instructions to clear overrides; a blank flag alone does not mask detection, and an explicit `global` names `project:global`, not global scope

#### Scenario: Local frontmatter trust
- **WHEN** a subdirectory's nearest `CLAUDE.md` claims a name different from the root basename without a matching per-root local pin
- **THEN** detection reports the rejected claim and root fallback, not an ancestor's project or a pin belonging to another checkout
- **AND** a matching pin permits that claim only in the absence of higher precedence; a matching basename needs no pin and a nearer file without a project ends the search

#### Scenario: Unsafe or unavailable root
- **WHEN** a directory is outside Git, bare, unborn, lacks a usable name, or a bounded probe cannot establish a safe checkout and readable HEAD
- **THEN** the report distinguishes known fallback from unavailable evidence, flags any actual global fallback and refuses apply without guessing a root or writing globally

### Requirement: Checkout-specific committed identity
Onboarding SHALL inspect the containing worktree's root, HEAD, index and working copy separately for `.rusty-brain.toml`. Only a valid committed namespace contributes repository identity. It SHALL NOT derive identity from remotes, branch names, the common Git directory, a parent repository or the installer location.

#### Scenario: Clone, linked worktree and fork
- **WHEN** differently named clones, a linked worktree and a fork contain the same committed name
- **THEN** absent overrides each resolves to that project even from a subdirectory, with a warning that a fork can unintentionally share memory
- **AND** a linked worktree on a different HEAD uses its own committed name or normal fallback; a nested repository uses its own root

#### Scenario: Local edits do not activate a pin
- **WHEN** the committed file has been modified, staged differently, deleted locally or is conflicted
- **THEN** preview reports the discrepancy and committed result and apply refuses repair or replacement
- **AND** a new uncommitted file, even staged, never overrides detection; malformed or empty committed identity reports the fallback and blocks automatic replacement

### Requirement: Explicit create-only publication
Only `init --project --apply --name NAME` with an unambiguous project name and rechecked safe inputs SHALL publish a complete namespace-only file at the worktree root. It SHALL never overwrite, follow an unsafe path, stage, commit, or silently accept conflicting identity. Refusals SHALL exit nonzero with an actionable reason. Matching clean or pending identity SHALL be reported without rewriting it.

#### Scenario: Create from a subdirectory and repeat
- **WHEN** HEAD, index and disk have no identity file, unrelated files are dirty and the operator applies `--name team-api` from `src/`
- **THEN** only the root `.rusty-brain.toml` is created with `namespace = "team-api"`, marked pending manual commit; other files, index, refs and effective resolution are unchanged
- **AND** another identical apply reports pending without modification, and after a manual commit it reports active without rewriting

#### Scenario: Conflicts and ambiguous names
- **WHEN** the name is absent, blank, reserved for scope syntax, unsafe or conflicts with an existing repository file or applicable local override pin
- **THEN** apply fails without changing identity or suggesting an automatic migration

#### Scenario: Unsafe filesystem or concurrent change
- **WHEN** an input is oversized, unreadable, special or symlinked, the root is redirected, a probe fails, the checkout changes during validation or another writer creates the target first
- **THEN** apply refuses unsafe publication, never exposes a partial identity or overwrites or removes another writer's file, and identifies any uncertain publication outcome for manual inspection

### Requirement: Bounded comparison and operator-controlled cutover
Preview SHALL compare only explicit `--compare PATH` checkouts and `--previous-name NAME` project identities against current and proposed checkout scopes. It SHALL label potential sharing and stranded history as risks, never as proof of a collision, ownership, uniqueness, memory counts or orphaned records. It SHALL NOT scan for repositories, enumerate stored namespaces or move memories.

#### Scenario: Same name and split history
- **WHEN** another supplied checkout resolves to the proposed name and the old name differs
- **THEN** preview warns of possible sharing and history left under the old name, distinguishing intentional clones from unrelated projects as an operator decision
- **AND** missing comparisons or inaccessible paths report limited or unknown coverage, never a global all-clear

#### Scenario: Recovery and trust boundaries
- **WHEN** an operator plans to switch live usage or undo the change
- **THEN** guidance calls for verified original-namespace backups before cutover, manual review and commit, fresh resolution in each client and rollback by removing only an unchanged new untracked file or reverting the committed pin manually
- **AND** it explains how to select the old project explicitly, that no rows moved, and that separate trust domains require separate protected stores and sockets with access isolation, not merely different names
