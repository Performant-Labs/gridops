# Handoff-T-red: Phase 4 - Break the uncertain-placement authority deadlock (#316)

**Date:** 2026-12-11
**Branch:** fix/316-authority-deadlock (base eec649b)
**Brief / wireframe reviewed:** docs/handoffs/0316-authority-deadlock/brief.md, docs/handoffs/0316-authority-deadlock/handoff-A.md (round 2, rulings 11 to 17, plus round 1's findings 3 to 10). No wireframe (no new screen).

## A precondition

Confirmed: A returned PASS on the amended plan (round 2, commit eec649b).

## Contract choices T pinned where the brief leaves the name open

F implements against these. If F needs a different name, tell O, and T changes the test. Don't change the test yourself.

1. **Admission reason code `uncertain_placements`** (ruling 13: `diagnose` gets its own step for the predicate). It is the `reason_code` of an intent that is held only because a candidate machine has an uncertain placement.
2. **Persisted refusal count `fleet_hosts.refused_command_count`** (an INTEGER). Ruling 16 lets F choose between the host and the placement. T picked the host: refusals are about the machine's authority, and fleet health reads per host through `host_live_reads`. Each refused `issue_command` adds 1, written in `issue_command`'s own transaction. A duplicate adds nothing.
3. **Refusal warning.** It is one tracing `WARN` line per refusal. The line contains the placement ID and the command kind (`cleanup`). The wording of the reason is not pinned.
4. **`uncertain:<host>` detail.** It contains each uncertain placement's ID and the words "new work" (case-insensitive), saying new work is withheld.
5. **`issue_command`'s new return type is not pinned.** Every test that calls it (four existing call sites and the new ones) either discards the answer or goes through the new `fleet_http::placement::issue` helper, which reads the inserted `host_commands` row. F can change `Option` to the enum (design 3) without touching a test. A-dup checks the enum shape at Phase 7.

## Tests authored

| # | Test | Pins (brief AC / ruling) | Tier, and why |
|---|---|---|---|
| 1 | `fleet_http::uncertain::an_uncertain_placement_is_settled_by_the_agents_cleanup_and_the_machine_works_again` | **AC1, AC4.** The lossy-host incident: the agent restarts (new session) with a placement uncertain. The host still gets work authority, and `machine_ready` is false. A cleanup is issued, delivered through `poll_commands` (`attempt_count>=1`, and FakeDocker ran it once) and answered `Cleaned`. The placement is then `cleaned`, `local_absence_proven_at` is set and the allocation is released. The host is ready at once, and a new runner is admitted and prepared on it. | e2e (API binary + real host agent). Delivery through the poll and the agent's envelope validation can only be shown with both real (AC1: "delivered, not only inserted"). |
| 2 | `fleet_http::uncertain::a_failed_cleanup_settles_nothing` | **AC2 (failed), AC6 (health).** The agent runs the cleanup and the runtime fails it. The placement stays uncertain: no absence proof, capacity held, still queued. Fleet health's `uncertain:<host>` names it and says new work is withheld. | e2e: the same delivery path as #1. The health concern is read through the real `/api/v1/fleet/health`. |
| 3 | `fleet_http::uncertain::an_unanswered_cleanup_settles_nothing_until_its_answer_arrives` | **AC2 (unanswered).** The cleanup is delivered and run, but its result is lost (proxy). Past its deadline the command becomes `uncertain` and nothing is released. When the late `Cleaned` answer gets through, it settles the placement: the proof, and nothing else, settles it. | e2e (proxy-faulted agent, the pattern of `recovery.rs`). |
| 4 | `fleet_http::uncertain::an_undelivered_cleanup_settles_nothing_however_long_it_waits` | **AC2 (undelivered, any wait).** The agent is gone. The cleanup is issued, its deadline passes, the placement is backdated a day, and two polls sweep the machine. The command is `cancelled` with 0 deliveries and the placement is untouched. Health names it. | e2e |
| 5 | `fleet_http::uncertain::a_retried_start_is_not_placed_on_a_machine_with_an_uncertain_placement` | **AC3 (retry path).** `retry_failed_start` re-queues a failed start while another placement on the only machine is uncertain. Admission places nothing and gives the reason `uncertain_placements`. | e2e: the existing retry harness (`start_retry.rs`) gives real proof of the failed start's absence. |
| 6 | `fleet_http::uncertain::an_uncertain_placement_from_before_a_recovery_is_settled_and_the_machine_works_again` | **AC7 (design 6, stale epoch).** The admin recovers the machine while a placement is uncertain: host epoch 2, placement epoch 1. The agent re-enrolls with its journal. The test expects that the host gets authority, that new work stays withheld (the predicate counts every epoch), and that the old-epoch placement's cleanup is delivered and settles it on `Cleaned`. | e2e: recovery, re-enrolment and the agent's journal ownership are only real end to end. **If F finds no delivered command can address an old-epoch placement, design 6 says stop and report to O.** T then replaces this test with whatever O rules. |
| 7 | `gridops-core admission_tests::a_machine_with_an_uncertain_placement_takes_no_new_work_until_it_settles` | **AC3 (admission, and the scaler's `machine_ready` / `machine_available`), AC4, ruling 13.** The host holds authority and a complete inventory, and the fixture placement is uncertain. Both scaler checks are false, admission admits 0 and `reason_code` is `uncertain_placements`. After the placement settles (the `release` effect), admission admits 1 at once, with no heartbeat in between. | unit/service over the real schema: the cheapest tier for admission's SQL and diagnose. |
| 8 | `gridops-core admission_tests::no_start_is_issued_to_a_machine_with_an_uncertain_placement` | **AC3 (start issue), ruling 14.** Placement P2 is admitted, then another placement goes uncertain. `host_has_authority(P2)` is false, and `issue_command(StartRunner)` for P2 inserts nothing (the predicate inside the IMMEDIATE transaction). The uncertain placement's own `Cleanup` is still inserted ("may resolve"). | unit/service: this pins the race guard inside `issue_command`, which the reconciler test (#10) can't reach. |
| 9 | `gridops-reconciler fleet_finish_tests::uncertain::a_refused_cleanup_is_logged_and_counted_and_a_duplicate_is_not` | **AC6, ruling 16.** `finish`'s cleanup for an uncertain placement on a host without authority logs one `WARN` per pass, naming the placement and `cleanup`, and adds 1 to `refused_command_count` per pass (2 after 2 passes). With authority back, the cleanup is issued, and the same minute's re-issue is a duplicate. Neither adds a warning or a count. | reconciler unit with log capture: the warning may come from the reconciler or from core, and only this tier sees both. |
| 10 | `gridops-reconciler fleet_finish_tests::uncertain::a_prepared_runner_is_not_started_while_another_placement_on_its_machine_is_uncertain` | **AC3 (start issue via `register_and_start`), AC4.** The host holds authority on every pass. A prepared runner gets no `start_runner` and no GitHub JIT registration (`asked` unchanged) while another placement is uncertain. That placement's cleanup is issued. When the cleanup answers `Cleaned`, the next pass starts the runner. | reconciler with the fake GitHub: the only tier where "no registration minted" is observable. |
| 11 | `gridops-core tests/fleet_queue_eligibility.rs::a_github_job_passes_over_a_pool_whose_pinned_machine_takes_no_new_work` | **AC5 (GitHub, older pool first), AC4, ruling 3 (pin-aware).** `linux-host-i` is the older pool, pinned by a profile host selector to host-i, which has an uncertain placement. host-e could run its platform but for the pin. The job is owned by `linux` in `queued_job_ownership` and in `waiting_job_ownership`, and `assigned_queued_jobs` is (0, 1). After host-i settles, a new job (and the old one) go to `linux-host-i`: (2, 0). | integration over the public queue API, with no `fleet` call from autoscaling. |
| 12 | `…::a_gitlab_job_passes_over_a_choose_first_pool_whose_pinned_machine_takes_no_new_work` | **AC5 (GitLab, Choose first), AC4.** The same with a pending GitLab job and `linux-host-i` marked `choose_first` (and newer). It checks `waiting_gitlab_jobs`'s owner (the `waiting_owners` view) and `assigned_queued_jobs` (the `queued_job_owners` view). | integration |
| 13 | `…::a_pool_keeps_the_jobs_of_its_eligible_platform_and_passes_on_the_others` | **Ruling 12 (eligibility per platform).** A has eligible macOS hardware, so it keeps its macOS job. Its Linux job still falls through to `linux`. | integration. A said T may add it. The amplifier comes back, in a narrower form, without it. |

**Not duplicated.** AC1's "out of the finish queue" for a cleaned placement is existing reconciler behaviour, pinned by `fleet_finish_tests::a_pass_finishes_each_ended_placement_once`. AC8 (the sweep list) and AC9 (docs) are checked by review in Phase 6. AC10 is Phase 6's Tier 1.

**Support changes (test-owned files only; no production file is changed):**
- `fleet_http/placement.rs`: the `issue` helper (see choice 5) and a `FakeDocker.fail_cleanups` flag. `issue_start` and the two inspect/cleanup call sites use the helper.
- `fleet_http/recovery.rs`: `Faults.refuse_results` is now `pub(super)`. The one `issue_command` call site uses the helper. Two comments that said an uncertain placement "withholds work authority" now say it withholds new work.
- `gitlab_lifecycle_tests.rs`: `HOST`, `Logs` (`capture`, `text`), `Fleet::running` and `Fleet::cleaned` are now `pub(crate)`. This is visibility only.
- `fleet_http.rs`: mounts `fleet_http/uncertain.rs`.

## RED confirmation

**Commands.** Each runs under the build env and the process guard:
- `cargo test -p gridops-core --locked --lib`
- `cargo test -p gridops-core --locked --test fleet_queue_eligibility`
- `cargo test -p gridops-reconciler --locked`
- `cargo test -p gridops-api --locked --test fleet_http`

Before them, `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` passed (exit 0) and `cargo fmt --all -- --check` was clean.

**Results.** The 13 new tests fail. Every other test in those binaries passes:
- core lib: 440 passed, 3 failed. The third failure is the timing check `classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` ("held the write lock 65 ms … over 50 ms"), which ran under the load of the parallel builds. Run alone, it passes, and nothing in its path changed.
- reconciler: 174 passed, 2 failed.
- fleet_http: 160 passed, 6 failed. This includes `placement::admitted_runner_is_prepared_started_streamed_and_cleaned_on_its_host` and `recovery::an_api_restart_leaves_a_running_runner_alone`, which now use the `issue` helper and still pass.

Each test fails at the assertion of the behaviour it pins. None fails on a compile, import or setup error:

```
#1 #2 #3 #4 #6  Error: timed out waiting for work authority while a placement on the machine is uncertain
                (the deadlock itself: reconciled() keeps the restarted session from authority)
#5   uncertain.rs:447  assertion `left == right` failed: the retry is not placed on the machine  left: 1  right: 0
#7   admission_tests.rs:3727  panicked: no machine is available for new runners
#8   admission_tests.rs:3816  panicked: the reconciler's pre-check stops the start before it registers a runner
#9   fleet_finish_tests.rs:267  the refused cleanup is a warning naming the placement: <only the capture line>  left: 0  right: 1
#10  fleet_finish_tests.rs:332  no start while a placement on the machine is uncertain  left: 1  right: 0
#11  fleet_queue_eligibility.rs:257  left: [(100, "linux-host-i")]  right: [(100, "linux")]
#12  fleet_queue_eligibility.rs:306  left: [(500, Some("linux-host-i"))]  right: [(500, Some("linux"))]
#13  fleet_queue_eligibility.rs:351  left: [(100, "linux-host-i"), (102, "linux-host-i")]  right: [(100, "linux"), (102, "linux-host-i")]
```

**Checking that the tests can pass (#1 to #6).** These five e2e tests all stop at the first missing behaviour (authority), so their later steps don't run on today's code. To check those steps, T made a temporary local change that is not part of this phase's diff. It removed the uncertain clause from `reconciled()` (the authority half of 2B) and re-ran them, then reverted the change with `git checkout`.
- #2 and #4 then went past delivery, the failure or cancellation, and every "nothing released" assertion, and failed only on the health detail. That part is the feature: today's detail is "1 placement on fleet-host is uncertain: …".
- #3 went past the deadline sweep (the command became `uncertain`) and stopped at the same health assertion. The first version of #3 waited for the agent's own heartbeats to sweep, and the probe showed they don't sweep in time. It now sweeps with a poll, as `recovery.rs` does.
- #1 and #6 failed at `machine_ready` (the new-work gate).
- #5 failed at the retry placement (the admission gate).

The queue fixture (#11 to #13) was checked separately against `authorized_backends!` plus the selector rule in the leftover test DBs:
- `linux-host-i` → host-i only (selected; uncertain), and host-e is excluded by the pin;
- `linux` → host-i and host-e;
- `linux-host-i`'s macOS platform → the Mac.

## Ready for F

RED is valid. F may implement against these tests.

Notes for F:
- The four existing test call sites of `issue_command` no longer depend on its return type. Change it as design 3 says. You need no test edits.
- `a_refused_cleanup_is_logged_and_counted_and_a_duplicate_is_not` reads `fleet_hosts.refused_command_count`, so the migration (`0055_…`) must add that column (choice 2).
- AC7 (#6) is the desired outcome of design 6. If an old-epoch placement can't be reached by a delivered command, stop and report it in handoff-F, as design 6 says. Don't weaken the test.
- Room::load (the scaler's per-platform slots) shares `authorized_backends!` with `machine_ready` and `machine_available`, which #7 pins. No separate test pins `choose_platform`'s slot count. A-dup should confirm the predicate went into the macro, not only into the two functions.
