# Proposal

## Why

Rusty Brain promises to withhold a weak nearest match by default. Both daemon transports pass an omitted setting to the engine as an instruction to disable that gate, so a default agent can receive evidence that the direct engine and its evaluations would refuse.

## What Changes

- Restore the existing calibrated Linear default when the configuration file, search section or key is absent, including auto-start. Keep explicit zero as opt-out and honor finite positive overrides through 1.0.
- Reject invalid input before daemon admission, including direct bind and model-change callers. Never silently disable, clamp or fall back on bad configuration.
- Preserve the independent candidate floors, source and trust scaling, eligibility, quarantine, evidence labels and RRF behavior. If a provider outage and the gate together leave no results, report the existing `degraded_backend` reason rather than imply a healthy quality judgment.
- Test the actual configuration and transport paths with weak and strong controls. No tuning, new model, ranking algorithm, per-request option or added service.

## Capabilities

### New Capabilities

- `recall-abstention`: daemon configuration, default and explicit Linear gate behavior, transport parity and honest refusal reasons.

### Modified Capabilities

None. The existing evidence and lifecycle contracts continue to apply before and after this decision.

## Impact

`rb-config` validates file and daemon input, `rb-daemon` composes UDS and optional loopback HTTP engines, and `rb-engine` assigns the reason. Exercise the `rusty-brain` binary, `rb-proto` client, MCP, agent/hook rendering and offline `rb-eval` controls. No storage migration, protocol change, new dependency or configuration key. Default users may see fewer weak matches after restarting; explicit `0.0` retains the previous ungated top-result behavior, not a bypass of eligibility.
