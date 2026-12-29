# dependency-review Specification

## Purpose

Flags a memory for review when a memory it depends on is replaced, removed or marked wrong, so a retired decision cannot leave the memories built on it looking healthy.

## Requirements

### Requirement: Derived-from link type
The system SHALL support a `derived_from` link from a memory to a memory it was produced using. The link SHALL follow the existing link validation rules: no self-links, no duplicate edges, and both ends in a namespace the writer may link. `derived_from` links SHALL NOT contribute to graph-proximity ranking in recall and SHALL NOT be created by the automatic similarity linker.

#### Scenario: Derived-from link is stored
- **WHEN** a client links memory B to memory A with type `derived_from`
- **THEN** reading B shows a `derived_from` link to A

#### Scenario: Derived-from link to an archived memory is refused
- **WHEN** a client links memory B to an archived memory A with type `derived_from`
- **THEN** the link is rejected with a validation error and nothing is stored

#### Scenario: Derived-from links do not change ranking
- **WHEN** the same query is run before and after adding `derived_from` links between stored memories
- **THEN** the ranked recall results are identical

### Requirement: Dependency definition
A memory SHALL be treated as depending on another memory when it has an `extends`, `implements` or `derived_from` link to it. `references`, `contradicts` and `supersedes` links SHALL NOT create a dependency.

#### Scenario: References link is not a dependency
- **WHEN** memory B has only a `references` link to memory A and A is superseded
- **THEN** B does not appear in the review queue for that event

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

### Requirement: Resolving a dependency review item
A `dependency_changed` item SHALL accept `keep`, `archive`, `demote` and `snooze`, and SHALL reject `merge`. `keep` SHALL record that the dependent was reviewed against that event so the same event does not list it again. A later event on the same or another dependency SHALL list it again.

#### Scenario: Keep clears the item for that event
- **WHEN** a reviewer resolves B's `dependency_changed` item with `keep`
- **THEN** B leaves the queue and does not reappear on the next sweep

#### Scenario: New event re-flags a kept memory
- **WHEN** B was kept after A was superseded and B's other dependency D is later marked wrong
- **THEN** B is listed again naming D

#### Scenario: Keep does not clear an event the reviewer was not shown
- **WHEN** B is listed naming A, D is then marked wrong, and the reviewer keeps the item as it was listed
- **THEN** B is listed again naming D

#### Scenario: Merge is rejected
- **WHEN** a reviewer resolves a `dependency_changed` item with `merge`
- **THEN** the resolution is rejected with a validation error

### Requirement: Recall discloses a pending dependency review
Recall and context results SHALL mark a memory that has an unresolved `dependency_changed` item so a consumer can tell it rests on a retired or disputed memory. The mark SHALL NOT remove the memory from results or change its rank.

#### Scenario: Flagged memory is marked in recall
- **WHEN** a memory with an unresolved `dependency_changed` item is returned by recall
- **THEN** its result carries a dependency-review marker and its position matches what it would be without the item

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
