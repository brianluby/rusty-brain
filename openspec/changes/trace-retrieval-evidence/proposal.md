# Proposal

## Why

The development replays identify wrong or missing memories but cannot tell us which internal decision admitted or discarded each candidate. A score alone cannot explain an absent graph path or a fact lost when a prompt is rendered.

## What Changes

- Add an opt-in, offline evaluation trace from actual production recall decisions through a separate prompt preparation check. Keep recorded and deterministic results separate and distinguish channel membership from signal strength.
- Report exact-set, evidence qualification, abstention and delivery failures separately, including missing phases. Add contrast cases before testing any policy change.
- Keep ranking and public behavior unchanged. Restrict traces to reviewed development fixtures; never expose holdout rows or real user data.

## Capabilities

### New Capabilities

- `retrieval-evidence-tracing`: explain where expected or forbidden evidence entered or left a development replay, without changing the outcome.

### Modified Capabilities

None. Existing Milestone 1 acceptance and corpus fingerprint contracts remain authoritative.

## Impact

`rb-eval`, `rb-engine`, `rb-search` and the existing `rb-tokens` preparation path. No public protocol, schema, provider or dependency changes. This can land independently; both policy proposals need its evidence before promotion.
