# Handoff-T-red: Phase 4 - Clean an uncertain placement whose start was never confirmed, by placement (#331)

**Date:** 2026-12-11
**Branch:** fix/331-cleanup-by-placement (base 4fd6f4b)
**Brief / wireframe reviewed:**
- docs/handoffs/0331-cleanup-by-placement/brief.md
- docs/handoffs/0331-cleanup-by-placement/handoff-A.md (rulings 1 to 4, findings 5 to 7)
- No wireframe: there is no new screen.

## A precondition

Confirmed: A returned PASS on the plan (Phase 3, commit 4fd6f4b).

## Contract choices T pinned where the brief and A leave a name open

F implements against these. If F needs a different name or seam, tell O, and T will change the tests. Don't change them yourself.

1. **Wire form `{"kind":"cleanup_placement"}`** (ruling 1). It is placement-scoped, `database_kind()` is `"cleanup"`, and it has no fields. The tests build it from JSON (`serde_json::from_value`), not as `AgentOperation::CleanupPlacement`. That keeps every test binary compiling on today's code. In Phase 6 the variant can be named directly if that reads better.
2. **Handshake field `cleans_by_placement`** (ruling 3: the same serde attributes as `results_flushed`, omitted when false). The tests set it through the wire form, so the builder's name is not pinned.
3. **Column `fleet_hosts.cleans_by_placement INTEGER NOT NULL DEFAULT 0`**, added as the last column (migration `0057_`). The reconciler and admission tests set it with SQL. `fleet_schema.rs` expects it at the end of the `fleet_hosts` column lists, in exactly that definition.
4. **The agent's lookup is `RuntimeHelper::interrupted_start`** (ruling 4). The test fakes (`Recorder` in `dispatch.rs`, `FakeDocker` in `fleet_http/placement.rs`) implement only that method. Add no second trait method for the lookup. Docker's shorter wait can be decided inside `DockerRuntime`, for example from the request's operation. The test pins the time, not the seam.
5. **Docker answers within 30 s** when Docker can't be reached. That is about half the cleanup's 55 s deadline (finding 4).
6. **`Cleaned` with no runtime object** leaves out `local_identity` and both claims' `resource` (ruling 2). It does not write `null`.
7. **The refusal reason is not named.** `issue_command` must answer `IssuedCommand::Refused(_)` and count the refusal. The variant's name is F's choice.

## Tests authored

