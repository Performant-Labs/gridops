# Handoff-T-green: Phase 7 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md` (round 2)
**Handoff-T-red:** `docs/handoffs/0409-oldest-run-first/handoff-T-red.md`

**Verdict: PASS.** Second round. Both blocking findings of the first round are fixed, the suite is green and no
blocking Tier 2 issue remains. No UI surface, so U is N/A: ready for S.

## The first round's blocking findings

| Finding | Result |
|---|---|
| 1. `make_room` removed a plain runner a job names | Fixed. `an_idle_plain_runner_makes_room_for_a_run_unless_a_job_names_it` passes. With F's condition taken out again it fails: "a runner a job was given to was removed" |
| 2. The document missed manual-mode pools | Fixed. The row and the autoscaling check are in `docs/per-run-runners.md`. The "Queued jobs" text is unchanged, and the document says it is wrong for this case |

The documented listing and switch-on commands were run as written, against this branch's API on a new database with
one autoscaling and one manual pool. Both exit 0, the listing shows `autoscalingEnabled` for each pool, and both
pools read `perRunRunners: true` afterwards.

## GREEN confirmation

| Command | Result |
|---|---|
| `sh scripts/check-temp-leaks.sh cargo test --workspace --locked --no-fail-fast`, on F's commit | 1764 passed, 14 failed, 11 ignored; no temporary entries left |
| `cargo test -p gridops-manager --locked --no-fail-fast` | 117 passed, 0 failed |
| `sh scripts/check-temp-leaks.sh cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast`, with this round's test changes | 1326 passed, 0 failed, 8 ignored; no temporary entries left |

The 14 failures are all in `gridops-manager`, which #409 does not change, and all say
`path must be shorter than SUN_LEN`: under the leak check, this run's temporary directory makes their socket paths
too long. They pass without the wrapper (second row), so every test of the workspace has passed.

## Tests changed in this round

F flagged no test as wrong. No test was added; two gained a case. No production code changed.

| Test | New case | Fails without |
|---|---|---|
| `an_idle_per_run_runner_is_not_evicted_for_other_work` | A job only a per-run runner can take keeps no idle plain runner; a plain job does. This was F's second eviction condition, which had no test | That condition: checked by turning it off, then restored |
| `a_per_run_job_is_shown_under_its_pool_and_a_wrong_run_id_as_a_missing_label` | With the pool in manual mode the job is that pool's manual job, as the document now says | Not fault-checked |

`evidence.md`: one entry added (how the Overview counts a manual-pool job), and one excerpt completed to the whole
source line.

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| Format | `cargo fmt --all -- --check` | PASS |
| Lint | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| Tests | above | PASS |
| Server starts, real run | `python3 -I docs/handoffs/0409-oldest-run-first/local-run.py <gridops-api> <gridops-reconciler>`, all six scenarios, rebuilt with round 2 | PASS: 23 runners, 0 problems |
| OpenAPI file parses | `jq -e . docs/openapi/gridops-v1.json` | PASS |

F did not repeat the local run in round 2; it matches the first round: the order, 124 s to remove a cancelled run's
runner, the lost start given up after 605 s, and the "one too many" note without webhooks.

**Not run:** the web job and `redocly lint` (no `node_modules`). #409 changes no web source, and its only OpenAPI
change is to descriptions. CI runs them.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage of the brief's test list | Read against the tests | PASS, gaps under Advisory |
| Test quality and proportion | The two new cases extend the test of the same behaviour | PASS |
| Runner inserts | The API's `provision` differs from `158b5c1` only by a comment: plain labels, no run id, 409 for a pool being deleted, with its test. The other three carry the run or none | PASS |
| Removal safety | The round 2 predicate, and its test with and without the fix | PASS |
| No job waits for ever | The document against the pool states | PASS |
| Query plans | Plan tests, and `EXPLAIN QUERY PLAN` of the changed predicate | PASS, see Advisory |

## Acceptance criteria status

| Criterion | Status | Backed by |
|---|---|---|
| No job starts while an older run has one waiting without a runner | PASS | `the_run_that_has_waited_longest_gets_all_its_runners_first`, local run `order` |
| Cancelling a run frees its idle runners' slots | PASS | `a_cancelled_runs_idle_runner_makes_room_for_the_next_run`, local run `cancelled` |
| A runner that has accepted a job is never removed | PASS | `only_a_runner_no_job_was_given_to_is_removed_when_a_runs_jobs_are_taken`, the make-room test |
| Without per-run labels, behaviour is as before | PASS | `a_queue_without_per_run_labels_is_served_as_before_whatever_the_setting` |
| Label contract: only the run's label, own run id only | PASS | registration tests, the label table through both matchers |
| Merge queue and priority window; a faked branch gains nothing | PASS | `merge_queue_runs_and_long_waits_go_before_other_runs` |
| Count per run across pools and passes | PASS | the mixed-pools, two-pass and retry tests |
| #402's guard holds | PASS | the pool-being-deleted tests and the fleet statement test |
| Measurement repeated on real runs | Not testable before a deploy | the operator closes #409 |

## Blocking issues

None.

## Advisory notes

- **Query plan changed in round 2.** For a per-run runner the job check used the run's index
  (`SEARCH taken USING INDEX workflow_jobs_run_status_idx`). With the `target_run_id IS NULL OR` form it walks
  every open job (`SCAN taken USING INDEX workflow_jobs_open_created_idx`), once per idle runner considered. No
  finished job is read, so it is bounded. If open jobs ever pile up, one predicate per kind of runner would restore
  the search.
- **For the PR body** (from `handoff-F.md`, known issues): the wrong "Queued jobs" text for a per-run job only a
  manual pool matches, and the one plain runner a job cancelled before the next pass can leave until the idle
  timeout.
- `plain_share` can drop warm plain runners above those in service early, never below the minimum (read from the
  code, no test). F keeps it, with the reason in `handoff-F.md`.
- Not covered by a test: a fleet pool of repositories; token registration on a machine; several fleet machines (the
  count is database-wide); a paused pool and a switched-off built-in host draining per-run runners.
