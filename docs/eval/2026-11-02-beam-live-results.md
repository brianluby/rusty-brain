# BEAM 100K pilot: Rusty-Brain 71.5, full context 75.1, BM25 68.3

The 60-question pilot completed. Rusty-Brain's engine transcript adapter scored
**71.5%** mean rubric fulfillment using **15.1 times fewer reader input tokens**
than full context. Its observed advantage over BM25 is 3.2 percentage points;
its observed gap to full context is 3.6 points. Both paired intervals include
zero: this pilot establishes neither superiority over BM25 nor equivalence/
non-inferiority to full context.

All 240 answers and 676 criterion judgments completed, with zero missing
responses, execution failures or length retries. No production ranking,
retention, capture or schema behavior was changed in response to these results.

## Setup

- [Live protocol](2026-11-02-beam-live-preregistration.md), frozen before BEAM
  answers; [implementation and commands](beam.md).
- Pinned BEAM directories 6/1/13: 20 questions each, six per ability. These are
  the article's selected domains, not the complete 100K split.
- First-party `deepseek-flash` reader, documented V4.1-Flash-1017, high thinking,
  16,384 output tokens. First-party `deepseek-v4-pro` judge, documented
  V4-Pro-0813, high thinking, 8,192 output tokens. Both caps include thinking;
  one uniformly declared doubled-cap length retry was available but unused.
- Anthropic lacked inference credits during synthetic transport checks. The
  separate Pro judge was selected before any BEAM answer generation or quality
  inspection. Same-vendor models are an additional limitation. Reported API
  aliases are retained; backend weights are not independently pinned.
- Native arm: one original message per memory, both roles, labelled transcript
  dates, engine `remember`/`recall`, heuristic enrichment, default Linear fusion,
  pinned local MiniLM. Up to 50 candidates packed into 8,000 proxy tokens. BM25
  uses the same documents and budget but no candidate cap: it packs from every
  positively scored message, so its contexts are nearly always full (minimum
  7,958 proxy tokens against 2,474 native). The asymmetry favours BM25.
  No-memory gets an empty historical context.
- This is an **engine transcript-adapter** measurement, bypassing daemon
  redaction/dedup and hook capture. It does not measure the installed compact
  injection/detail-tool workflow. Every probe starts from the same copied seed.
- All arms share answer instructions and a question-aware rubric wrapper.
  Gold answers, profiles, plans, ability labels and gold source IDs do not enter
  ingestion or reader prompts; judge prompts omit arm identities. Average
  criteria within question, then questions. Percentages represent partial
  rubric credit, not percentage of questions answered completely correctly.

## Scores and input cost

Fixed-question intervals use bootstrap seed 0 and 10,000 draws. Questions within
a conversation are correlated. Paired conversation-cluster intervals follow;
three clusters make the pilot exploratory.

| Arm | Mean rubric score | Fixed-question 95% interval | Mean reader input tokens |
| --- | ---: | ---: | ---: |
| Full context | 75.1% | 66.8–82.8 | 131,634 |
| Rusty-Brain | 71.5% | 62.8–79.9 | 8,729 |
| BM25 | 68.3% | 59.5–76.8 | 8,897 |
| No memory | 10.0% | 3.3–18.3 | 120 |

Input counts are provider-reported entire reader prompts, including instructions
and questions. Context-only o200k_base proxy means are 7,850 native, 7,988 BM25
and 118,724 full context. These are different counters. The provider-input ratio
is 15.1, an observed 93.4% reduction; no 24–35x claim is supported by this run.

| Native minus control | Mean difference, pp | Paired question 95% interval | Paired conversation-cluster 95% interval |
| --- | ---: | ---: | ---: |
| BM25 | +3.2 | −3.9 to +10.1 | −4.0 to +8.0 |
| Full context | −3.6 | −11.6 to +4.1 | −9.9 to +0.1 |
| No memory | +61.5 | +51.7 to +71.3 | +54.1 to +67.0 |

