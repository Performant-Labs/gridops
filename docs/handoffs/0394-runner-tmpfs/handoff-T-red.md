# Handoff-T-red: Phase 4 - In-memory /tmp for a pool's runners (#394)

**Date:** 2026-12-22
**Branch:** issue-394-runner-tmpfs
**Brief / wireframe reviewed:** docs/handoffs/0394-runner-tmpfs/brief.md; no wireframe (`uiSurface: false`)

## A precondition

N/A. At `single-review` no architecture review runs before T-red (`<release>/workflow/combined-reviewer.md`, "There is no A precondition"). The brief leaves six points "to settle in the plan", so these tests settle them. R should judge the choices below.

## The contract F builds

| Point | Settled as |
|---|---|
| Pool setting | `inMemoryTmp` on `PUT/GET /api/v1/fleet/pools/{pool_id}/profile`: an optional boolean, returned always. Left out, the pool keeps its setting (as `exclusiveLabels` does). Off for a new pool. |
| Cap | Fixed at 1024 MiB. Refused when it is over half the runner's memory limit, so the pool needs at least 2048 MiB. The save fails with `InvalidRequest` and a text containing "memory". The check is on what the save would leave, so lowering the memory of a pool that has it on is refused too. |
| Command field | `ExecutionConfiguration.in_memory_tmp_mib`, an optional integer, **omitted** when unset, so today's commands keep their bytes and hashes. `check_shape` refuses 0 and anything over half of `memory_mib` (`CommandError::Configuration`). |
| Agent capability | `CapabilityReport.in_memory_tmp`, omitted when false. The ready Docker backend sets it. |
| Protocol | Version 3 (`PROTOCOL_CURRENT == 3`): a backend report may carry `in_memory_tmp`. On a session that settled on 1 or 2 the agent leaves it out, in the first inventory **and** in every refresh (two places in `supervisor.rs`). |
| Older agent | It never declared the capability, so admission leaves the field out and still admits the runner. |
| Docker argument | One `--tmpfs /tmp:...` with exactly `rw,nosuid,nodev,exec,mode=1777,size=1024m`, anywhere before the image. Nothing else changes. |
| Storage | Free, but no migration is needed: `pool_execution_profiles.config_json` can hold it. Turning it off must leave `config_json` as it was before. |

## Tests authored

| Test | Pins | Tier |
|---|---|---|
| `crates/gridops-host-agent/tests/in_memory_tmp.rs`: `the_option_adds_one_capped_tmp_and_without_it_nothing_changes` | Off: the arguments equal a literal copy of today's, for a GitHub one-job, a GitHub persistent and a GitLab runner. On: the same list plus the one `--tmpfs`. | integration, stand-in `docker` (the arguments exist only at the CLI boundary) |
| same file: `the_docker_backend_declares_that_it_can_keep_tmp_in_memory` | The agent declares the capability | integration, stand-in |
| same file: `a_job_that_fills_tmp_gets_no_space_left_and_is_not_killed` (`#[ignore]`) | On a real daemon: mode 1777, a program runs from `/tmp`, `nosuid,nodev`, "No space left on device", `oom_kill 0`, the job keeps running | real container |
| `crates/gridops-core/tests/fleet_in_memory_tmp.rs`: `a_pools_in_memory_tmp_is_off_until_turned_on_and_can_be_turned_off` | Default off, on, kept when left out, off; the revision moves only on a change; a profile's Docker network survives; nothing left behind when off | integration, SQLite |
| same file: `an_in_memory_tmp_the_pools_memory_has_no_room_for_is_refused` | The fit rule at 2047 and 2048 MiB, and when memory is lowered; nothing is saved on a refusal | integration, SQLite |
| `crates/gridops-core/src/fleet/admission_tests.rs`: `an_in_memory_tmp_is_sent_only_to_an_agent_that_declared_it` | On + older agent: admitted without the field. On + newer agent: 1024. Off + newer agent: no field. The placement's snapshot matches the command. | integration, SQLite |
| `crates/gridops-core/tests/fleet_agent_commands.rs`: `an_in_memory_tmp_travels_in_the_configuration_and_must_fit_the_memory_limit` | The command field and its bounds | unit |
| `crates/gridops-core/tests/fleet_protocol_versions.rs`: `a_backend_report_says_it_keeps_tmp_in_memory_only_when_it_does`; `the_highest_version_both_ranges_include_is_negotiated` (changed) | An older agent's report is written back as it came; the current version is 3 | unit |
| `crates/gridops-api/tests/fleet_http/in_memory_tmp.rs`: `the_agent_declares_an_in_memory_tmp_only_to_a_server_on_protocol_3` | The real supervisor against the real API: declared on 3; left out on 2, in the first inventory and the 30 s refresh, and the session holds. Takes about 31 s because of the refresh. | integration |
| `crates/gridops-api/tests/fleet_http/inventory.rs`: `handshake_settles_on_the_highest_version_both_sides_speak` (changed) | 3 with 3, 2 with an agent from before #394, 1 with an older server | integration |
| `crates/gridops-api/tests/fleet_http/placement.rs`: `saving_a_fleet_profile_is_recorded_in_the_audit_trail` (changed) | The setting over HTTP, and `inMemoryTmp` in the audit metadata | integration |
| `tests/fleet-admin-api.test.ts` (changed) | The web client's strict schema accepts `inMemoryTmp`, and reads it as off from an older server | unit |