| # | Test | Pins (brief AC / A ruling) | Tier, and why |
|---|---|---|---|
| 1 | `gridops-core tests/fleet_agent_commands.rs::a_cleanup_by_placement_names_no_resource_and_is_stored_as_a_cleanup` | **Ruling 1** (the contract):<ul><li>exact wire form;</li><li>placement scope only;</li><li>stored as `"cleanup"`;</li><li>a confirmed start's `cleanup` keeps its wire form byte for byte, so its hash is unchanged.</li></ul> | unit, protocol. This is the cheapest tier for a serde contract. |
| 2 | `gridops-core tests/fleet_agent_outcomes.rs::a_cleanup_by_placement_is_cleaned_with_its_object_or_with_none_never_a_mixed_one` | **Ruling 2, AC2/AC3 evidence.** For a cleanup by placement:<ul><li>`Cleaned` validates with one object in all three places, or with none;</li><li>it is refused when the three mix "an object" and "none", or name two different objects;</li><li>the form with no object round-trips with the keys left out.</li></ul>A confirmed start's cleanup still refuses `Cleaned` with no object. A `Cleaned` that names an object keeps its exact serialization. | unit, protocol (`evidence_matches`). Both the agent and the server run it. |
| 3 | `gridops-core admission_tests::a_cleanup_by_placement_is_issued_only_to_an_agent_that_declared_it` | **AC6, ruling 3, ruling 1's stale-epoch exemption.**<ul><li>If the host has not declared the capability, `issue_command` answers `Refused(_)`, inserts nothing and adds 1 to `refused_command_count`.</li><li>Once declared, it inserts a `cleanup` row whose operation is `{"kind":"cleanup_placement"}`.</li><li>After the host's epoch is bumped, the command is still issued to the placement on the old epoch.</li></ul> | unit/service over the real schema. The gate must sit inside `issue_command`'s transaction, and only this tier calls it directly. |
| 4 | `gridops-core inventory_tests::each_session_records_whether_its_agent_cleans_by_placement` | **AC6, ruling 3.** A handshake that declares the field sets the column to 1. A new session from an agent without it (an older agent) sets the column back to 0. The older agent's wire form has no such key, and its inventory and heartbeat are still accepted. | unit/service (registry handshake). This is where the per-session write happens. |
| 5 | `gridops-reconciler fleet_finish_tests::uncertain::an_unconfirmed_start_is_cleaned_by_placement_where_the_agent_can` | **AC1 to AC3 (server half), AC6, design 5.** The placement is prepared, its start was issued and never answered, and it is uncertain.<ul><li>Without the capability, `finish` issues nothing, logs no WARN for the placement and counts nothing.</li><li>With the capability, it issues one cleanup whose operation is `{"kind":"cleanup_placement"}`.</li><li>A `Cleaned` answer with no object (`record_command_result`) leaves the placement `cleaned` and its allocations `released`.</li><li>A new runner is then placed.</li></ul> | reconciler with log capture. Only this tier sees `finish`'s pre-check and logs. |
| 6 | `…::a_confirmed_start_is_still_cleaned_by_its_runtime_object` | **Out of scope, kept (guard).** On a host that has the capability, a running placement that goes uncertain is still cleaned with `{"kind":"cleanup","expected_resource":…}`. | reconciler. This is a guard. It fails today only because the column is missing (it is a setup step), and it passes on the stub (see below). |
| 7 | `gridops-host-agent tests/dispatch.rs::a_cleanup_by_placement_cleans_the_runner_bound_to_the_placement_or_the_one_found` | **AC1, design 2.**<ul><li>A runner the journal binds is cleaned with no lookup.</li><li>With no runner bound, the agent looks one up, binds it (`journal.local_identity`), cleans it (the helper is sent `Cleanup{found}`) and answers `Cleaned{found}`.</li><li>The lookup is told `rebooted=false`, because no start was received.</li></ul> | integration: dispatcher + journal + recording helper. This is the cheapest tier for the agent's resolution. |
| 8 | `…::a_cleanup_by_placement_answers_absence_when_nothing_of_the_placement_exists` | **AC2, AC3.**<ul><li>Lookup `Nothing`: `Cleaned` with no object, and the runtime gets no cleanup call.</li><li>No environment journaled: `Cleaned` with no object, no helper call and no lookup.</li></ul> | same |
| 9 | `…::a_cleanup_by_placement_looks_again_rather_than_trust_an_earlier_unknown` | **AC4, ruling 4.** The interrupted start was received in an earlier boot, and its recovery journaled `unknown`. The cleanup looks up again and uses the answer it gets now. The lookups are told `[true, true]`: `rebooted` comes from the boot in which the start was received. | same |
| 10 | `…::a_cleanup_by_placement_claims_nothing_it_cannot_prove` | **AC5, design 3.**<ul><li>Lookup unknown: `Uncertain{LocalStateUnknown}`, nothing bound, nothing cleaned.</li><li>A failed helper cleanup: its `Failed` is passed on, not `Cleaned`.</li></ul> | same |
| 11 | `…::a_docker_cleanup_by_placement_finds_the_runner_by_its_environment_and_answers_soon` | **Design 6 (Docker), finding 4.** Real `DockerRuntime` with a stand-in `docker` CLI.<ul><li>Docker asked about `gridops-<environment>`.</li><li>`gone`: `Cleaned` with no object.</li><li>`unreachable`: `Uncertain{LocalStateUnknown}`.</li></ul>Both answer in under 30 s. Today's lookup waits 20 × 3 s, which would fail the time check. | integration with the real Docker runtime. The wait can only be seen there. It uses the PATH re-run pattern of `docker_runtime.rs`. |
| 12 | `gridops-api fleet_http::uncertain::an_unconfirmed_start_is_cleaned_by_placement_and_the_machine_works_again` | **AC1 + AC4, end to end.**<ul><li>Setup: the real agent is aborted part way through a start. When it restarts, its recovery's lookup is unknown, so the placement is `uncertain` with no `RunnerStarted`.</li><li>When Docker answers again, the cleanup by placement is delivered.</li><li>The agent looks a second time (`lookups == 2`), FakeDocker runs one cleanup, and the result is `succeeded`.</li><li>The placement is `cleaned`, with absence proven and allocations released.</li><li>`machine_ready` is true again, and a new runner is prepared.</li></ul>`issue` succeeds only if the real agent's handshake declared the capability and the server stored it. | e2e (API binary + real host agent). Only this tier shows the supervisor setting the flag and the delivery path. |
| 13 | `…::a_cleanup_by_placement_the_runtime_cannot_answer_settles_nothing` | **AC5, end to end.** The same setup, but the runtime still can't tell. The cleanup is answered without `Cleaned` (lookups == 2, no cleanup run). `assert_unsettled` holds (still uncertain, no proof, capacity held, still queued), and fleet health's `uncertain:<host>` names the placement. | e2e: the "stays visible" part is only observable through `/health`. |

