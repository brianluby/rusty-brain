# Proposal

## Why

An endpoint note answers a region question it cannot support, and the wrong environment can outrank the right one. Weak secondary hits survive even when the best answer is correct. A single higher top-score cutoff cannot fix those cases.

## What Changes

- Evaluate qualifier compatibility, requested-property support and vector-only admission independently before filling ranked Linear recall slots. Treat uncertain evidence separately and measure the cost of withholding it. No production promotion is authorized here.
- Require explicit healthy refusals when all eligible evidence is unsupported. Preserve existing reason precedence, dispute disclosure, access accounting and threshold semantics.
- Compare against the current strategy on development fixtures and independent contrasts. No production switch until all acceptance conditions pass.

## Capabilities

### New Capabilities

- `query-evidence-qualification`: return supported evidence for the current request, not every related memory.

### Modified Capabilities

None. Qualification precedes the existing best-survivor gate; it neither changes the bar nor adds a second score cutoff to returned rows. The original milestone reports keep their case definitions.

## Impact

Linear ranked recall in `rb-engine`, feature extraction in `rb-search` as needed, plus `rb-eval` and transport/consumer tests. No new wire fields, providers, indexes, user settings or RRF changes. Requires the development trace for acceptance; independent of adding a second graph hop.
