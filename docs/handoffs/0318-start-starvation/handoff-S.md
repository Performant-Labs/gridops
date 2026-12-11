# Handoff-S: Phase 8 - Start commands starve behind slow prepares (#318)

**Date:** 2026-12-11
**Branch:** fix/318-start-starvation (head 1ee97f0; diff base eede8ba = origin/master)
**Issue:** #318
**Handoff-T reviewed:** docs/handoffs/0318-start-starvation/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0318-start-starvation/handoff-A.md (plan review, PASS) and handoff-A-dup.md (anti-duplication gate, PASS)
**Handoff-F reviewed:** docs/handoffs/0318-start-starvation/handoff-F.md
**Operator-facing report:** none. See "Visual audit" below.

## A precondition

Confirmed. `handoff-A.md` returned PASS (seven warn findings, no block). `handoff-A-dup.md` returned PASS (three warn findings, no action required).

## T precondition

Confirmed. `handoff-T-green.md` reports "Blocking issues: None". All 12 RED tests are GREEN, and the ten existing tests that the default cap, the new column and the new order broke were repaired in the tests only.

## Visual audit (visual-diff precondition): not performed, and why

- The issue is a backend and agent fix. Its eight acceptance criteria say nothing about a screen. `handoff-A.md` records "Wireframe: N/A (no new screen)". There is no preview, wireframe, design-spec slice or baseline for a live page to be diffed against.
- The one rendered surface is a small form F added so the cap can be set (A finding 4 asked for the UI layer): "Runners preparing at once" in the machine's Budget section, plus one new waiting-reason label. With no reference there is nothing to take a pixel diff against, so I did not write the operator HTML report.
- I could not have run the diff anyway: ImageMagick `compare` and `magick` are not on PATH in this environment, and `node_modules/playwright` is absent (only `@playwright/test` is installed).
- I audited the UI code by reading it (diff of `admin-contracts.ts`, `machine-budget.ts`, `machine-budget-section.tsx`, `query-contracts.ts`, `fleet-profile-section.tsx`, the route). I make no claim about how it looks. F's handoff says "U should walk it". No `handoff-U.md` exists for this run, so that walk is still owed.
- If the operator wants a rendered check of the new form, that is a separate step that needs a reference decision and ImageMagick installed.

## Preview / spec sanity check

The spec is the issue body (`brief.md`). No source-of-truth defect found. The deadlines it quotes check out against the code (prepare 1,200,000 ms at `admission.rs:1189`, start 30,000 ms, inspect 25,000 ms, cleanup 55,000 ms). The mechanism it describes matches the code I read (`NEXT_DELIVERY` ordered by cursor, `limit: 1`, the unconditional pull). No ADVISORY-HOLD.

## Spot checks I ran (Tier 3, not a repeat of T's Tier 1/2)

All through the build-env/process-guard wrapper, target `/home/deploy/.cache/cargo-target-wt-0318-b3a593946c51`.

