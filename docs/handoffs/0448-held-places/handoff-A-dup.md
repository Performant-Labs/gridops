# Handoff-A-dup: Phase 7 - Runners that keep a place GitHub gives no answer about (#448)  (anti-duplication gate)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Diff base:** 6c1c2f78   **Diff head:** cc27f53e
**Reuse map:** none in this run; the brief and `handoff-A.md` name the objects to extend
**Verdict:** PASS

## Summary

F extended the objects the brief and the plan review named, and built no parallel path. The pool's count and the runners list use one SQL predicate, and the #434 rule is shared with the new time read, not restated. The one new file, `src/features/runners/held-place.tsx`, is the shared home for the steps that the plan review asked for (finding 9).

## What was checked

| Named object | How the change extends it |
|---|---|
| `github_gives_no_answer!` (`crates/gridops-core/src/per_run.rs`) | Its event conditions moved to an internal `@marks` arm that `github_gives_no_answer_since!` shares. The conditions are the same text, so the rule is written once. |
| "Holds a place" | `keeps_an_unanswered_place!` composes `runner_in_service!`, `busy=0`, the #434 rule and a held allocation. `limits.rs` and `resources.rs` both use it. |
| Pool reads (`crates/gridops-core/src/fleet/limits.rs`) | `unanswered_places` sits beside `runners_without_place`. `RUNNERS_BY_MACHINE` is unchanged. |
| Capacity answer (`crates/gridops-api/src/fleet/profiles.rs`) | `silentRunners` is on `CapacityRead` beside `empty_places`, read the same way. `PUT` and its audit are unchanged. |
| Runners list (`crates/gridops-api/src/resources.rs`) | One column added to the existing query. No second endpoint or query. |
| Console | `RunnerLimit`, `RunnerRow`, `RunnerDetails`, `PoolEventTable` and `humanizeEvent` are extended in place. `Callout`, `Badge`, `Tooltip` and `Dialog` are reused. The dialog header follows the one in `src/routes/_app/workflow-runs.$runId.tsx`. |

The three steps appear once in the console (`ClearRunnerSteps`), used by all three places. The two event titles are in `humanizeEvent` only, so the dashboard and the pool's Events name them alike. The diff touches no file the brief keeps away from, and adds no route, migration, dependency or machine command. No rework cycle preceded this gate.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|

No duplication; extension is clean.

## Notes for F

None required.
