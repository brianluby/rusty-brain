# BEAM 60-question live pilot freeze, 2026-11-02

Initial local freeze, superseded by the active configuration below before any
answer generation on BEAM. The user selected DeepSeek
V4.1 Flash and delegated the budget decision. The pilot ceiling is **USD 25**,
shared across reader, judge, synthetic transport canaries, and retries. A shared
durable ledger reserves each request's conservative maximum before dispatch.

- Reuse the completed, hash-linked `.cache/beam/native-20261102` contexts;
  no re-ingestion, retrieval tuning, corpus changes, or question selection.
- Selection remains conversations 6/1/13, 60 questions, four paired arms,
  240 reader requests, and 676 criterion-level judge requests.
- Reader: first-party DeepSeek `deepseek-flash`, currently documented as
  V4.1-Flash-1017. Thinking enabled, `reasoning_effort=high`, output cap 16,384
  including reasoning. No temperature override (ignored in thinking mode).
- Judge: first-party Anthropic `claude-opus-5-5`, thinking disabled, no
  temperature override, output cap 1,024. Same anonymous, question-aware rubric
  prompt for every arm. Scores remain strict 0/0.5/1 per criterion, question
  macro means, with event ordering scored by rubric.
- Uniform recovery rule: one retry after output-length termination, doubling
  the output cap. Preserve and charge both attempts. No automatic retry after
  HTTP or ambiguous transport failure; unresolved attempts retain their full
  reservation and block completion rather than disappearing from denominators.
- Prices used as conservative cost estimates: DeepSeek peak USD 0.30 input /
  1.20 output per million tokens; Opus USD 4 input / 20 output. DeepSeek cache
  and off-peak discounts are ignored. Any Anthropic cache creation is charged
  conservatively at the 1-hour write rate. These estimates are not invoices.
- Reservation uses UTF-8 payload bytes plus a 2,048-token framing margin as an
  input-token bound, plus the requested output cap. Actual usage is retained;
  execution halts if usage exceeds its reservation or the remaining ceiling.
- Completed job IDs resume without another call. Provider model identities,
  final text, usage, finish reasons, response hashes and attempts stay local.
  Private reasoning content is discarded. No prompts or answers enter logs.
- No per-question quality inspection or tuning before the complete pilot report.
  Synthetic `READY` canaries test transport only and are excluded from scores.
- A model alias can change at the provider. Preserve reported identities and
  timestamps; do not imply that the backend weights are independently pinned.

The frozen plan is `.cache/beam/plan-deepseek-opus-20261102/plan.json`; it hashes
all reader jobs, grading metadata and prompts. The executor is
[`scripts/beam-live.py`](../../scripts/beam-live.py), whose checksum is bound in
the shared ledger. Runtime receipts and final score artifacts will identify
exact local hashes. This is an independently specified pilot, not an exact
reproduction of the article's Claude reader / xhigh setup.

Sources checked immediately before the freeze:
[DeepSeek pricing](https://api-docs.deepseek.com/quick_start/pricing/),
[DeepSeek thinking](https://api-docs.deepseek.com/guides/thinking_mode/),
[Anthropic pricing](https://platform.claude.com/docs/en/about-claude/pricing).
Both model-list endpoints authenticated successfully using existing environment
credentials; credential values were never printed.

## Active configuration after synthetic transport checks

Anthropic model listing authenticated, but both synthetic inference requests
were rejected because the account lacks credits. No BEAM answers were generated
under that configuration. The failed reservations remain preserved. The active
pilot uses a separate first-party **DeepSeek V4 Pro** judge instead:

- Reader unchanged: `deepseek-flash`, high thinking, 16,384-token output cap.
- Judge: `deepseek-v4-pro` (documented V4-Pro-0813), high thinking, 8,192-token
  output cap. No temperature override on either thinking model. The same uniform
  doubled-cap length retry applies. Both include reasoning in output budgets.
- Pro peak rates are USD 1.32 input / 3.96 output per million tokens. Flash rates
  and all previously declared artifact/scoring/uncertainty rules remain unchanged.
- Pilot ceiling **USD 24.90**, plus at most USD 0.10 reserved for the earlier
  transport checks, keeping the overall ceiling below USD 25. The earlier
  ledger holds USD 0.039096 including unresolved/rejected reservations.
- Active plan: `.cache/beam/plan-deepseek-pilot-20261102/plan.json`.
  Active ledger: `.cache/beam/live-ledger-deepseek-20261102`.
- Same-vendor reader and judge are an additional limitation; their weights differ
  and arm identities remain absent from judge prompts. This does not establish
  equivalence with the article's Opus-judged scores.

This adjustment follows a service-access failure on synthetic transport checks,
not inspection of BEAM answers, rubric scores, or category-level quality.