| Check | Result |
|---|---|
| `cargo test -p gridops-core --lib -- query_plan_tests` | 6 passed (incl. the EDF test, the undelivered-event test, and the #179 plan test) |
| `cargo test -p gridops-api --bins -- health_live::tests` | 15 passed, 1 ignored |
| `cargo test -p gridops-reconciler --bin gridops-reconciler -- start_latency_tests` | 2 passed |
| `cargo test -p gridops-host-agent --test docker_pull` | 4 passed |
| `cargo test -p gridops-api --test fleet_http -- start_starvation recovery` | 19 passed |
| `cargo fmt --all -- --check` | clean |
| Query plans (SQLite 3.46.1, every migration applied to a scratch in-memory DB) | the start worker's `registering` read: `SEARCH p USING INDEX workload_placements_state_idx (state=?)`; `busy_preparing`: `COVERING INDEX workload_placements_host_idx (host_id=? AND state=?)`; `undelivered_since`: `fleet_events_host_kind_time_idx (host_id=? AND kind=? AND created_at>? AND created_at<?)`. No scan on any of the three. |

I did not re-run the full workspace, clippy or `npm test`; T-green reports them clean and F reports the same.

## Spec compliance

| Item / AC | Check | Compliant |
|---|---|---|
| Design 1: `NEXT_DELIVERY` orders by `c.deadline_at, c.cursor`; a running command is not preempted | `commands.rs:57`; the agent is serial and a `delivered` command is only redelivered after the existing cutoff, so nothing is taken back. Doc comments no longer say "oldest". | YES |
| AC1: two older 20-min prepares and a newer start: the start is delivered next | Core test `a_short_deadline_command_goes_out_before_older_long_deadline_prepares`, run for start, inspect and cleanup; T mutation-checked it. It runs at `RegistryService::poll_commands`, the one call the poll handler makes. The brief also says "through the poll API"; there is no raw HTTP poll test (advisory 2). | YES (advisory 2) |
| Design 2 / AC2: the start is issued without waiting for the next pass | `fleet::start_worker` (1 s) runs `fleet::start_prepared`, the old loop body moved, not copied; `tick` calls the same function; `StartClaim` makes the two register a runner once. `START_COMMAND_DEADLINE_MILLIS` is untouched. Tests: `a_prepared_runner_is_started_without_waiting_for_the_next_pass`, `the_start_step_and_a_pass_register_a_prepared_runner_once`. | YES, with one defect on the failure path (required change 1) |
| Design 3 / AC3: cap on in-flight prepares; the extra runner stays queued and is not lost | `busy_preparing` beside `domains_fit`; counts `preparing` + `registering` per host; per-host cap through `PUT /fleet/hosts/{id}/budget` (1 to 64, 0 gives 400), default `DEFAULT_MAX_PENDING_PREPARES = 1`, migration 0055. The brief allows "per host or profile". The default keeps a start within its window (reasoning in the const's doc and in handoff-F). Test `a_machine_takes_no_more_unstarted_prepares_than_its_cap_and_the_next_runner_waits`. | YES |
| Design 4 / AC4: no pull when the digest matches; pull when it differs; unreachable registry serves the local copy within the limit; pinned-by-digest and present is not pulled | `ensure_image` through `docker_within`, `REGISTRY_CHECK_LIMIT` 10 s, `PULL_WITH_FALLBACK_LIMIT` 3 min (10 min only when there is no copy to fall back on, as today). Four `docker_pull` tests. | YES (the saving on Io is unmeasured; see advisory 5) |
| Design 5 / AC6: the sweep | Table below, verified against the code. Each starvable kind (start, inspect, cleanup) runs through the AC1 test. | YES |
| Design 6: count, log and show expired-undelivered commands per host with the kind | `cancel_undeliverable` writes a `tracing::warn!` and a `fleet.command.undelivered` event (kind, placement, allowed/elapsed ms) through `audit_and_event` for every pending command cancelled on its deadline; a delivered one that goes uncertain writes none. `undelivered-commands:<host>` concern from one index-bounded read. | YES (the design doc's concern table was not updated; required change 2) |
| AC5: the Io scenario end to end | `on_a_machine_whose_prepares_outlast_a_start_every_start_is_delivered`: prepares 7.5 s, start allowed 7 s, three runners, the default cap; no command expires undelivered, every runner `running`. T showed it failing on the base (two of three starts expired). The test plays the reconciler, so it proves the cap and the agent's order; the worker's latency is AC2's test. | YES |
| AC7: docs | `docs/fleet-agent.md` (new section: delivery order, cap, start latency, when the image is pulled, the event and concern), `fleet-api.md`, `fleet-automation.md`, OpenAPI, CHANGELOG. The fleet-health design doc's concern table is missing the new row. | YES for the three things AC7 names; row missing (required change 2) |
| AC8: checks | fmt re-checked by me; clippy, workspace tests, `npm run lint`, `npm test`, `tsc` reported clean by F and T-green. | YES (as reported) |

### AC6: the sweep, for the PR text

Every command kind, its deadline and the verdict. I checked the writers by grep over non-test code (`issue_command` at `reconciler/src/fleet.rs:672, 749, 762, 810`; the prepare `INSERT INTO host_commands` at `admission.rs:1210`).

| Kind | Allowed (less the 5 s delivery margin) | Starved before? | Verdict now |
|---|---|---|---|
| `start_runner` | 30 s (`START_COMMAND_DEADLINE_MILLIS`) | Yes, behind prepares | Delivered ahead of any queued prepare (earliest deadline first); test 1. Also bounded by the per-host cap. |
| `inspect` | 25 s (`INSPECT_INTERVAL_MILLIS - 5_000`) | Yes | Delivered first; test 1. |
| `cleanup` | 55 s | Yes | Delivered first; test 1. |
| `prepare_environment` | 20 min | No: the longest deadline, it goes last | No change needed. Capped per host so retries cannot outrun the start window. |
| `stop`, `drain`, `drain_host`, `inspect_host`, `upgrade_agent`, `execute_sandbox`, `sandbox_file`, `sandbox_artifact` | none issued | Cannot starve | No server-side writer exists today (protocol, agent dispatch and test fixtures only), so nothing can queue them. Whoever adds a writer gets earliest-deadline-first for free. |

A placement's own order cannot invert: its start is issued only after its prepare has succeeded, and its cleanup only with start evidence. Between kinds, an `inspect` (25 s) sorts ahead of a `start_runner` (30 s). That is intended: it is the shorter deadline.

## Test-quality audit (`testing/test-quality.md` §7)

- **Per test:** each of T's 12 tests names one behaviour and fails for the right reason. T mutation-checked the EDF test (reverting the `ORDER BY` fails it), showed RED on stand-ins for the reconciler tests, and the e2e tests were RED on the base. Test 9 (a moved tag is pulled) is a declared guard that passes on the base; it earns its place because it stops a fix from never pulling.
- **Tier choice:** proportionate. Order, event and plan checks sit in core at the registry, the worker at reconciler level, and the cap and the Io case at the API binary with the real agent. The agent tests use the existing stand-in pattern.
- **Looped test:** `a_short_deadline_command_goes_out_before_older_long_deadline_prepares` loops over three kinds and builds a fixture per pass. The ordering is kind-agnostic, so it re-proves one branch three times. I accept it because AC6 asks that "each starvable kind has a test" and it is still one test. Not a finding.
- **Repaired existing tests:** raising the cap in two shared fixtures (`admitted_placement`, `configure_host`) is justified; those tests place several runners in a row and do not test the cap. The repaired `recovery::a_start_queued_behind_a_slow_one_expires_before_reaching_the_machine` keeps its assertions and gives the running start the earlier deadline, so it still covers "a start behind a running command expires". It passes on the base too, so it is a guard, not a RED test.
- **Smells:** no assertion-free, tautological or snapshot test; no coverage padding. The new `tracing::warn!` line and the UI form are not tested, which T said on purpose.
- **Gap, not a smell:** nothing guards the worker's retry rate on a failing registration (required change 1).

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | `maxPendingPrepares` is additive on the budget body, the receipt and the host read; 0 or above 64 gives 400 through the core's `InvalidRequest`; OpenAPI updated (request, receipt, host detail, endpoint description). |
| Error handling | FAIL (one item) | A failing registration is now retried every second with no backoff (required change 1). Everything else checked: a failed pull falls back to the local copy; only a time-limit expiry counts as "registry unreachable". |
| UI/UX match to spec | N/A | The issue has no UI requirement; see "Visual audit". |
| Accessibility | N/A | The new form has a `label`/`htmlFor` pair, a `role="alert"` error and a numeric input with `min`/`max`. Not walked. |
| Architecture gate | PASS | A PASS (plan) and A-dup PASS. No finding of mine conflicts with them; required change 1 is on the failure path of a worker A prescribed ("its own short schedule"), which A did not examine for retry rate. |
| Code organization | PASS | One step with one owner (`start_prepared`); the cap check sits beside `domains_fit`; `docker()` is a wrapper over `docker_within`. `StartClaim` as a process-wide static is explained in handoff-F and accepted by A-dup. No dead code, TODOs or commented-out code in the diff. |
| Security | PASS | Budget endpoint keeps `ensure_system_admin`; the new input is a bounded integer; the digest check goes through Docker's own credentials with no new registry client or secret path. |
| Performance | FAIL (one item) | The three new reads are index-bounded (plans above). The failure-path retry rate is not (required change 1). |
| Visual regression | N/A | See "Visual audit". |
| Naming consistency | PASS | `max_pending_prepares` / `maxPendingPrepares` / `machines_busy_preparing` / `fleet.command.undelivered` / `undelivered-commands:<host>` follow the neighbouring names (`fleet.command.unreceived`, `machines_failing_starts`, `start-failures:<host>`). |
| Test quality | PASS | See above. |

## Scope check

Everything in the brief's Design 1 to 6 and AC1 to AC8 was delivered, and nothing in "Out of scope" was touched (the start deadline is unchanged; the agent is still one command at a time). The story touches 21 production files across core, API, reconciler, host agent, web and docs, past F's own guideline; A passed it as one plan and T's RED suite spans every item, so I do not count that against it. The PR should still say the change is large.

## Verdict

REWORK — one defect to fix, one small docs gap to close. Production change needed, so this is not test-only.

1. **Bound the start worker's retry of a failing registration** (`crates/gridops-reconciler/src/fleet.rs`, `start_worker` line 360 and `start_prepared` line 379).
   - **Problem.** `start_worker` runs `start_prepared` every `START_WORKER_INTERVAL` (1 s). When `register_and_start` returns an error, `start_prepared` only logs it, and `expire_registering` does not give up the placement until `REGISTRATION_TIMEOUT_MILLIS` (10 min, line 47). So a placement whose registration keeps failing is retried about 600 times in those 10 minutes, each time with a `generate_jit_config` or `generate_registration_token` call to GitHub (`fleet_material` for GitLab) and a `tracing::warn!`. Before this change the retry was once per pass (default 30 s, so about 20 times). That is a 30-fold rise in the request rate on the failure path, and nothing in the GitHub client backs off (`crates/gridops-core/src/github.rs` has no rate or retry-after handling; the installation token is cached, the registration call is not). `docs/fleet-api.md:724` now says "retries the registration about every second", so F chose it, but no handoff weighs it.
   - **Why it matters.** The failures that persist for minutes are the ones that matter: a GitHub App missing a permission (403 or 404), an outage, a secondary rate limit (403 with `Retry-After`), or #130's 409 on a held name. Each registering placement then costs about 60 calls a minute. The default cap holds one registering placement per machine, so five machines in that state make about 300 calls a minute against a baseline GitHub installation limit of 5,000 requests an hour. Retrying a rate-limit refusal every second is also the way to extend it. When it happens, the whole GitHub integration (token mint, job sync, runner registration) suffers, not only the fleet.
   - **Required.** Keep the first attempt immediate (AC2 must still hold: a start within about a second of the prepare's result). After an attempt that failed, the worker must not try that placement again for a stated, named interval of at least several seconds, chosen by F with its reason in a doc comment. The pass (`tick`) keeps retrying on every pass exactly as before, so #130's cap and every existing pass-driven test stay as they are. The `tracing::warn!` repeats at the same reduced rate. The per-placement record of the last failure must be dropped when the placement leaves `registering` (a static set cleaned in `StartClaim::drop`, or a map pruned on each step), so it does not grow.
   - **Test.** One new test in `crates/gridops-reconciler/src/start_latency_tests.rs`, on the existing `GitHubRegistrations` harness (`conflict` makes every registration fail, `asked` counts the calls): with the worker running for a few seconds and the registration refused, GitHub is asked only a small, bounded number of times (assert an upper bound well under the number of 1 s steps), and once `conflict` is cleared the start still goes out. It must fail on the current code.
   - **Docs.** Fix the sentence in `docs/fleet-api.md` (line 724) to say what the worker now does.
2. **Add the new concern to the live-concern table** in `docs/design/fleet-health.md` (the "Live (`collect_live`, #201)" table, near line 418): a row for `undelivered-commands:<host>`, warning, "a command of the machine was cancelled undelivered (`fleet.command.undelivered`) in the last hour; the title counts them, the detail counts them by kind; `since` is the oldest". That table lists every concern `collect_live` raises, and item 6 of the issue is about showing this in fleet health.

Files the changes edit (all worktree-relative): `crates/gridops-reconciler/src/fleet.rs`, `crates/gridops-reconciler/src/start_latency_tests.rs`, `docs/fleet-api.md`, `docs/design/fleet-health.md`. `crates/gridops-reconciler/src/start_tests.rs` only if the harness needs a small addition.

## Advisory notes

Non-blocking; none of these holds the story.

1. **Default cap of 1 slows every machine until it is raised.** On a fast machine a burst of runners now waits about 2 to 3 s per runner (the worker step, the registration call, the 0.5 s poll step) where it used to queue them back to back. The CHANGELOG Upgrading entry says so; the PR description should too, and name `maxPendingPrepares` as the knob.
2. **AC1 "through the poll API".** T tested the order at `RegistryService::poll_commands` and gave a reason for no raw HTTP test (the handler loops this call and adds no ordering). I accept that. It could be added now that the cap API exists, but only as a duplicate signal.
3. **A's plan test for the worker's `registering` read was not written.** A finding 3 asked for one, "as #179's statements are pinned". I checked the plan by hand (above) and it is indexed. If it is cheap, add a pin in `query_plan_tests.rs` during the rework, so a later change to `placement::placements` cannot make a 1 Hz read scan the table.
4. **UI.** `pendingPreparesRequest` (blank, non-integer, under 1, over 64, unchanged) has no unit test, and no U walk has happened. The server bounds the value anyway, so the risk is a poor error message, not bad data.
5. **Item 4's saving is unmeasured**, and which digest command Io's Docker supports is unverified (F's known issues). Where neither command gives a comparable digest, the prepare pulls as it does today, and the 10 s check and 3 min pull limits are what bound a prepare. The PR should not promise a saving on Io until someone measures it.
6. **A runner held by the cap still ages toward `QUEUE_TIMEOUT_MILLIS` (10 min).** On a machine whose prepares take about a minute, a burst of more than about 10 runners can see the last given up and replaced by the pool. Not lost work, and F hedged it; worth a line in the PR.
7. **#316 is not in this branch.** Whichever PR merges second reconciles the shared seams A listed (`NEXT_DELIVERY`, admission's candidate loop, `tick`'s start step now in `start_prepared`, `health_live.rs`). If #316's filtered delivery lands after this, it should use `ORDER BY c.deadline_at,c.cursor`.
8. **A flaky timing test** (`fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`) failed once under load in T-red and T-green and passes alone. It is outside this change; worth its own issue.
