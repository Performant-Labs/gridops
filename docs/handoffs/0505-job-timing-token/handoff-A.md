# Handoff-A: Phase 3 - Read-only token right for CI job timing (#505)  (up-front plan review, round 2)

**Date:** 2027-01-01
**Branch:** issue-0505-job-timing-token
**Brief reviewed:** `docs/handoffs/0505-job-timing-token/brief.md` (with Amendment 1)   **Reuse map:** the brief's "Reuse (extend, do not copy)" section   **Wireframe:** N/A
**Verdict:** PASS

## Summary

Amendment 1 and the new Reuse section settle both blocking points of round 1. The answer has no `stale` key and a failure is
always 503. Health's cache and source are extended, not copied, and each part has a named place. I checked the plan against the
code again and found nothing that blocks. The four notes below are for T and F; none needs a change to the brief.

## Findings

### Resolved findings (round 1)

| Round 1 finding | How the brief resolves it |
|---|---|
| `stale` contradicts the exact key set | Amendment 1, "Contract": exactly the keys of #505, no `stale`; failure or over 2 s is 503, not computed again for 30 s. Test 8 is rewritten to match. |
| Extend or copy not decided | "Reuse (extend, do not copy)": generic cache and sequence, state in `FleetHealthState`, one new source method from `hour::window_rows`, pure fold beside `usage.rs`, handler in `fleet/job_timing.rs`. "No refactor" now covers the rights files only. |
| Warnings 3 to 10 | Taken up in "Reuse" (Handler), Amendment 1 (`pools` contents) and "Corrections to the tests below". |

### BLOCK findings

None.

### Other findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 1 | warn | `FakeFleetHealthSource`, the new method | pattern consistency | "Not computed again for 30 s" can only be asserted with a call count. The fake counts `windowed` and `live` calls separately, and health's tests assert those two exactly. | Give the new method its own counter, in the same form as `windowed_calls`, and do not add to the existing two. Its rows should include two pools, one pool in two categories, and one unmanaged row. |
| 2 | warn | The generic compute sequence | cross-cutting | The sequence logs "fleet health source failed" and its timeout error says "the fleet health source took over". Shared as they are, a job timing failure would be logged as a health failure. | Pass the name in from the caller. Health's own text stays. |
| 3 | warn | Generic cache, `computed_at` | abstraction level | `health()` takes `computed_at` from `response.generated_at`, which a generic response does not have. | Use the `now` that the computation was given: `assemble` sets `generated_at` to the same value, so health does not change. No trait is needed for it. |
| 4 | warn | "Done when": "the new route once in the route table" | docs | This older line reads as one row in all. The correction above it (one row in each of the two tables) is right: `access.rs` and `token_access.rs` read "Who may call what", and health is in both. | Follow the correction. |

Checked and in order: in `hour.rs`, `add` puts every counted job in one wait bucket and one duration bucket, so `jobs` equals both
sums by construction; a job with no machine or no pool gets the unmanaged key for both, so leaving out `UNMANAGED` is one test.
`FleetHealthSource` has two implementations, the database source and the fake, so the new method touches nothing else.

## Notes for O

None required. Round 2 passes.

## Patterns referenced

- `crates/gridops-api/src/fleet/health.rs`, `health_source.rs`, `health_test_support.rs`
- `crates/gridops-core/src/fleet_health/mod.rs`, `hour.rs`, `window.rs`, `usage.rs`, `fake.rs`
- `crates/gridops-api/src/fleet/boundary.rs`, `query_boundary.rs`, `mod.rs`
- `crates/gridops-core/src/api_tokens.rs`
- `crates/gridops-api/tests/fleet_http/token_access.rs`, `docs/fleet-api.md`, `docs/openapi/gridops-v1.json`