Test-only changes with no new behaviour:

- `fleet_http/agent.rs` used protocol 3 as "a version this agent doesn't speak"; it now uses 9.
- `registry/inventory_tests.rs` built a `CapabilityReport` literal that would stop compiling with a new field; it now goes through JSON.
- `FakeDocker` has an `in_memory_tmp` switch.

Existing tests that already guard the "off" case and must stay green: `a_github_prepare_environment_keeps_its_master_bytes`, `execution_configuration_has_exactly_its_four_fields`.

## RED confirmation

Commands (with the run's build environment, `CARGO_BUILD_JOBS=2`, `RUST_TEST_THREADS=2`):

```
cargo test -p gridops-core --lib --test fleet_in_memory_tmp --test fleet_agent_commands --test fleet_protocol_versions --no-fail-fast -- <filters>
cargo test -p gridops-host-agent --test in_memory_tmp -- --include-ignored
cargo test -p gridops-api --test fleet_http -- in_memory_tmp handshake_settles incompatible_server audit_trail
npx vitest run tests/fleet-admin-api.test.ts
```

Everything compiles. Each failure is the missing feature:

| Test | Failing output |
|---|---|
| `the_option_adds_one_capped_tmp_...` | ``unknown field `in_memory_tmp_mib` `` (reached only after the "off" arguments matched for all three runners) |
| `the_docker_backend_declares_...` | `left: Null right: true` |
| `a_job_that_fills_tmp_...` | ``unknown field `in_memory_tmp_mib` `` (no container is created) |
| `a_pools_in_memory_tmp_is_off_...` | `a new pool has it off: left: Null right: false` |
| `an_in_memory_tmp_the_pools_memory_...` | ``unknown field `inMemoryTmp` `` |
| `an_in_memory_tmp_is_sent_only_...` | ``unknown field `inMemoryTmp` `` |
| `an_in_memory_tmp_travels_...` | ``unknown field `in_memory_tmp_mib` `` |
| `a_backend_report_says_...` | ``unknown field `in_memory_tmp` `` |
| `the_highest_version_...` | `left: (2, 2) right: (2, 3)` |
| `the_agent_declares_an_in_memory_tmp_only_...` | `a backend can't declare in_memory_tmp: its capabilities don't parse` |
| `handshake_settles_...` | `left: 2 right: 3` |
| `saving_a_fleet_profile_...` | `left: 400 right: 200` |
| `fleet-admin-api.test.ts`, "reads targets, grants and pool profiles..." | `Fleet returned an invalid response.` |

"Unknown field" is the behaviour under test, not a setup error: these types refuse unknown fields, which is exactly why an older agent or server needs protecting.

**The tests can be satisfied.** I ran them against a throwaway prototype in a scratch copy (removed; none of it is in the worktree). All of them passed, including the real-container test. Three deliberate breaks (always send the field, never strip the capability, a looser fit rule) each failed the test meant to catch them. The prototype run also passed the rest of the `gridops-core` library tests. The full host-agent, API and web suites were not run.

`cargo fmt --check` is clean. `cargo clippy --all-targets` on the three crates reports only `unused_async_trait_impl`, which CI allows. The worktree has no `node_modules`, so vitest and eslint ran in the scratch copy.

## Notes for F

1. **The web client breaks without its schema change.** `profileSchema` in `src/features/fleet/admin-contracts.ts` is strict: once the server returns `inMemoryTmp`, the pool's fleet settings stop loading. Add it with `.default(false)`. No form control is asked for.
2. **What uses `/tmp` at start (brief point 4).** The start scripts write to `/tmp` after the container starts (`gridops-runner-diagnostics.log`, `gridops-forwarded-job-state`, GitLab's `mktemp -d`), so nothing is hidden, but these files now count toward the cap. The agent's mount targets I read are outside `/tmp`: `/gridops-cache`, `/gridops-playwright`, `/gridops-runner-cache`, `/etc/gridops-git-cache`, the Docker socket, and the work, runner and externals folders. The secret comes on stdin. Not checked: whether a runner image ships files in `/tmp`, which the option would hide. Say so in the docs.
3. **Rolling back with the option on.** An API from before #394 refuses a `config_json` with an unknown key (`invalid_profile`), so that pool's work would wait, and that API can't turn it off. An older agent can't read a journaled environment that has the field either. Document: turn the option off, and let those runners finish, before rolling back the API or an agent. A migration would be worse: an older API doesn't start on a database with a migration it doesn't know.
4. **A profile edited by SQL** so the cap no longer fits must not fail the whole scheduling slice. Best answered as `invalid_profile` in `candidate_compatible`. Not tested.
5. **Docs:** `docs/fleet-api.md` (the setting, protocol version 3), `docs/fleet-agent.md`, the `PUT` description in `docs/openapi/gridops-v1.json`, `CHANGELOG.md`.
6. **For the PR body:** the real-container test ran here with a throwaway container on a separate rootless daemon, never the machine's runner daemon. It is `#[ignore]`d in CI.

## Ready for F

Confirmed: RED is valid. F may implement against these tests.