**Schema test (`fleet_schema.rs`).** The three `fleet_hosts` lists now expect `cleans_by_placement`. These are the `ADDED_BY_0050`-style definition, `FLEET_ADDED_COLUMNS`, and the 0048 rebuild's list (A finding 7). Because of this, `gitlab_upgrade_from_0046_keeps_the_fleet_graph_and_every_reference` and `the_0048_rebuild_keeps_every_target_and_reference` fail until the migration exists.

**Fixtures made type-agnostic (test-owned; this changes no behaviour).** Ruling 2 makes `Cleaned.local_identity` and the claims' `resource` optional, and that would break every test that builds them with struct literals. T rebuilt these through the wire form, so they compile on today's types and on F's:
- `fleet_agent_outcomes.rs`: `claim`, `exclusion` and the new `cleaned` helper, at three sites;
- `gitlab_lifecycle_tests.rs`: `Fleet::cleaned`;
- `fleet_http/placement.rs`: `FakeDocker`'s cleanup.

**F needs no test edit for ruling 2.**

**Other support changes (test-owned files only; no production file is changed):**
- `FakeDocker`: adds `runner_left: Mutex<Option<StartRemains>>`, which is unknown when unset (the trait default, so every existing test keeps its behaviour), a `lookups` counter, and an `interrupted_start` impl.
- `dispatch.rs`'s `Recorder` answers `Cleanup` with `Cleaned`, or with `cleanup_failure` when that is set. It also gains the Harness helpers `prepared`, `bound`, `cleanups`, `lookups` and `received_before_a_reboot`.
- `gitlab_lifecycle_tests.rs`: `Fleet::command`, `Fleet::answer` and `Fleet::registered` are now `pub(crate)`. This is a visibility change only.

