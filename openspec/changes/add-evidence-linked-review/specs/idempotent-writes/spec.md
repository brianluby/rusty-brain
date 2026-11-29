# Spec Delta

## Purpose

Makes a retried memory write safe: a caller that repeats a write with the same request id gets the original result instead of a duplicate memory.

## ADDED Requirements

### Requirement: Remember accepts a request id
A remember request SHALL accept an optional request id of 1 to 64 characters from `A-Z`, `a-z`, `0-9`, `-`, `_`, `.` and `:`. An id that fails this rule SHALL be rejected. A request without an id SHALL behave as it does today. Request ids SHALL be scoped to the namespace of the write.

#### Scenario: Write with a valid id succeeds
- **WHEN** a client stores a memory with request id `sess-42:end`
- **THEN** the memory is stored and the response is the normal remembered result

#### Scenario: Malformed id is rejected
- **WHEN** a client stores a memory with a request id containing a space
- **THEN** the write is rejected with a validation error and nothing is stored

#### Scenario: Same id in two namespaces is independent
- **WHEN** two different namespaces each receive a write with request id `r1`
- **THEN** both writes store their own memory

### Requirement: A repeated request returns the original result
When a remember request carries a request id already used in the namespace with identical arguments, the system SHALL return the result of the first request and SHALL NOT store a memory, run a supersede, change confidence, or append to the operation log. The response SHALL indicate that it is a replay.

#### Scenario: Retry does not create a second memory
- **WHEN** a client sends the same remember request with the same request id twice
- **THEN** both responses name the same memory id, the second is marked as a replay, and the namespace contains one memory from those requests

#### Scenario: Retried supersede runs once
- **WHEN** a remember request that supersedes memory A is sent twice with the same request id
- **THEN** A is archived once and one replacement exists

#### Scenario: Replay after the memory was archived
- **WHEN** a request is replayed after its original memory was archived
- **THEN** the response names the original memory id and no new memory is created

### Requirement: Reusing an id with different arguments is rejected
When a remember request carries a request id already used in the namespace with different arguments, the system SHALL reject it with a `request_id_reused` error that names the memory the first request stored, and SHALL NOT store anything. Arguments SHALL be compared on every caller-supplied field of the write.

#### Scenario: Different content under the same id
- **WHEN** a client reuses request id `r1` with different content
- **THEN** the write is rejected with `request_id_reused` and the original memory is unchanged

#### Scenario: Replay after a hook write was collapsed into an older memory
- **WHEN** a hook write with a request id is collapsed into an existing memory by duplicate suppression and the same request is sent again
- **THEN** the replay names the surviving memory, the same id the first response named

#### Scenario: Different tags under the same id
- **WHEN** a client reuses request id `r1` with the same content and different tags
- **THEN** the write is rejected with `request_id_reused`

### Requirement: Request ids are remembered for a bounded time
The system SHALL honor a request id for 30 days after its first use. After that the id SHALL be treated as forgotten, whether or not maintenance has removed its record, and a later write with it SHALL be treated as a first use. Forgetting request ids SHALL NOT affect the memories they produced.

#### Scenario: Replay within the window
- **WHEN** a request is replayed 10 days after the original
- **THEN** it returns the original result as a replay

#### Scenario: Memories outlive their request ids
- **WHEN** a request id is forgotten after its retention window
- **THEN** the memory it produced is still stored and readable

### Requirement: A failed first attempt does not consume the id
A request id SHALL be recorded only when its write is stored. A request that is rejected or fails SHALL leave the id unused so the caller can retry with the same id.

#### Scenario: Retry after a rejected write
- **WHEN** a write with request id `r2` is rejected by validation and the caller corrects it and resends with `r2`
- **THEN** the corrected write is stored as a first use

### Requirement: Hook captures use deterministic request ids
The session-end hook SHALL send a request id derived from the session identity, the capture kind and the number of summary folds the session has already completed, so every attempt to store the same fold uses the same id and a resumed session's next fold uses a new one. The CLI SHALL let a caller supply a request id. Clients SHALL send a request id only to a daemon that advertises the capability.

#### Scenario: Retried session-end capture stores one summary
- **WHEN** the session-end hook runs twice for the same session because the first response was lost
- **THEN** the store contains one summary for that session

#### Scenario: Summary content changed between attempts
- **WHEN** the session-end hook retries with the same request id and a different summary text because the first response was lost
- **THEN** the hook learns the first summary's id from the `request_id_reused` rejection, stores the current summary under the next fold's request id as superseding it, and reports success

#### Scenario: Nothing observed is dropped when the first summary is unknown
- **WHEN** a `request_id_reused` rejection does not name the first summary
- **THEN** the hook keeps its buffered observations, moves to the next fold's request id, and reports success

#### Scenario: A fold settled by another hook run is not settled again
- **WHEN** a hook run receives its response after another run already settled the same fold and the session recorded new observations
- **THEN** the late run leaves the scratch unchanged

#### Scenario: Resumed session stores its next summary
- **WHEN** a session whose summary was already stored resumes and ends again
- **THEN** the new summary is sent with a different request id, is stored, and supersedes the earlier summary

#### Scenario: Old daemon is not sent an id
- **WHEN** a client is connected to a daemon that does not advertise the request-id capability
- **THEN** the client sends the write without a request id and it behaves as it does today
