# memory-recovery Specification

## Purpose

Recover a trusted snapshot of one namespace without overwriting independent work, elevating restricted memories or confusing portable content with recovery state.

## Requirements

### Requirement: Explicit trusted recovery
Recovery SHALL require deliberate operator selection of a trusted recovery file and the same target namespace. Before mutation it SHALL verify the complete artifact, its scope, schema, compatibility, identities and internal references. Dry run SHALL report planned additions, unchanged records, conflicts and invalid input without starting a daemon, creating a target or writing to it.

#### Scenario: Corruption or mismatched scope
- **WHEN** a section is missing, a digest or count differs, a record belongs to a foreign namespace, or a required endpoint is absent
- **THEN** recovery fails without applying any data and without trying portable import

#### Scenario: Live writer or incompatible model
- **WHEN** another server owns the target or the existing target uses a different embedding space
- **THEN** recovery refuses the operation without replacing files, changing model configuration or downloading anything

### Requirement: Authority and history survive recovery
Recovery SHALL preserve IDs, original timestamps, content and metadata, confidence, trust, provenance, curation, restrictions, archive and supersession state, named choices, links, hashes and observations, feedback, pending review and request replay semantics. Previously ineligible memories MUST NOT gain eligibility. Index reconstruction SHALL NOT depend on model inference.

#### Scenario: Clean installation
- **WHEN** a verified snapshot is recovered into a fresh store and the daemon restarts
- **THEN** detail and history expose the original records, recall and context exclude restricted and inactive records, and current choices, disputes and pending evidence reviews agree with the source

#### Scenario: Request replay
- **WHEN** the original write is retried within its original replay window after recovery
- **THEN** the original receipt is returned without another write, and the original expiry is not extended

### Requirement: Nonconflicting atomic installation
Recovery SHALL add missing state, leave identical state and unrelated records untouched and reject the entire snapshot on any conflicting identity, active key, relationship, restriction, purge marker, history or unexpired receipt. Interruption SHALL yield either the previous state or the complete new state. Repeated recovery SHALL NOT create duplicate records, links or lifecycle events.

#### Scenario: Populated target
- **WHEN** an identical subset and unrelated memories exist in a populated target
- **THEN** recovery adds only the missing data, preserves existing state and succeeds as a no-op on immediate repetition

#### Scenario: Conflicting decision or identity
- **WHEN** one named choice has another holder, a matching ID differs or was purged, or an existing edge or receipt has different meaning
- **THEN** no additions commit, and a conflict is reported without disclosing other namespaces

#### Scenario: Additional target evidence
- **WHEN** an otherwise identical record is contradicted by another target record, or a recovery watermark would hide a target-only dependency event
- **THEN** recovery rejects the snapshot without suppressing either warning or changing either record

#### Scenario: Renamed namespace with purged source
- **WHEN** a renamed namespace with a surviving purge warning is recovered into a store that reuses its prior name
- **THEN** the warning and retry semantics survive only in the recovered namespace and the reused name exposes no imported IDs in change replay

#### Scenario: Interrupted recovery
- **WHEN** a fault occurs after inserting memories but before completing relationships and indexes
- **THEN** reopening shows no partial recovery and a retry of the same verified snapshot can complete

### Requirement: Safe portable compatibility
Ordinary portable restore SHALL validate version, completeness and row scope and retain redaction, explicit target selection and per-item key conflict handling. It SHALL NOT accept arbitrary authority claims, reactivate retired records or silently loosen restrictions. Unsupported or ambiguous recovery input SHALL fail before writing.

#### Scenario: Legacy historical data
- **WHEN** a v1 file contains an unclassified historical record with neither channel nor source
- **THEN** it remains excluded from recall and context, including after a restart

#### Scenario: Legacy restrictions are not representable
- **WHEN** a v1 row would become less restricted by importing it under a new identity
- **THEN** it is refused with a reason rather than imported with increased authority or eligibility

#### Scenario: Known dispute or missing review evidence
- **WHEN** a portable record is disputed, flagged for review, or has dependency evidence but no reliable review coverage
- **THEN** ordinary import refuses that item with a reason instead of creating an unqualified answer

#### Scenario: Truncated input
- **WHEN** a file or stdin exceeds the portable input limit, has invalid UTF-8, mismatched counts or an unsupported version
- **THEN** restore reports an error without applying a prefix of that input