The strongest supported conclusion is the improvement over no memory. The
smaller BM25/full-context differences need a larger sample. Overlapping
standalone score intervals are not an equivalence test.

## Ability signals

Only six questions contribute to each row. These identify development areas,
not reliable standalone rankings or causal failure mechanisms.

| Ability | Rusty-Brain | BM25 | Full context |
| --- | ---: | ---: | ---: |
| Abstention | 100.0 | 83.3 | 83.3 |
| Contradiction resolution | 70.8 | 58.3 | 75.0 |
| Event ordering | 62.5 | 45.8 | 50.3 |
| Information extraction | 77.8 | 75.0 | 97.2 |
| Instruction following | 100.0 | 79.2 | 91.7 |
| Knowledge update | 41.7 | 58.3 | 58.3 |
| Multi-session reasoning | 58.1 | 59.4 | 52.9 |
| Preference following | 95.8 | 91.7 | 95.8 |
| Summarization | 33.1 | 44.5 | 62.8 |
| Temporal reasoning | 75.0 | 87.5 | 83.3 |

The largest native gaps against full context are summarization and exact
information extraction; knowledge updates also lag both context controls.
Instruction following, abstention and preferences are promising. No-memory
scores 100 on abstention and zero on the other nine abilities.

| Conversation/domain | Rusty-Brain | BM25 | Full context |
| --- | ---: | ---: | ---: |
| 1, coding | 77.0 | 71.6 | 76.9 |
| 6, writing | 73.3 | 65.3 | 74.3 |
| 13, recommendation | 64.1 | 68.0 | 74.0 |

Recommendation contributes the largest native/full-context gap. Coding is one
20-question conversation, not a general coding-memory score.

## Cost, validation and evidence

The selected ceiling was USD 25. The ledger accounts for **USD 5.719234** as a
conservative cost/reservation upper estimate: USD 3.018077 readers, USD 2.662028
judges, USD 0.000033 active canary, and USD 0.039096 earlier transport usage/
retained rejected-request reservations. Peak prices ignore DeepSeek cache and
off-peak discounts. This is not a verified invoice; actual billing may be lower.
About 71 GiB remained free.

The active ledger has 917 completed receipts: 916 scored requests plus a
synthetic canary, with zero unresolved attempts. Final text, usage, provider
identities, response hashes and attempt links stay local. Private reasoning
text was discarded. Initial transport reservations are preserved separately.
Frozen executor/importer snapshots match the executed hashes; re-aggregation
requires no further provider calls.

- [Aggregate results and evidence hashes](artifacts/2026-11-02-beam-live-results.json)
- Raw report: `.cache/beam/deepseek-pilot-20261102.report.json`
- Plan/readers: `.cache/beam/plan-deepseek-pilot-20261102/`
- Judge jobs/responses: `.cache/beam/judges-deepseek-pilot-20261102/`
- Active ledger: `.cache/beam/live-ledger-deepseek-20261102/`
- Frozen source: `.cache/beam/frozen-source-20261102/`

Instrument validation passed: rb-eval all-features tests, all-target/all-feature
strict Clippy, formatting, and 18 Python contract/transport tests. These local
checks are separate from measured model results.

The executed source is preserved in the frozen-source directory. A subsequent
compatibility correction to the unused Anthropic transport did not change
DeepSeek requests or scores; its additional contract test brings the current
Python suite to 19. Existing-ledger replay uses the frozen executor, not a changed
repository script.

This is one stochastic answer/judge pass on three conversations. Bootstrap
intervals do not measure repeated-generation/judge variability. The model pair,
adapter, budgets, question-aware wrapper and event-order metric differ from the
article, so these scores cannot place Rusty-Brain in its published leaderboard.

The next quality step is a newly frozen evaluation of the other 17 conversations
before tuning. If these three inform changes, retain them as development data;
do not call all 20 held out. Proposed retrieval changes also need the existing
semantic/safety gates and memory-induced-error scorecard.
