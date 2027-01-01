# Handoff-T-green: Phase 6 - Runners that keep a place GitHub gives no answer about (#448)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Issue:** #448
**Handoff-F reviewed:** `docs/handoffs/0448-held-places/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0448-held-places/handoff-T-red.md`

**Verdict: PASS.** GREEN, no blocking issue. The change has a UI surface, so U is next.

## GREEN confirmation

All run under the process guard, on F's commit plus the one test added below.

| Command | Result | F reported |
| --- | --- | --- |
| `cargo fmt --check` | clean | clean |
| `cargo clippy -p gridops-core -p gridops-api --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | clean | clean |
| `cargo test -p gridops-api --test fleet_http --locked` | 247 passed, 1 ignored | same |
| `cargo test -p gridops-api --bins --locked` | 241 passed, 4 ignored | same |
| `cargo test -p gridops-core --test fleet_queue_eligibility --locked` | 26 passed | same |
| `cargo test -p gridops-core --lib --locked -- fleet per_run` | 392 passed, 3 ignored | same |
| `cargo test -p gridops-reconciler --locked -- unanswered` | 23 passed | same |
| `npm run build`, `tsc --noEmit`, `npm run lint` | clean | clean |
| `npx vitest run` | 803 passed, 80 files | same |
| `npx playwright test` | 257 passed before the added test, 258 with it | 257 |

No difference from F's results. Lint and `tsc` were run again after the added test: clean.

The whole `gridops-reconciler` suite and the other test programs of `gridops-core` and `gridops-api` were not run: the brief asks for targeted binaries, and CI runs the rest.

### The tests still fail when the behavior is removed

| Removed or broken | Caught by |
| --- | --- |
| `busy=0` in `keeps_an_unanswered_place!` | 3 of the 4 `held_places` tests (the capacity test counts 4, not 3) |
| `held.state!='released'` in the same rule | the same 3 tests |
| The details notice, the event's line and the pool's notice (not rendered) | 6 of the 9 tests in `tests/held-places.test.ts` |
| The badges' new breakpoints (back to `sm:`) | the new width test, `cut off at 640 px` |
| The badge's `onClick` | the badge test (no dialog opens) |

The SQL rule was changed in the worktree for the run and restored from HEAD in the same command; the other changes were made in a throwaway copy. `held_places` and `pool_capacity` pass again (7 of 7), and no production file differs from HEAD.

## Test added in this phase

`tests/a11y/held-places.spec.ts`, "the mark leaves the runner's name readable at every width": at 360, 640, 768, 1024 and 1280 px the marked row's name is not cut off. F found this fault by eye and no test held it. Only a browser has the layout to see it.

F reported no test as wrong.

## Tier 1 results

| Check | Expected | Actual | Result |
| --- | --- | --- | --- |
| Build (Rust of the two changed crates, console) | compiles | compiles | PASS |
| Format, clippy, ESLint, `tsc`, `git diff --check` | clean | clean | PASS |
| Existing tests | pass | pass (table above) | PASS |
| Server starts, API smoke | the capacity answer and the runners list answer | `fleet_http` starts the API and reads both over HTTP | PASS |

## Tier 2 results

| Check | Method | Result |
| --- | --- | --- |
| Coverage of the criteria | table below | PASS |
| Test quality and proportion | read each new test; 4 API, 9 jsdom, 3 browser and 3 screens in the phone checks, no duplicate to remove | PASS |
| Types | `tsc` clean; no `any` in the changed production files; the new answer field is in `poolCapacitySchema`, the two list fields in `Runner` | PASS |
| Error handling | an unreadable count is `null` in the answer and "unknown right now" on the page; both tested | PASS |
| Data integrity | read only; a placement with two allocations counts once; released, gone, out of service, busy, answered, only late and unplaced runners are not counted | PASS |
| API contract | `silentRunners` on `GET` only (the expected `PUT` body is unchanged); `unansweredPlaceHeld` and `unansweredSince` set together | PASS |
| Security | no new route or input; both fields are in answers whose access checks are unchanged | PASS |
| Migration | none | N/A |
| Existing rules | `github_gives_no_answer!` expands to the same SQL as before; the only edit to an existing test is the one expected `GET` body in `pool_capacity.rs`, plus the new module's registration | PASS |
| Keep-away files | the diff touches neither `gridops-reconciler`, `fleet/mod.rs`, the health files nor the API token files | PASS |
| Text without a test | `docs/fleet-api.md` has the field, its `null` and that it is not about a silent machine; the runbook says how to spot one and why nothing clears it; its two quoted log lines match `unanswered.rs`; its three anchored links name existing headings; the CHANGELOG entry is under Unreleased, Added | PASS |

## Acceptance criteria status

| Criterion | Status | Backed by |
| --- | --- | --- |
| Count and earliest time; 0 and `null` without | PASS | `the_capacity_answer_counts_...`, `a_token_reads_and_sets_...` |
| No place held, answered or busy: not counted | PASS | `the_capacity_answer_counts_...` |
| The runners list marks those and only those | PASS | `the_runners_list_marks_...` |
| Count and time on the pool's page, mark on row and details, words in Events, steps | PASS | `tests/held-places.test.ts`, `held-places.spec.ts`, the `#448` screens in `mobile.spec.ts`. The screenshots as UI evidence are U's phase. |
| Nothing stops or removes a runner; no row changes, no machine command | PASS | `showing_silent_runners_changes_no_row_and_sends_no_machine_a_command`; the diff adds no write and no command |
| `fleet-api.md`, `per-run-runners.md`, CHANGELOG | PASS | the steps test for the runbook's list; the rest read by hand |
| No existing capacity, room or scheduling rule changes | PASS | the runs above with existing tests untouched; CI runs the rest |

## Blocking issues

None.

## Advisory notes

- On a marked row the "GitHub" badge shows only from 1280 px and the platform badge only from 768 px, which departs from the wireframe's B1 (F's handoff says why). The new width test pins the readable name, not which badges are hidden. Whether the departure is acceptable is for U and S.
- No browser test checks a long runner name beside the mark: a long name is cut by design on every row.
- `evidence.md` has seven more entries for unchanged code; F's seven were checked and are verbatim on the stated lines.
- Outside this story (F's note): the 5-minute event `runner.github_unanswered` still shows under its raw name in the Events.
