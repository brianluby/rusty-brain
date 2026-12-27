# memory-backups Specification

## Purpose

Allow an operator to export portable content or keep a complete, verifiable recovery copy of one local memory namespace while writes continue.

## Requirements

### Requirement: Consistent complete export
A successful export SHALL contain exactly the matching active records of the selected namespace at one consistent point, sorted by memory ID. Neither list limits nor transport frame sizes SHALL truncate the result. The command SHALL fail visibly on incomplete reads, encoding or output errors, without starting a model provider.

#### Scenario: Match beyond the first thousand
- **WHEN** a namespace contains 1,501 active records and only the oldest matches all filters
- **THEN** an unfiltered JSON export contains all 1,501 distinct IDs and the filtered export contains that one record

#### Scenario: Large records with daemon unavailable
- **WHEN** a stored record including its relations exceeds one wire frame and the daemon is down
- **THEN** export includes the complete record and does not require network access

#### Scenario: Concurrent replacement
- **WHEN** a keyed decision is replaced between reading the first and last batches
- **THEN** the export contains exactly one active holder with relationships from the same state, or reports failure

### Requirement: Verifiable logical recovery snapshot
Default JSON backup SHALL capture all authoritative in-scope state, including inactive and restricted memories, lineage, evidence, review and retry state, at one consistent point. It SHALL identify its version, source, namespace, creation time, schema, model, dimensions, representation, section counts and integrity digest. It SHALL NOT include foreign records or claim success if required state cannot be represented.

#### Scenario: History and restrictions
- **WHEN** the namespace contains a superseded decision, a disputed successor, an archived record, a quarantined record, anchors and pending reviews
- **THEN** the snapshot contains each record exactly once with its restrictions, relationships and review state, not just the active export

#### Scenario: Unrepresentable relationship
- **WHEN** an edge crosses the namespace boundary and cannot be preserved without exporting foreign identifiers
- **THEN** recovery backup fails without publishing or pruning and reports the scope problem without exposing the foreign record

#### Scenario: Empty versus missing database
- **WHEN** the namespace is empty in an initialized database
- **THEN** a valid zero-count snapshot is distinguishable from an unreadable or missing database, which fails without publishing

### Requirement: Private verified publication
Backup SHALL publish only a complete, private artifact after validation and durable staging. It SHALL report the artifact's class, path, counts and pruning outcome. Portable formats SHALL NOT be presented as recoverable. An interrupted or failed creation SHALL leave previously valid backups intact.

#### Scenario: Interrupted or damaged staging
- **WHEN** writing, validating or syncing fails, including missing sections or incorrect row counts
- **THEN** the operation reports failure and neither advertises a partial artifact nor removes a valid backup

#### Scenario: Concurrent publishers
- **WHEN** two backups contend for the same publication name
- **THEN** neither replaces a completed file, and only verified files appear in the completed listing

### Requirement: Scoped rotation
Retention SHALL reject zero before writing and keep the newest requested number of valid completed backups of the same store, namespace and format only after successful publication. Listing SHALL identify legacy files separately. Rotation SHALL ignore partial, unrelated, legacy and symbolic-link entries and report cleanup failures separately from creation.

#### Scenario: Isolation
- **WHEN** two databases and multiple namespaces share a backup parent and one namespace writes with retention one
- **THEN** only its older completed backups of the same class and format are eligible for removal, never the just-published file

#### Scenario: Independent copies and overlapping backups
- **WHEN** two paths share a copied site identity and two backups of one path run concurrently with retention one
- **THEN** the other copy's artifacts remain untouched and an older read cannot finish later and evict the newer recovery point

#### Scenario: Invalid retention
- **WHEN** the operator requests retention zero
- **THEN** the command fails without changing any backup file
