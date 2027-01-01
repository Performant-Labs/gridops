# Handoff-A-dup: Phase 7 - Read-only token right for CI job timing (#505)  (anti-duplication gate)

**Date:** 2027-01-01
**Branch:** issue-0505-job-timing-token
**Diff base:** 6c1c2f78   **Diff head:** c60077b1
**Reuse map:** `docs/handoffs/0505-job-timing-token/brief.md`, "Reuse (extend, do not copy)"
**Verdict:** PASS

## Summary

F extended the objects the brief named and built no parallel path. Health's cache and its one lookup, lock, timeout and
failure sequence are now generic over the response; there is no second copy of it or of its three time limits. The new
route uses health's state, source trait, window parsing, `bad_window` and `require_admin`, and its rows come from
`hour::window_rows`, with no new SQL. The two new production files are the two the brief named.

## Reuse map check

| Brief item | In the code | Result |
|---|---|---|
| Cache made generic; a failure's answer is the caller's choice | `Cached<T>`, `WindowEntry<T>`, `WindowCache<T>`, `WindowCaches<T>` with `AfterFailure<T>` in `fleet/health.rs` | extended |
| State in `FleetHealthState`; `state.rs` and `main.rs` unchanged | `HealthCache.job_timing`; neither file is in the diff | extended |
| One source method, from `hour::window_rows`, machine rows dropped | `FleetHealthSource::job_rows`, in `health_source.rs` and `fake.rs` | extended |
| Pure fold beside `usage.rs` | `fleet_health/timing.rs`; takes `ceil_hour`, the bucket bounds and `UNMANAGED` from the existing module | new, as named |
| Handler reuses window parsing and `require_admin`; `FleetQuery` unchanged | `fleet/job_timing.rs`; `query_boundary.rs` is not in the diff | new, as named |
| Rights: own marker, one route row, scope last, no refactor | `boundary.rs`, `fleet/mod.rs`, `api_tokens.rs` only gain lines | extended |
| Token form | one entry each in `admin-contracts.ts` and `api-tokens-section.tsx` | extended |

## Findings

No finding blocks. No duplication; the extension is clean.

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-core/src/fleet_health/fake.rs:1250` | The public `read_timing_rows` is called only by the one-line `job_rows` of the trait implementation. The fake's other two reads are written in the trait implementation itself. | Move its body into `job_rows` when the file is next changed. |
| 2 | warn | `crates/gridops-core/src/fleet_health/timing.rs:57` | The loop that adds the two histograms bucket by bucket is the same as in `usage.rs:56`. The grouping differs (by pool, not by category), so the folds themselves are not duplicates. | Nothing now. A third use should make it one shared helper. |
| 3 | warn | `crates/gridops-api/src/fleet/health.rs:405` | `HealthParams` is now the query type of two routes, and its name says only one. Its comment says both. | Nothing now; a neutral name would do at a later change. |

No drift in layering or dependency direction: the fold is pure and in `gridops-core`, the database read is in the source,
and the handler only checks the caller and the query. The shared log line names the route (`{name} source failed`), and
health's two texts are what they were. `docs/design/fleet-health.md` is outside the brief's list but describes the trait
that gained a method, so its update belongs to this change.

## Notes for F

None required.

## Patterns referenced

- `crates/gridops-api/src/fleet/health.rs`, `health_source.rs`, `query_boundary.rs`, `mod.rs`
- `crates/gridops-core/src/fleet_health/usage.rs`, `hour.rs`, `mod.rs`, `fake.rs`
- `crates/gridops-core/src/api_tokens.rs`
