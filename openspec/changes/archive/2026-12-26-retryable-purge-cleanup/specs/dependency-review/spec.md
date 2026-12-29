# Spec Delta

## MODIFIED Requirements

### Requirement: Dependents are flagged when a dependency is retired or marked wrong
The review queue SHALL list an active memory under `dependency_changed` when a dependency is superseded, archived, hard-purged, or receives `wrong` feedback after the link was created and after any prior review of that dependency. The item SHALL identify the dependency and the triggering event. A review request that names a batch policy SHALL NOT list these items, and batch policies SHALL NOT resolve them.

#### Scenario: Superseded dependency flags its dependent
- **WHEN** memory A is superseded by A2 and memory B has an `extends` link to A
- **THEN** the review queue contains a `dependency_changed` item for B naming A and the event `superseded`

#### Scenario: Wrong feedback flags derived summaries
- **WHEN** memory A receives `wrong` feedback and session summary S has a `derived_from` link to A
- **THEN** the review queue contains a `dependency_changed` item for S naming A and the event `marked_wrong`

#### Scenario: Helpful feedback does not flag
- **WHEN** memory A receives `helpful` or `stale` feedback
- **THEN** no `dependency_changed` item is created for A's dependents

#### Scenario: Events before the link existed do not flag the dependent
- **WHEN** active memory A receives `wrong` feedback and B then links to A with `derived_from` in the same second
- **THEN** the earlier feedback does not create a `dependency_changed` item for B
- **AND** if A is subsequently archived, B is flagged for the archive only

#### Scenario: Archived dependents are not listed
- **WHEN** memory A is superseded and its dependent B is already archived
- **THEN** no review item is created for B

#### Scenario: Purge supersedes a prior warning
- **WHEN** a linked source is purged directly or after archival, even if the archive event was previously acknowledged
- **THEN** each live direct dependent in its namespace is listed with the source ID and purge event, without any original source text, and no other namespace gains a warning

### Requirement: Propagation advances one hop per trigger
A `dependency_changed` flag SHALL NOT by itself flag the flagged memory's own dependents. Those dependents SHALL be flagged only when the flagged memory is in turn superseded, archived, hard-purged or marked wrong.

#### Scenario: Flag does not cascade
- **WHEN** C depends on B, B depends on A, and A is superseded
- **THEN** B is listed under `dependency_changed` and C is not

#### Scenario: Resolution that retires the dependent continues the chain
- **WHEN** the reviewer then archives B
- **THEN** C is listed under `dependency_changed` naming B and the event `archived`

#### Scenario: Purging a source does not delete a dependent
- **WHEN** C depends on B, B depends on A via more than one dependency link, D merely references A and only A is purged
- **THEN** B has one new purge warning about A, C and D have none and all three remain unchanged otherwise

## ADDED Requirements

### Requirement: A purge warning survives without its source
A purge warning SHALL remain available to review, recall and context without changing rank after source and link deletion, restart, namespace rename and disaster recovery. It SHALL obey the ordinary sequence, paging, snooze and resolution rules. Automatic duplicate handling SHALL preserve the dependent while the warning is pending. Purging the dependent SHALL remove its warning without resurrecting the source.

#### Scenario: A late purge is not acknowledged accidentally
- **WHEN** a reviewer keeps an older item after the named dependency was purged
- **THEN** a subsequent listing still shows the newer purge even when both events happened within one second

#### Scenario: Snooze is not acknowledgement
- **WHEN** the purge item is snoozed and the daemon restarts
- **THEN** it remains hidden from the queue until due, recall and context still mark the dependent, and no automatic merge retires it

#### Scenario: Bounded review across recovery
- **WHEN** a recovered dependent has more pending live and purged sources than fit in one item and the reviewer keeps the first page
- **THEN** only displayed positions are acknowledged, later sources are still listed, and after the final acknowledgement the recall warning clears

#### Scenario: A merge cannot erase the warning
- **WHEN** a reviewer requests an explicit merge involving a dependent with an outstanding purge warning, including a snoozed one
- **THEN** the merge is refused without changing either member until the reviewer separately resolves the purge evidence

#### Scenario: The dependent is also purged
- **WHEN** the dependent is independently eligible and subsequently purged
- **THEN** its warning disappears and no deleted source is restored
