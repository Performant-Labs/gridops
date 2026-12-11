# Handoff-S: Phase 8 (second audit, after the S rework round) - Start commands starve behind slow prepares (#318)

**Date:** 2026-12-11
**Branch:** fix/318-start-starvation (head 10edaaf; story diff base eede8ba = origin/master; this round's delta is 09be291..10edaaf)
**Issue:** #318
**Handoff-T reviewed:** docs/handoffs/0318-start-starvation/handoff-T-green.md (rework round) and handoff-T-red.md
**Handoff-A reviewed:** docs/handoffs/0318-start-starvation/handoff-A.md (plan review, PASS) and handoff-A-dup.md (anti-duplication gate, rework round, PASS)
**Handoff-F reviewed:** docs/handoffs/0318-start-starvation/handoff-F.md (S rework round)
**Operator-facing report:** none. See "Visual audit".

This replaces the first audit's handoff-S (REWORK, two required changes). The rework delta is `crates/gridops-reconciler/src/fleet.rs`, one test file, and docs. I re-checked the two required changes against it and re-ran the checks that the delta can affect.

## A precondition

Confirmed. `handoff-A.md` returned PASS. `handoff-A-dup.md` (rework round) returned PASS with three warn findings and no block.

## T precondition

Confirmed. `handoff-T-green.md` reports "Blocking issues: None": 178 reconciler tests passed (176 plus T's 2), fmt and clippy clean, a mutation check, and S's two required changes marked PASS. The earlier GREEN confirmation (12 RED tests, ten repaired tests, full workspace, vitest) stands: `git diff 09be291..HEAD --name-only` shows no file outside `gridops-reconciler/src/fleet.rs`, `start_latency_tests.rs`, `CHANGELOG.md`, `docs/fleet-api.md`, `docs/design/fleet-health.md` and the handoffs.

## Visual audit (visual-diff precondition): not performed, and why

- Same position as the first audit. The issue is a backend and agent fix; its eight acceptance criteria name no screen, and A recorded "Wireframe: N/A". There is no preview, design-spec slice or baseline to diff a live page against.
- This round changed no UI file. The one rendered surface in the story, the "Runners preparing at once" field in the machine's Budget section (added in the first round at A's request), was audited by reading the code only. I make no claim about how it looks.
- ImageMagick (`compare`, `magick`, `convert`) is still not on PATH here, so a pixel diff could not be produced even with a reference. I wrote no operator HTML report.
- Owed, not blocking: no `handoff-U.md` exists, so the new form has not been walked. If the operator wants a rendered check, that needs a reference decision and ImageMagick installed.

## Preview / spec sanity check

The spec is the issue body (`brief.md`). No source-of-truth defect found; the deadlines and the mechanism it quotes match the code (checked in the first audit, unchanged). No ADVISORY-HOLD.

## Round-2 check of the two required changes

### Required change 1: bound the start worker's retry of a failing registration

| What S required | What the code does | Met |
|---|---|---|
| First attempt immediate, so AC2 holds | `start_registering` skips a placement only when `RefusedStarts::waiting` finds a note, and there is none before a first failure. `a_prepared_runner_is_started_without_waiting_for_the_next_pass` passes. | YES |
| After a failed attempt, no retry by the worker for a stated, named interval of at least several seconds, with the reason in a doc comment | `START_RETRY_INTERVAL` = 15 s (`fleet.rs:71`), doc comment gives the reason (App permission, outage, secondary rate limit, held name, #130) and the arithmetic (about four asks a minute, not sixty) | YES |
| The pass keeps retrying on every pass exactly as before | `tick` calls `start_registering(app, AfterRefusal::RetryNow)`; only `start_prepared` (the worker's step) uses `Wait`. #130's cap and the pass-driven tests are unchanged and green. | YES |
| The `tracing::warn!` repeats at the same reduced rate | The warn sits inside the attempt, so it follows the attempt rate | YES |
| The per-placement record is dropped when the placement leaves `registering`, so it does not grow | `keep_only` prunes to the step's own `registering` read on every run; `clear` runs when the placement left under the claim or after an attempt that did not fail or that ended the placement. No `unwrap`; a poisoned lock is recovered. | YES |
| One new test on the `GitHubRegistrations` harness: bounded asks while refused, start goes out once cleared, fails on the current code | T wrote two (below). The mutation check (wait disabled) fails the first. | YES |
| Fix the sentence in `docs/fleet-api.md` | Lines 724-726 now say: first attempt within about a second, 15 s after a failed attempt, and every pass (about every 30 s). The CHANGELOG entry and `docs/fleet-agent.md` agree. | YES |

Behaviour I checked beyond the table:

- Only an `Err` from `register_and_start` starts the wait. Its `Ok` returns without a start are the no-work-authority return (no upstream call), the runner-removed abandon, and GitLab's `fleet_material` returning `None` after `fail_unstarted` (the placement leaves `registering`, `gitlab_lifecycle.rs:607-621`). None of them is an upstream call repeated at 1 Hz, so none needs a wait.
- A failure in the pass writes the note too, so the pass and the worker together never ask faster than the worker alone would.
- A GitHub failure after `generate_jit_config` succeeded (for example `store_bootstrap`) retries as before; that path is #130's and is not made worse.

### Required change 2: the live-concern table

`docs/design/fleet-health.md:421` adds `undelivered-commands:<host>`. I compared the row with `crates/gridops-api/src/fleet/health_live.rs:237-270`: severity warning, the one-hour window, the `fleet_events_host_kind_time_idx` read, the title ("{name}: {count} command(s) expired before delivery in the last hour"), the by-kind detail, the link `/fleet/machines/{id}` and `since` = the oldest all match. YES.

## Spot checks I ran this round (Tier 3, not a repeat of T's Tier 1/2)

All through the build-env/process-guard wrapper.

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy -p gridops-reconciler --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | no warnings |
| `cargo test -p gridops-reconciler --locked -- start_latency_tests` | 4 passed (20.8 s, dominated by the 15.5 s sleep) |
| `cargo test -p gridops-reconciler --locked`, three full runs | 178 passed, 0 failed each time (87.3 s, 89.0 s, 87.8 s) |
| `git status --short` before writing this file | clean (I changed no code) |

The core, API, host-agent and web results from the first audit stand, since none of those crates changed since (the diff list above). I did not re-run `npm test` or `npm run lint` for the same reason.

## Spec compliance

Unchanged from the first audit except where this round touches it. Every row of the issue's Design 1-6 and AC1-AC8 is met.

| Item / AC | Check | Compliant |
|---|---|---|
| Design 1 / AC1: `NEXT_DELIVERY` orders by `c.deadline_at, c.cursor`; a running command is not preempted | `commands.rs:57`; core test over start, inspect and cleanup against two older 20-min prepares | YES (advisory 2) |
| Design 2 / AC2: the start is issued without waiting for the next pass | `start_worker` (1 s) runs `start_prepared`; `tick` runs the same body; `StartClaim` registers a runner once; `START_COMMAND_DEADLINE_MILLIS` untouched. The failure path is now rate-bounded (above). | YES |
| Design 3 / AC3: cap on in-flight prepares; the extra runner stays queued | `busy_preparing` beside `domains_fit`; per-host `max_pending_prepares` (1 to 64), default 1, migration 0055 | YES |
| Design 4 / AC4: pull only when needed | `ensure_image`; four `docker_pull` tests (match, differ, registry down, pinned) | YES (saving unmeasured, advisory 5) |
| Design 5 / AC6: the sweep | Table below, re-verified: the writers are still the four `issue_command` calls in `reconciler/src/fleet.rs` (lines 761, 838, 851, 899) and the prepare `INSERT` at `admission.rs:1210`; no new kind | YES |
| Design 6: count, log and show expired-undelivered commands | `cancel_undeliverable` warn plus `fleet.command.undelivered` event; `undelivered-commands:<host>` concern; the design doc's table now has its row | YES |
| AC5: the lossy-host scenario end to end | `on_a_machine_whose_prepares_outlast_a_start_every_start_is_delivered` (RED on the base) | YES |
| AC7: docs | `docs/fleet-agent.md`, `fleet-api.md`, `fleet-automation.md`, OpenAPI, CHANGELOG, and now `design/fleet-health.md` | YES |
| AC8: checks | fmt and clippy re-run by me for the changed crate; workspace tests, `npm run lint`, `npm test` and `tsc` reported clean by F and T-green, with nothing outside the reconciler changed since | YES |

### AC6: the sweep, for the PR text

| Kind | Allowed (less the 5 s delivery margin) | Starved before? | Verdict now |
|---|---|---|---|
| `start_runner` | 30 s (`START_COMMAND_DEADLINE_MILLIS`) | Yes, behind prepares | Delivered ahead of any queued prepare (earliest deadline first); test 1. Also bounded by the per-host cap. |
| `inspect` | 25 s (`INSPECT_INTERVAL_MILLIS - 5_000`) | Yes | Delivered first; test 1. |
| `cleanup` | 55 s | Yes | Delivered first; test 1. |
| `prepare_environment` | 20 min | No: the longest deadline, it goes last | No change needed. Capped per host so retries cannot outrun the start window. |
| `stop`, `drain`, `drain_host`, `inspect_host`, `upgrade_agent`, `execute_sandbox`, `sandbox_file`, `sandbox_artifact` | none issued | Cannot starve | No server-side writer exists today (protocol, agent dispatch and test fixtures only), so nothing can queue them. Whoever adds a writer gets earliest-deadline-first for free. |

A placement's own order cannot invert: its start is issued only after its prepare has succeeded, and its cleanup only with start evidence. Between kinds, an `inspect` (25 s) sorts ahead of a `start_runner` (30 s); that is intended, the shorter deadline wins.

## Test-quality audit (`testing/test-quality.md` §7), this round's two tests

- **`a_refused_registration_is_not_asked_again_within_the_retry_interval` (`start_latency_tests.rs:147`).** Names one behaviour (a refusal is not asked again within the interval, and the pass is not held by the wait). It fails for the right reason: with the wait disabled, thirty steps give 31 asks and the `asked <= first + 5` assertion fails (T's mutation check). It sits at the reconciler level on the existing harness and does not duplicate another test. It drives `start_prepared` directly, so it asserts behaviour (what GitHub is asked, what state the placement is in), not the internals of the note.
  - The `+ 5` tolerance is a deliberate slack for the process-wide `REFUSED` map being pruned by other tests' steps (T found and explained one flake). I judge the margin sound: the thirty steps are in-memory reads and take a few tens of milliseconds, so only a handful of other tests' steps can land inside the window. It passed in all five full runs on record since the slack was added (T two, me three); T saw one failure before it was added. Not a finding; the hazard is carried as advisory 1.
- **`the_start_step_tries_a_refused_registration_again_after_the_interval` (`:185`).** Names one behaviour (the wait ends). It passes with the wait disabled, by design; it fails if a wait never ends, since the step would skip the placement and it would stay `registering` (I read this through; the mutation was not run, and I changed no code). That is a distinct regression from the first test's, so it is not a duplicate signal. The real 15.5 s sleep is the cost of not having a paused clock (the sqlx and HTTP stand-ins do not run on tokio's paused time); it runs in parallel with the suite, so the suite's length is unchanged (87 s before and after). Accepted.
- **Proportionality:** two tests for one finding, each a different regression. No assertion-free, tautological, snapshot or coverage-padding test. Nothing to delete or merge.
- The first audit's remarks on the 12 RED tests, the looped delivery-order test and the ten repaired tests stand.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | Unchanged this round. `maxPendingPrepares` is additive on the budget body, receipt and host read; 0 or above 64 gives 400; OpenAPI updated. |
| Error handling | PASS | The failing-registration retry is now rate-bounded (15 s, with every pass still retrying), and its recovery is tested. A failed pull falls back to the local copy; only a time-limit expiry counts as "registry unreachable". |
| UI/UX match to spec | N/A | The issue has no UI requirement; see "Visual audit". |
| Accessibility | N/A | The one new form has a `label`/`htmlFor` pair, a `role="alert"` error and a bounded numeric input. Not walked. |
| Architecture gate | PASS | A (plan) PASS and A-dup (both rounds) PASS. Nothing here conflicts with either: the rework extends the one start step and adds a keyed static beside `StartClaim`, as A-dup accepted. |
| Code organization | PASS | One start step with one owner (`start_registering`, wrapped by `start_prepared`); `RefusedStarts` has a type-plus-impl shape matching `StartClaim`. No dead code, TODO or commented-out code in the diff. |
| Security | PASS | Budget endpoint keeps `ensure_system_admin`; the new input is a bounded integer; the digest check goes through Docker's own credentials. The retry bound lowers the load on GitHub's installation rate limit. |
| Performance | PASS | The three new reads are index-bounded (query plans checked in the first audit, unchanged). The failure-path retry is now about 4 asks a minute per placement, down from about 60. |
| Visual regression | N/A | See "Visual audit". |
| Naming consistency | PASS | `START_RETRY_INTERVAL` sits beside `START_WORKER_INTERVAL`; `RefusedStarts` / `AfterRefusal` follow `StartClaim`'s style. |
| Test quality | PASS | See above. |

## Scope check

Everything in the brief's Design 1-6 and AC1-AC8 is delivered, and nothing in "Out of scope" was touched (the start deadline is unchanged; the agent is still one command at a time). This round's delta stays inside S's two required changes. The story still touches 21 production files across core, API, reconciler, host agent, web and docs; the PR should say the change is large.

## Verdict

PASS - both required changes from the first audit are met and tested, the checks I re-ran are green, and I found no new blocking defect. Ready for O to commit.

## Advisory notes

Non-blocking; none holds the story. Items 2 to 4, 6 and 7 are for the PR text.

1. **`REFUSED` is keyed by placement id only and pruned by one database's read.** Production has one database, so it is correct there; only a test binary running many databases in one process sees one test's step wipe another's note (hence the `+ 5` slack). If this code is touched again, key the map by database, or prune only the notes the same `Reconciler` wrote, and tighten the assertion to `asked == first`. (A-dup finding 2 and T's advisory say the same.)
2. **AC1 "through the poll API".** The order is tested at `RegistryService::poll_commands`, the one call the poll handler loops; there is no raw HTTP poll test. A reason is on record; adding one now would only duplicate the signal.
3. **The plan pin for the worker's `registering` read was not written.** I checked by hand in the first audit that `workload_placements_state_idx` serves it. A pin in `query_plan_tests.rs` would stop a later change to `placement::placements` from making a 1 Hz read scan the table.
4. **Default cap of 1 slows every machine until it is raised.** On a fast machine a burst of runners waits about 2 to 3 s per runner. The CHANGELOG says so; the PR description should too, and name `maxPendingPrepares` as the knob.
5. **Item 4's saving is unmeasured**, and which digest command the lossy host's Docker supports is unverified. Where neither gives a comparable digest, the prepare pulls as today, bounded by the 10 s check and 3 min pull limits. The PR should not promise a saving on the lossy host until someone measures it.
6. **A runner held by the cap still ages toward `QUEUE_TIMEOUT_MILLIS` (10 min).** On a machine whose prepares take about a minute, a burst of more than about 10 runners can see the last given up and replaced by the pool. Not lost work; worth a line in the PR.
7. **#316 is not in this branch.** Whichever PR merges second reconciles the shared seams (`NEXT_DELIVERY`, admission's candidate loop, the start step now in `start_registering`, `health_live.rs`). If #316's filtered delivery lands after this, it should use `ORDER BY c.deadline_at,c.cursor`.
8. **UI.** `pendingPreparesRequest` has no unit test and no U walk has happened; the server bounds the value, so the risk is a poor error message, not bad data.
9. **Wording, cosmetic.** `docs/fleet-api.md:724-727` reads "waits 15 seconds before the next, and also retries on every pass": the 15 s is the worker's wait and the pass is not held by it, which the sentence does not say outright. `decisions.md` (T entry) says both new tests fail with the wait disabled, but `handoff-T-green.md` says only the first does, and that is right. A doc comment in `start_latency_tests.rs` (line 180) is badly wrapped. Fix on a later touch.
10. **A flaky timing test** (`fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`) failed once under load in T-red and T-green and passes alone. It is outside this change; worth its own issue.