**Not duplicated:**
- AC2's server-side settlement with no object is shown by #5, and the agent side by #8. There is no third e2e for it.
- AC7 (docs, finding 6's seven places) and AC8 (fmt, clippy, workspace tests) are checked in Phase 6.

## RED confirmation

**Commands.** Each was run under the build env and the process guard, on 4fd6f4b plus these test files:
- `cargo fmt --all -- --check`: clean.
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`: exit 0. **Every test binary compiles.**
- `cargo test -p gridops-core --locked --test fleet_agent_commands`: 9 passed, 1 failed (#1).
- `cargo test -p gridops-core --locked --test fleet_agent_outcomes`: 8 passed, 1 failed (#2).
- `cargo test -p gridops-core --locked --test fleet_schema`: 15 passed, 2 failed (the column lists).
- `cargo test -p gridops-core --locked --lib`: 445 passed, 3 failed. The failures are #3, #4 and `classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`, a timing check that ran under the load of the parallel builds. Run alone, that check passes (1 passed), the same flake #316 recorded.
- `cargo test -p gridops-reconciler --locked`: 180 passed, 2 failed (#5, #6).
- `cargo test -p gridops-host-agent --locked --no-fail-fast`: dispatch has 8 passed and 5 failed (#7 to #11). Every other binary passes: lib 37, docker_gitlab 11, docker_pull 4, docker_runtime 4, git_cache 37, package_cache 17, playwright_cache 11, runner_cache 17, version 1.
- `cargo test -p gridops-api --locked --test fleet_http`: 168 passed, 2 failed (#12, #13). Every #316 `uncertain::` test and every `placement::` test passes with the extended `FakeDocker`.

**Failure output on today's code:**

```
#1 #2 #3 #7-#13  Error: unknown variant `cleanup_placement`, expected one of `prepare_environment`, `start_runner`,
                 `inspect_host`, `drain_host`, `inspect`, `drain`, `stop`, `cleanup`, `upgrade_agent`, ...
#4   Error: unknown field `cleans_by_placement`, expected one of `request_id`, ..., `results_flushed`
#5   Error: no such column: cleans_by_placement   (after its "older agent: nothing issued, logged or counted" half passed)
#6   Error: no such column: cleans_by_placement   (guard; setup)
schema  fleet_schema.rs:466  left: [("max_pending_prepares", "INTEGER"), ("refused_command_count", "INTEGER")]
                             right: [..., ("cleans_by_placement", "INTEGER")]
```

#12 and #13 get through their whole `unconfirmed_start` setup on today's code before they fail: the abort part way through the start, the restarted agent's unknown recovery, the placement going `uncertain`, `lookups == 1` and no `RunnerStarted` evidence. They then fail at the first use of the new command.

**Behavioural RED (stub copy, under `/tmp`, since removed).** Failing to parse the new form only shows that the contract is missing. To show that each test fails on its behaviour, T ran the same tests on a scratch copy (`rsync` of the tree). That copy differs only in having the **interface** and no behaviour:
- the `CleanupPlacement` variant (database kind `"cleanup"`, plus the two `activity.rs` arms it forces);
- the `HandshakeRequest.cleans_by_placement` field, never stored;
- migration `0057` adding the column, never written.

Results:

```
#1, schema lists        pass (they pin exactly that interface: the contract is the behaviour)
#2   fleet_agent_outcomes.rs:885  left: Err(Evidence)  right: Ok(())        (no evidence arm for the new form)
#3   admission_tests.rs:3932  an older agent is never sent a cleanup by placement: Issued(CommandId(..))
#4   inventory_tests.rs:520   the newer agent cleans by placement            (the column is not written)
#5   fleet_finish_tests.rs:412  left: 0  right: 1                            (finish issues no cleanup by placement)
#6   pass (guard)
#7 #8 #9  Error: not cleaned: Failed { code: Unsupported, retryable: false, diagnostic: None }
#10  dispatch.rs:903  left: Failed { code: Unsupported, .. }  right: Uncertain { code: LocalStateUnknown, .. }
#11  Error: not cleaned: Failed { code: Unsupported, .. }                    ("gone" case)
#12  Error: timed out waiting for the cleaned placement
#13  uncertain.rs:741  the cleanup looked for the runner again  left: 1  right: 2
```

**Checking that the tests can pass.** These steps were also run on the scratch copy only.
- **Tests #3 and #4.** T added a minimal gate in `issue_command` and the per-session column write in the handshake. Both then pass, which shows the later steps work: the epoch bump (no enrollment-lineage trigger fires), a new session on the same boot, and the older agent's inventory and heartbeat.
- **The stale-epoch exemption is pinned.** T then took `CleanupPlacement` out of that exemption. #3 fails with `a cleanup by placement reaches a placement on an earlier epoch: Refused(StaleEpoch)`.
- **Test #5.** T added a `finish` branch (uncertain, no `RunnerStarted`, capability set → `CleanupPlacement`) and an evidence arm. For the probe only, the answer carried an object, because the stub's `Cleaned` still requires one. #5 then passes through `released` and the new runner being placed in under 3 passes. #6 still passes, so it holds against that branch.
- **Tests #12 and #13** need the agent side and were not probed past their setup. The setup is proven above, and their later assertions follow #316's proven `uncertain::` pattern.

## Ready for F

RED is valid. F may implement against these tests.

Notes for F:
- Today's code compiles every test. Once ruling 2 makes the identity optional, the three type-agnostic fixtures keep compiling. No test needs editing for ruling 2.
- Contract choices 1 to 7 above are what the tests read. For a different name or seam (in particular a different lookup method than `interrupted_start`), ask O, and T will change the fakes.
- **#11 (Docker).** Reusing `interrupted_start` unchanged takes 60 s and fails the time check. That is finding 4.
- **#9 (rebooted).** The lookups are told `[true, true]`. The start's recovery and the cleanup must both report `rebooted` from the boot in which the start was received.
- **#5 (`finish`).** `finish` must pre-check the capability silently. A refusal from `issue_command` would log a WARN and add to the count, and #5 forbids both for an older agent.
- **#12 (supervisor).** The supervisor must declare `cleans_by_placement` in its handshake, or `issue` finds no cleanup row and #12 fails.
- AC7 (the docs) and finding 6's seven places of user-facing text have no automated test. Phase 6 checks them by review.
