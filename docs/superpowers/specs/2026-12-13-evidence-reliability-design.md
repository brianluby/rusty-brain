# Evidence review reliability

## Intent and approach

Fix the evidence-lifecycle failures before promoting the five OpenSpec deltas. A documentation-only reconciliation would leave real opportunities to lose a review or return different IDs for the same request. Use the existing single writer, hook scratch, renderer and paged protocol instead. Keep the archive in a separate PR.

## Behavior

- An automatic near-duplicate review must not retire a memory awaiting anchor or dependency review. Check both members when planning and again in the merge transaction, even if an evidence item is snoozed or omitted by the policy. A newly unsafe pair is stale; continue with safe pairs. Preserve deliberate human actions and choice-key protections.
- The verifier has one ten-second budget, including Git, listing and reports. Make progress on an ordered prefix instead of exhausting the budget collecting pages. Never reuse a stream with a cancelled, unanswered request. Keep the namespace lock through outstanding work. Avoid claiming a repository state when the checks did not finish. Missing-file guidance must include re-anchoring.
- Check only entries selected for injection. Include observation sends in the existing 100 ms budget; fall back without delaying delivery. Preserve token limits, currentness corrections and delivery fingerprints.
- Commit a request-ID hook write with its final duplicate survivor, not an interim ID. Preserve namespace isolation, exact duplicate eligibility, curation, choice keys, audit ordering and replay after archive. A failed transaction consumes no request ID.
- A second changed-fold collision must retain the newest known predecessor without dropping buffered observations. Retain only minimal settled fold identity through the 30-day request window after the 24-hour scratch cleanup; do not prolong retention of transcript data or old delivery state. Report incomplete linking without exposing memory contents or failing a stored summary.

## Boundaries and acceptance

No new dependencies, schema or protocol changes, ranking changes, MCP schema expansion, paid evaluations or CI configuration changes. Keep the bounded 64 MiB moved-range search, 500 reads, 50 links, tracked-file checks and changed-only re-stamping. Clarify intentional limits and the superseded D12 retry note rather than weakening safeguards. Require red/green regressions, workspace and offline retrieval gates, independent review and CodeRabbit before PR submission. Reverify all five capabilities against the integrated fixes before archiving.
