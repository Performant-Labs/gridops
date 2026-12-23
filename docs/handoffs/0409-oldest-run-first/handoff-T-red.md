# Handoff-T-red: Phase 4 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-22
**Branch:** issue-409-oldest-run-first
**Brief / wireframe reviewed:** `docs/handoffs/0409-oldest-run-first/brief.md`, issue #409 with its comments; no wireframe (uiSurface false)

## A precondition

N/A. The run is `single-review`, which skips the plan review (A), so there is no `handoff-A.md`. What the
brief leaves to the plan is F's to settle, except the names fixed under "Contract" below.

## Contract the tests fix

The brief suggests these names; the tests need exact ones. If one is wrong for the design, say so in
`handoff-F.md` and T changes the test.

- Migration `0068` (the next after `0067`), columns and an index only, columns in this order:
  - `runner_pools.per_run_runners INTEGER NOT NULL DEFAULT 0`
  - `runners.target_run_id INTEGER`, then `runners.target_run_label TEXT` (the label as registered)
  - index `runners_target_run_idx` on `(target_run_id,status)`; it may be partial
- API field `perRunRunners` on `POST`, `PUT`, both `GET`s and both audits, named in backticks in
  `docs/openapi/gridops-v1.json` on all four operations.

`target_run_label` is not in the brief. A machine's runner is registered on a later pass than the one that
inserts it, and a retry copies the row, so the label has to be stored. The run id alone cannot give it back:
see point 1 under "Found while writing the tests".

## Tests authored

31 new tests, and 3 existing ones extended. The label table is `testdata/per-run-labels.json` (24 cases), read
by the core and the webhook test.

**Reconciler** (`crates/gridops-reconciler/src/per_run_runner_tests.rs`, 22, integration): whole passes on a
real database file, with the existing stand-in manager and GitHub, and the existing fleet machine. What a
runner is for is read from the registration GitHub received. This is the cheapest tier at which label, order,
count and clean-up are visible together.

