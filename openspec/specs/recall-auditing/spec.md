# recall-auditing Specification

## Purpose

Let clients distinguish a ranked recall whose persisted inputs came from one verified corpus state from a useful but unverified result assembled during change.

## Requirements

### Requirement: Evidence covers the whole read
A supported store SHALL supply a snapshot for a successful, stable and fully observed ranked read, including an empty or abstained read. The snapshot SHALL cover all persisted inputs from first candidate lookup through final annotation. If any covered state changes during those reads, the response SHALL omit the snapshot rather than claim a consistent result.

#### Scenario: Stable hit and stable abstention
- **WHEN** a hit, an empty search and a quality refusal read unchanged data successfully
- **THEN** each response identifies the same retrieval generation and reports the correct namespace-wide count including archived rows and latest authored update, with zero count and timestamp for an empty namespace

#### Scenario: Write between channels
- **WHEN** a feedback or supersession commit separates keyword lookup from vector, filter-probe, graph or candidate hydration reads
- **THEN** the response has no snapshot even if the number of rows and newest timestamp did not change

#### Scenario: Late evidence change
- **WHEN** an anchor observation, dependency resolution or contradiction is committed after ranking and before the last annotation completes
- **THEN** a post-hoc snapshot is not attached, even if the winning ID stays the same

### Requirement: Generation covers shared and unjournaled inputs
Within one upgraded store lineage, any committed change to persisted retrieval inputs SHALL advance the ranked-recall generation, even if it leaves authored times and replay history unchanged or is later reversed. Row counts, timestamps and returned evidence SHALL remain scoped to the requested namespace. Conservative extra invalidations are permitted; access-only maintenance and rolled-back changes SHALL NOT advance the generation.

#### Scenario: Unjournaled maintenance
- **WHEN** a vector is replaced with unchanged model and input stamps, the embedding space or index is replaced, or an observation changes at the same clean HEAD
- **THEN** stable recalls before and after have different generations, including after reopen, without requiring a fictitious authored edit or replay event

#### Scenario: Shared ranking statistics
- **WHEN** another namespace changes the shared keyword corpus during a local query
- **THEN** the overlapping read is unverified and a later stable read has a changed generation without disclosing foreign rows, identifiers, counts or timestamps

#### Scenario: Restore, scrub and round trips
- **WHEN** recovery changes local state, a scrub changes text, a link or reviewed event changes, a record is purged, or a namespace is moved away and back
- **THEN** an earlier generation cannot be reused merely because row count, timestamp or visible IDs match again

#### Scenario: Non-input activity
- **WHEN** the only intervening events are buffered or flushed access increments and an aborted write
- **THEN** a stable recall retains the same fingerprint; any later committed importance recalibration advances it

### Requirement: Missing evidence is not a search failure
Missing, invalid, contended or failed audit samples, or a failed best-effort persisted annotation lookup, SHALL leave the retrieval unverified. The audit SHALL NOT block on a writer, retry retrieval, change ranking, hide required-read failures, change reasons or alter access accounting. Existing stable-context consistency and repository checks SHALL remain independent.

#### Scenario: Either sample is unavailable
- **WHEN** either endpoint is unsupported, missing, busy, invalid or errors, or continuous writes prevent agreement
- **THEN** ordinary retrieval returns once without a snapshot, with the same selected results, scores and status as without auditing, one access credit per served ID and none for withheld IDs

#### Scenario: Disclosure or filter fails
- **WHEN** a best-effort dispute, anchor or dependency lookup fails
- **THEN** recall keeps its existing warning or fallback behavior without a snapshot, while a failed mandatory dispute filter still fails the request

#### Scenario: Context remains stricter
- **WHEN** stable context cannot validate its own corpus or live repository observations
- **THEN** it does not silently return an unverified context; ordinary foreign-namespace writes alone do not invalidate that namespace-scoped check

### Requirement: Compatible, bounded claims
UDS, HTTP and MCP SHALL carry a validated snapshot only in the existing optional field. Missing evidence SHALL mean unverified, never an empty corpus or a reproducible result. A fingerprint SHALL describe persisted retrieval inputs only within the same store lineage, namespace, operation and scheme, not an exact replay of a provider, query, clock, repository or response.

#### Scenario: Old peer or omitted field
- **WHEN** a client receives no snapshot from an older peer or a contested read interval
- **THEN** the results remain usable but cannot count as verified; no client substitutes a later query or all-zero fingerprint

#### Scenario: Independent runs
- **WHEN** two evaluations use different stores, revisions of the audit scheme, operations or external inputs
- **THEN** equal triples alone are not evidence that the two evaluations were reproducible
