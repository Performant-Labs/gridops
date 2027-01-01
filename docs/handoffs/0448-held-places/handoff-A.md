# Handoff-A: Phase 3 - Runners that keep a place GitHub gives no answer about (#448)  (up-front plan review)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Brief reviewed:** docs/handoffs/0448-held-places/brief.md   **Reuse map:** none in this run; the brief names the objects to extend   **Wireframe:** docs/handoffs/0448-held-places/wireframe.html
**Verdict:** PASS

## Summary

The plan extends the right objects: the #434 rule in `per_run.rs`, the pool reads in `fleet/limits.rs`, the capacity answer beside `emptyPlaces`, the existing runners list, and the three console components. No new route, type registration, migration or event is needed, so `crates/gridops-api/src/fleet/mod.rs` and the reconciler stay untouched.
There is no blocking finding. The warnings below settle points the brief leaves open. Findings 1 to 4 matter most: each has an obvious wrong way to build it.

## Findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 1 | warn | Count of places (brief, item 1) | correctness of the read | `admission.rs` inserts one `capacity_allocations` row per resource domain on the path, so one placement can have several held rows. A join that counts rows counts a runner on a nested domain twice. | Count runners: `EXISTS` on a held allocation, or `COUNT(DISTINCT r.id)`, as `pinned_rooms` in `fleet/targets.rs` uses `SELECT DISTINCT`. Test a placement with two held allocations. |
| 2 | warn | "Use that rule; do not restate it", and the mark's time | pattern consistency | `github_gives_no_answer!` is an `EXISTS` and returns no time. Writing the two event conditions again in `limits.rs` and `resources.rs` would make three copies of the rule. | Put the time beside the rule in `crates/gridops-core/src/per_run.rs`: a macro such as `github_gives_no_answer_since!($runner)` giving `MIN(unanswered.created_at)`, built from one shared fragment with the existing macro. The existing macro's meaning stays as it is. |
| 3 | warn | "Holds a place", used by the count and by the runners list | pattern consistency | The pool count and the row mark must agree, but live in two crates. Two hand-written predicates will drift. The brief's "(the rows `RUNNERS_BY_MACHINE` reads)" is also wider than its own definition: that query adds placements not yet proved gone that hold no allocation. | One exported SQL macro in `gridops-core` for the whole predicate: in service (`runner_in_service!`), `busy=0`, `github_gives_no_answer!`, and a held allocation. Use it in both reads. The definition is the unreleased allocation only; leave `RUNNERS_BY_MACHINE` and `UNANSWERED_RUNNERS` unchanged. |
| 4 | warn | `silentRunners` in the capacity answer | contract shape | `Capacity` is also the answer of `PUT` and what the audit compares. A field there would change the `PUT` answer, and its failed read would fail both. | Put it on `CapacityRead` beside `empty_places`, as an `Option` read in `capacity()` with the same `inspect_err` warning and `.ok()`. Do not read it in `read_capacity`. `PUT` does not send it. |
| 5 | warn | Names inside `silentRunners` | contract shape | The brief names neither key, and does not say how "count and time" differ from "could not be read". | `{"places": <n>, "since": <ms or null>}`: `{"places": 0, "since": null}` when there is none, and the whole field `null` when it could not be read. In `poolCapacitySchema` use `.nullish()`: absent from an older server adds nothing, `null` says unknown. |
| 6 | warn | The mark in the runners list | contract shape | The list gives every time as an ISO string (`iso_optional`), while the capacity answer gives milliseconds. | Follow the list: a boolean and an ISO string or `null`, set together from the one predicate of finding 3. Both optional in the console's `Runner` type, as its other later fields are. |
| 7 | warn | Name `silentRunners` | naming | "Silent" already means a machine without a heartbeat, in `docs/per-run-runners.md` and in `on_a_silent_machine!`. | Keep the field name the brief orders. Use "unanswered" for new Rust and console names, as the existing code does, and say in `docs/fleet-api.md` that the field is not about a silent machine. Handoff-D's copy rule holds for all visible text. |
| 8 | warn | Titles of the two events | pattern consistency | `humanizeEvent` also serves the dashboard's Activity list (`src/routes/_app/index.tsx`). Titles mapped only in `PoolEventRow` would name one event two ways. | Put the two titles in `humanizeEvent`. The dashboard then shows the same words, which is intended. The extra line and the steps stay in the pool's event table. |
| 9 | warn | "One text" for the steps | file structure | Three features use the steps (`fleet`, `runners`, `runner-pools`), and `runner-row.tsx` already imports from `runner-pools`. Exporting the steps from `runner-row.tsx` would make a circle with `pool-events.tsx`. The runbook cannot import a component. | One small file of its own, for example `src/features/runners/clear-runner-steps.tsx`, that imports from no other feature. A test compares its text with the three steps in `docs/per-run-runners.md`. |
| 10 | warn | Existing tests and API document | contract shape | `crates/gridops-api/tests/fleet_http/pool_capacity.rs` compares the whole `GET` body, so the new field fails it. It is not one of the tests the brief keeps untouched. The `GET` summary in `docs/openapi/gridops-v1.json` does not name `emptyPlaces` either, and #505 also edits that file. | T adds the field to that one expected `GET` body; the expected `PUT` body stays as it is. The OpenAPI document needs no change. |

## Notes for O

None required. Handoff-D's open question 1 stands as accepted: the pool count is shown only to administrators and only while fleet execution is on, as the brief places it.

## Patterns referenced

- `crates/gridops-core/src/per_run.rs`: `github_gives_no_answer!`, `UNANSWERED_RUNNERS`, `runner_in_service!`
- `crates/gridops-core/src/fleet/limits.rs` and `crates/gridops-core/src/fleet/targets.rs` (`pinned_rooms`): pool reads over held allocations
- `crates/gridops-api/src/fleet/profiles.rs`: `Capacity`, `CapacityRead`, `capacity`
- `crates/gridops-api/src/resources.rs`: `runners`
- `src/features/fleet/fleet-profile-section.tsx`, `src/features/fleet/admin-contracts.ts`, `src/features/runners/runner-row.tsx`, `src/features/runner-pools/pool-events.tsx`
