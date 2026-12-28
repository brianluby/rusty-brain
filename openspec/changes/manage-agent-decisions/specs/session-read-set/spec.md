# Spec Delta

## MODIFIED Requirements

### Requirement: Hooks record the session read set
Hooks SHALL record each memory admitted to a prepared startup or prompt injection and each validated returned memory ID from a successful Rusty Brain recall, get, context or available current decision lookup reported by the harness. Scratch SHALL retain up to 500 distinct IDs, channels and surfacing order, preferring recalled over injected and then most recent. It SHALL NOT retain memory content in the read set. Only links to a stored summary may persist in the store.

#### Scenario: Injected memory joins the read set
- **WHEN** the prompt-submission hook prepares an injection containing memories M1 and M2 but a fetched M3 does not fit
- **THEN** the session read set contains M1 and M2 marked as injected, not M3, without asserting host acknowledgement or causal use

#### Scenario: Recalled memory joins the read set
- **WHEN** the agent calls the recall tool and the harness reports a successful result containing M3
- **THEN** the session read set contains M3 marked as recalled

#### Scenario: Repeated surfacing is recorded once
- **WHEN** the same memory is injected on five prompts in one session
- **THEN** the read set contains that memory once

#### Scenario: No content is stored
- **WHEN** the read set is inspected on disk
- **THEN** it contains only memory IDs, channels and surfacing order

#### Scenario: OMP and Claude result parity
- **WHEN** the installed OMP bridge or Claude hook receives supported successful recall, get and context results containing actual memory IDs, unrelated nested IDs and quoted ID-shaped prose
- **THEN** only the returned record IDs are recorded, in return order, normalized and unique per response
- **AND** explicit recall of a previously injected ID upgrades it to recalled and subsequent injection does not downgrade it

#### Scenario: No guessed reads
- **WHEN** only arguments, shell text, a similar tool name, an error at any supported wrapper level, a null get, abstention, a malformed or truncated result, or unsupported output is available
- **THEN** no read is inferred from requested IDs, call IDs, links, anchors, metadata, record bodies or partial rows
- **AND** neither a successful unrelated tool's body nor a lookup's answer text is persisted by the capture hook

#### Scenario: Exact current decision returned
- **WHEN** Claude Code or OMP reports a complete, successful `decision_get` result with an available holder A, including a disputed holder, and the rationale quotes another UUID
- **THEN** only A joins the recalled set, upgrading any previous injection, without persisting the key, rationale or result body in scratch
- **AND** a subsequent substantive summary can link to A under the ordinary selection and eligibility limits; a later replacement does not redirect that link to B

#### Scenario: Identity alone is not exposure
- **WHEN** a result is absent, restricted, has conflicting success or holder fields, or is a decision write receipt, conflict, impact listing or history response
- **THEN** no decision read is attributed and no summary or authority is created merely from that event
