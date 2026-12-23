# Handoff-T-green: Phase 7 - In-memory /tmp for a pool's runners (#394)

**Date:** 2026-12-22
**Branch:** issue-394-runner-tmpfs
**Issue:** #394
**Handoff-F reviewed:** docs/handoffs/0394-runner-tmpfs/handoff-F.md
**Handoff-T-red:** docs/handoffs/0394-runner-tmpfs/handoff-T-red.md

## Verdict

**PASS.** The suite is green, there is no blocking issue, and F has nothing to change. No UI surface, so U is N/A.

## Test changes in this phase

F reported no wrong test. It reported two behaviors with no test, and I added one for each.

| Change | Pins |
|---|---|
| `crates/gridops-core/src/fleet/admission_tests.rs`: `an_in_memory_tmp_with_no_room_left_waits_instead_of_failing_the_slice` (new) | A profile changed by SQL so the cap no longer fits waits with `invalid_profile`; the scheduling slice does not error |
| `crates/gridops-api/tests/fleet_http/in_memory_tmp.rs`: `a_save_with_no_room_for_an_in_memory_tmp_is_refused_naming_it` (new) | Lowering the memory of a pool that has it on, without sending the option, is a 400 naming `inMemoryTmp` |
| `crates/gridops-api/tests/fleet_http/compat.rs` (changed, `#[ignore]`) | The agent rollout gate now reports a stand-in Docker backend with the capability. Before, it reported no backend and could not catch a refused one |

## GREEN confirmation

All commands used the run's build environment with `CARGO_BUILD_JOBS=2` and `RUST_TEST_THREADS=2`.

```
sh scripts/check-temp-leaks.sh cargo test --workspace --locked --no-fail-fast
  -> 1718 passed, 14 failed, 12 ignored; no entries left in the temporary directory
sh scripts/check-temp-leaks.sh cargo test --locked -p gridops-manager     (short TMPDIR)
  -> 117 passed, 0 failed
```

The 14 failures are all in `gridops-manager` with `path must be shorter than SUN_LEN`: this session's temporary
directory path is too long for a Unix socket. The crate is unchanged from the base commit, and it passes in full with a
short temporary directory.

**The tests depend on the behavior.** Besides the RED in Phase 4, I broke the production code in five places at once,
each covered by a different test, and each test failed for its own reason. The files were then restored.

| Break | Failure |
|---|---|
| Admission's fit guard removed | `fleet admission invariant failed: invalid prepare command envelope` (the whole slice) |
| Admission sends the field without the declared capability | `left: Some(Number(1024)), right: None` |
| The API's `inMemoryTmp` field name removed | `left: Null, right: "inMemoryTmp"` |
| The inventory refresh not stripped | `left: Some(Bool(true)), right: None` |
| `--tmpfs` not passed to Docker | `expected one --tmpfs before the image` |

## Tier 1 results

| Check | Expected | Actual | Result |
|---|---|---|---|
| `cargo fmt --all -- --check` | clean | exit 0 | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | clean | exit 0 | PASS |
| Workspace tests (above) | all pass | all pass, the manager crate on the short-path run | PASS |
| `cargo test --locked -p gridops-host-agent --test in_memory_tmp -- --ignored` (real container) | pass | 1 passed; no test container left | PASS |
| Server starts, API smoke | pass | the `fleet_http` tests run the API binary | PASS |
| `npm ci`, `npm run build`, `npm run lint` | exit 0 | exit 0 | PASS |
| `npm test` | all pass | 776 passed, 77 files | PASS |
| `npm run validate:openapi` | valid | valid (72 warnings) | PASS |
| `npm run test:a11y` (Playwright) | all pass | 243 passed | PASS |
| `sh scripts/agent-compat-gate.sh --api-commit 872975e` | agent holds its session | 1 passed | PASS |
| The same gate with stripping removed (temporary) | old API refuses | `fleet request refused`, status 400, repeatedly | as expected |

The web job ran in a temporary copy of the tree, removed afterwards, because the worktree has no `node_modules`.

**Difference from F's results:** F had one vitest failure (`tests/platform-registry.test.ts`). It came from F's copy
leaving out `docs/handoffs`; with the folder present, all 776 pass. F did not run the compat gate; it is run above.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage of each criterion | table below | PASS |
| Test quality | each test names one behavior; none duplicates another; the new HTTP and admission tests cover paths no other test reaches | PASS |
| Type safety | clippy and `tsc --noEmit`; no cast added in the diff | PASS |
| Error handling | refusal at save, at command check and at admission, each tested | PASS |
| Data integrity | the kept value and fit check are read in the save's write transaction (read from the diff, no concurrency test) | PASS |
| API contract | request optional, response always present, older server reads as off in the web client; `docs/fleet-api.md` matches | PASS |
| Security | the option is a boolean, the size is a server constant; the save's admin check is unchanged; `nosuid,nodev` set | PASS |
| Migration safety | no migration; turning it off leaves `config_json` as before (tested) | PASS |
| `/tmp` use at container start | read `docker.rs`: the mount targets seen are outside `/tmp`, and no Bitbucket path goes through this Docker runtime | PASS |

## Acceptance criteria status

| Criterion | Status | Backed by |
|---|---|---|
| A pool can turn on a 1 GB in-memory `/tmp`; off by default | PASS | `a_pools_in_memory_tmp_is_off_until_turned_on_and_can_be_turned_off`, `saving_a_fleet_profile_is_recorded_in_the_audit_trail` |
| Option off: arguments identical to today's | PASS | `the_option_adds_one_capped_tmp_and_without_it_nothing_changes` |
| Option on: the `--tmpfs`, refused when the cap does not fit | PASS | the test above, `an_in_memory_tmp_the_pools_memory_has_no_room_for_is_refused`, `an_in_memory_tmp_travels_in_the_configuration_and_must_fit_the_memory_limit`, the two new tests |
| Mixed fleet keeps working | PASS | `an_in_memory_tmp_is_sent_only_to_an_agent_that_declared_it` (older agent), `the_agent_declares_an_in_memory_tmp_only_to_a_server_on_protocol_3` and the compat gate (older control plane) |
| A full `/tmp` gives ENOSPC, not an OOM kill | PASS | `a_job_that_fills_tmp_gets_no_space_left_and_is_not_killed`, run on a real daemon |
| The PR body describes the trial and how to turn it off | Not checked | the PR does not exist yet |

## Blocking issues

None.

## Advisory notes

- **For the PR body:** the real-container test ran on this machine with a throwaway container on the interactive
  rootless daemon, not a runner daemon. It is `#[ignore]`d in CI. It proves ENOSPC for a job that only fills `/tmp`; a job
  whose processes and `/tmp` together exceed the limit can still be killed for memory.
- **Before an agent rollout**, run the compat gate against the deployed commit as `docs/releasing.md` says. The run here
  used the base of this branch.
- **The web form does not name the setting.** If a pool has it on (set over the API) and someone lowers its memory
  below 2048 MiB in the form, the save is refused, and `fleetErrorMessage` shows the error's message without reading
  `details.field`.
- **API rollback, read from code and not run:** every upgraded Docker agent stores `in_memory_tmp` in its backend's
  capabilities, whether or not any pool uses the option. An older API cannot parse that stored report, so it should hold
  work for the machine as `capability_unverified` until the agent reconnects on the older protocol and reports again.
- **The half-of-memory fit rule** was my choice in Phase 4; the brief gives no number. A 4 GB pool passes it.