| Test | Pins |
|---|---|
| `a_per_run_job_gets_a_runner_with_only_its_runs_label` | Exactly the system labels and the run's label; Docker and Tart; setting on and off; name starts with the pool's |
| `a_token_registered_per_run_runner_is_given_only_its_runs_label` | The same for pools that register with a token |
| `a_repository_pools_per_run_runner_is_registered_in_the_runs_repository` | Registered where the run's jobs are |
| `the_run_that_has_waited_longest_gets_all_its_runners_first` | "Done when" 1; a re-run does not jump ahead |
| `merge_queue_runs_and_long_waits_go_before_other_runs` | Both tiers; a faked branch name gains nothing; an event that arrives later; a pool's own window; setting off is by age |
| `plain_and_per_run_jobs_share_the_pool_by_age` | One order for both kinds |
| `a_queue_without_per_run_labels_is_served_as_before_whatever_the_setting` | Owners, desired counts, rows and labels as before #409 |
| `a_run_gets_one_runner_per_waiting_job_beside_the_pools_plain_minimum` | No scale factor for a run; the minimum stays plain; nothing kept warm afterwards |
| `a_runner_for_one_label_of_a_run_does_not_cover_a_job_that_asks_for_another` | Point 1 below |
| `runners_on_the_way_in_one_pool_count_for_the_run_in_every_pool` | The mixed case: one pool on, one off |
| `two_passes_at_once_start_no_more_runners_than_the_run_has_jobs` | Two reconcilers held between admission and insert; unused capacity is given back |
| `a_pool_being_deleted_starts_no_per_run_runner` | #402's guard on the per-run insert |
| `a_run_whose_runner_is_gone_gets_another` | Died; job handed back; restart between insert and registration |
| `the_periodic_sync_finds_a_per_run_job_and_the_end_of_its_run` | No webhook at all |
| `a_cancelled_runs_idle_runner_makes_room_for_the_next_run` | "Done when" 2; kept while the run stopped waiting only just now |
| `only_a_runner_no_job_was_given_to_is_removed_when_a_runs_jobs_are_taken` | A runner a job names is kept even when not marked busy (#405) |
| `with_the_setting_off_an_idle_per_run_runner_goes_at_the_idle_timeout` | Not before the timeout, and while another runner works |
| `a_fleet_runner_has_only_its_runs_label_and_is_not_removed_while_it_connects` | Fleet registration; the grace period starts at the connection |
| `a_failed_fleet_start_is_retried_for_the_same_run` | The retry insert keeps run and label |
| `a_failed_fleet_start_is_not_retried_when_the_run_needs_no_other_runner` | Nothing waiting; covered by another runner |
| `a_cancelled_runs_queued_start_request_is_withdrawn` | The #295 part |
| `an_idle_per_run_runner_is_not_evicted_for_other_work` | Excluded from today's eviction; the same runner made plain is still taken |

**Core** (`crates/gridops-core/tests/per_run_runners.rs`, 4, integration):

| Test | Pins |
|---|---|
| `every_matcher_serves_exactly_the_jobs_of_the_label_table` | The SQL matcher (host and fleet pools) and fleet placement's Rust matcher |
| `a_per_run_job_goes_to_the_pool_its_plain_label_would` | Choose first / last, a full pool, a paused pool, repository access |
| `ownership_gives_the_first_pools_last_place_to_the_run_served_first` | Ownership and the choice of the next run use one order |
| `the_migration_rewrites_no_big_table` | `runners` and `workflow_jobs` keep their root pages |

**API** (5):

| Test | Pins |
|---|---|
| `a_queued_job_scales_a_pool_exactly_when_the_label_table_says_it_serves_it` (`src/webhooks/per_run_tests.rs`) | The webhook's Rust matcher |
| `a_per_run_job_is_shown_under_its_pool_and_a_wrong_run_id_as_a_missing_label` (`src/resources/fleet_queue_tests.rs`) | The Overview: served, wrong run id, paused pool |
| `the_per_run_setting_is_off_by_default_kept_by_edits_and_audited` (`tests/fleet_http/per_run_runners.rs`) | The setting over HTTP; no rolling replacement |
| `the_openapi_spec_describes_the_per_run_setting_on_every_pool_operation` (same file) | The published description |
| `a_runner_the_api_starts_is_plain_and_counts_for_no_run` (same file) | The third insert: plain labels, no run id; 409 and no row when the pool is marked `deleting` between the check and the insert |

**Extended:** the three upgrade tests in `crates/gridops-core/tests/fleet_schema.rs` pin every added column and
index on `runners`, so they now list the migration above.

**Harness changes:** the stand-in GitHub records registrations, serves repository registrations and sync pages;
the stand-in manager can hold admissions together; `Fleet::github_autoscaling`. One fixture in
`control_plane_contracts.rs` is now built from JSON, so a new optional pool field does not break its compile.

## RED confirmation

`cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast`, under the run's build
environment and process guard: exactly these 34 tests fail and no other does. `cargo fmt --all -- --check` and
CI's clippy command on the three crates are clean.

Everything in the reconciler fails because no runner is started for a per-run label (left is what the pass did):

```
a_cancelled_runs_idle_runner_...           left: []            right: [Some(100)]
a_cancelled_runs_queued_start_request_...  one start request waits for a machine: left: []  right: [("queued", "starting")]
a_failed_fleet_start_is_not_retried_...    Error: no placed runner in pool-gh; the pool's events: []
a_failed_fleet_start_is_retried_...        Error: no placed runner in pool-gh; the pool's events: []
a_fleet_runner_has_only_its_runs_label_... Error: no placed runner in pool-gh; the pool's events: []
an_idle_per_run_runner_is_not_evicted_...  Error: no placed runner in pool-gh; the pool's events: []
a_per_run_job_gets_a_runner_...            one runner is registered; docker, setting on: true: []  left: 0  right: 1
a_pool_being_deleted_starts_no_...         before the deletion: left: []  right: [Some(100)]
a_queue_without_per_run_labels_...         runner pools have no per-run setting
a_repository_pools_per_run_runner_...      left: []            right: [("repos/octo-org/web", Some(101))]
a_run_gets_one_runner_per_waiting_job_...  minimum 0: left: {}  right: {Some(100): 1}
a_run_whose_runner_is_gone_...             died: the first runner: left: []  right: [Some(100)]
a_runner_for_one_label_of_a_run_...        left: []            right: [Some(100)]
a_token_registered_per_run_runner_...      one runner is started: []  left: 0  right: 1
merge_queue_runs_and_long_waits_...        setting on: true: left: []  right: [Some(100), Some(104), Some(101)]
only_a_runner_no_job_was_given_to_...      left: []            right: [Some(100), Some(100)]
plain_and_per_run_jobs_share_...           left: [None, None]  right: [None, Some(100), None]
runners_on_the_way_in_one_pool_...         started in pool-b: left: {}  right: {Some(100): 2, Some(101): 1}
the_periodic_sync_finds_...                left: []            right: [Some(100)]
the_run_that_has_waited_longest_...        left: []            right: [Some(102), Some(102), Some(101)]
two_passes_at_once_...                     left: []            right: [Some(100), Some(100), Some(100)]
with_the_setting_off_...                   left: []            right: [Some(100), Some(101)]
```

Core and API:

```
every_matcher_serves_...                   every valid per-run label in the table: owned: false; 0 jobs for its machines
a_per_run_job_goes_to_the_pool_...         left: {}  right: {100: "old", 101: "old", 102: "new", 103: "new"}
ownership_gives_the_first_pools_...        left: {}  right: {200: "second", 201: "first"}
the_migration_rewrites_no_big_table        no migration follows 0067
three upgrade tests (fleet_schema.rs)      runner_pools: added columns: right has ("per_run_runners", "INTEGER"), left does not
a_queued_job_scales_a_pool_...             every valid per-run label in the table: 0 runners wanted
a_per_run_job_is_shown_under_its_pool_...  left: (0, 0, [...--run-100, ...--run-101])  right: (1, 0, [...--run-101])
the_per_run_setting_is_off_by_default_...  left: Null  right: false
the_openapi_spec_describes_...             all four operations do not describe perRunRunners
a_runner_the_api_starts_is_plain_...       runner pools have no per-run setting
```

Three tests guard behaviour that exists today and must stay (plain queues, the API's own runner, a pool being
deleted). Their guards would pass on today's code, so each first asks for something #409 adds, and fails there.

A test that needs the setting switches it on only if the column exists, so before the migration it fails on
behaviour and not on an SQL error. T makes that strict at Phase 6.

**The tests can be met.** They passed against a throwaway prototype built outside the worktree and since
removed, except the OpenAPI one (documentation, not prototyped). The prototype was crude and is not a design.
With it, 11 faults were put in one at a time (no count in the insert, count without the label, no grace period, the merge
queue taken from the branch name, eviction of per-run runners, retry without the run, and so on). Each made the test
named for it fail. One did not at first: the two-pass test used two jobs, which two passes cannot over-start.
It now uses three.

## Found while writing the tests

1. **Counting by run id alone strands jobs.** A run can wait on two pool labels, or have other jobs queued for
   GitHub's own machines. A runner carries one label. If runners on the way and waiting jobs are counted per run
   only, an idle runner for label A covers a job that asks for label B, and that job waits for ever. Count per
   run **and label**. The brief's wording ("the run's jobs in status `queued`") is too wide in the same way.
2. **After a restart, the built-in host's row is never ended.** A `starting` row with no container is skipped by
   the manager reconcile, and `expire_queued` only reads fleet intents. As a runner on the way it would block
   its run for ever. The test allows 20 minutes.
3. **Raising `desired_count` for per-run jobs has two side effects** to undo: after the clean-up the pool
   fills the gap with plain warm runners until its idle timeout, and lowering it too far makes the
   `active > desired` path delete a runner that is still connecting (it hit a retry's replacement).
4. **The ownership query already walks a whole `workflow_jobs` index:** `github_job_candidates` filters on
   `status='queued' OR (? AND ...)`, and the plan is `SCAN wj USING INDEX workflow_jobs_run_status_idx`. Adding
   `wj.status<>'completed'` gives `workflow_jobs_open_created_idx`, as the Overview's query already does. It
   matters here because the new work calls this query more often.
5. **The issue's order has two readings** when an older run also has a newer job: "the run with the oldest waiting
   job without a runner" or "no job starts while an older run has one waiting". The tests use only cases where
   both agree. The second is the "Done when", and fits the brief's age of a run (its oldest waiting job).

## Notes for F

- `CreateRunnerPool`, `UpdateRunnerPool` and the reconciler's `Runner` have full literals in unit tests inside
  the source files (`models.rs`, `main.rs`, `builtin_host.rs`). Adding a new field's line there is fine.
- **Make each new query on `workflow_jobs` or `runners` a named constant.** The brief's plan tests need the SQL, which does
  not exist yet, so T writes them at Phase 6. T also tests the parser and Rust matcher directly then.
- `platform_jobs`, `queued_job_ownership`, `load_pool`, `reconcile_pool`, `maybe_sync_github` and
  `idle_fleet_runner_to_evict` are called by the tests with today's signatures.
- Keep times that a grace period reads in tables named `runner...` or `workflow...`: the tests let time pass by
  moving every `*_at` column of those back.

## Not covered by these tests

- Query plans (Phase 6, above).
- A fleet pool of repositories, and a fleet runner that registers with a token (persistent mode). The first
  needs the run's repository as `a_repository_pools_...` pins it for the built-in host.
- A job GitHub has handed to a runner while its API still lists it as queued, with nothing recorded here. No
  signal shows it, so it is the residual risk the plan must state; GitHub's refusal to delete a busy runner is
  the last line.
- The docs, the changelog and the real local run.

## Ready for F

RED is valid. F may implement against these tests.
