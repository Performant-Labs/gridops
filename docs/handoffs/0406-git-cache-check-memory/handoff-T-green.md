# Handoff-T-green: git-cache: check a mirror's history in memory, up to an amount set per host (#406)

**Date:** 2026-12-23
**Branch:** issue-406-git-cache-check-memory
**Issue:** #406
**Handoff-F reviewed:** `docs/handoffs/0406-git-cache-check-memory/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0406-git-cache-check-memory/handoff-T-red.md`

**Verdict: PASS.** No production code has to change.

## GREEN confirmation

With `GRIDOPS_TEST_REQUIRE_TMPFS=1`, `cargo test -p gridops-host-agent --lib --test git_cache`:

```
lib:       66 passed; 0 failed; 1 ignored
git_cache: 79 passed; 0 failed
the run left no entries in its temporary directory
```

F's numbers (58 unit, 78 Git cache) were reproduced before I added tests. The difference is the 9 tests below. No
`SKIPPED` line: every tmpfs test ran on a real tmpfs, and no directory of the cache or the tests was left in `/dev/shm`.

## Test changes in this phase

No test of F's "look wrong"; none was repaired. The Phase 4 stand-in trait `CheckMemory` is removed, so the tests now
call `Config`'s own methods. The 67 tests from before #406 are unchanged: the only edited lines from before are one
import, the recording `git` script and `Fixture::restart`.

| Test | Where | Pins |
|---|---|---|
| `a_check_whose_copy_cannot_be_written_in_memory_runs_again_on_disk` | `tests/git_cache.rs` | Memory running out with room left of the amount. Real `git index-pack`, its write refused part way by a file size limit: the check runs on disk, nothing is rebuilt. Test 4 covers only the byte limit. |
| `by_default_each_copy_gets_a_new_private_directory_in_dev_shm` | `memory.rs` | The default directory, a new 0700 directory per copy, removed on drop. |
| `a_copy_larger_than_what_the_tmpfs_has_free_is_refused` | `memory.rs` | The tmpfs's own free space. |
| `the_machines_available_memory_can_be_read` | `memory.rs` | The real reading; every other test injects it. |
| `the_tightest_memory_limit_on_or_above_the_agent_is_what_is_left` | `memory.rs` | Limits on the unit and on slices above it, with file cache not counted. |
| `a_memory_limit_that_cannot_be_read_leaves_no_answer` | `memory.rs` | Unknown use, and cgroup v1, give the disk. |
| `the_start_up_sweep_keeps_the_copies_of_a_cache_with_another_root` | `memory.rs` | An agent removes only its own leftovers. |
| `a_pack_is_passed_on_only_while_it_and_its_index_entries_fit` | `memory.rs` | The byte limit, index entries included, both entry sizes. |
| `memory_for_checks_is_off_unless_the_setting_is_a_whole_number_of_mb` | `mod.rs` | The setting's parsing: unset, blank, 0, not a number, overflow. |

The additions to `memory.rs` and `mod.rs` are test modules only; no production line changed.

**The tests fail when the behaviour is removed.** Five faults were put into the production code one at a time and then
restored:

| Fault | What failed |
|---|---|
| Only a hit byte limit is retried on disk | the new write-failure test (`[Memory]`, no second check) |
| The sweep removes every cache's copies | the sweep test |
| Index entries are not counted | the pack test |
| No margin of available memory | test 5 |
| Only the agent's own cgroup is read | the tightest-limit test |

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| Workspace tests under `scripts/check-temp-leaks.sh`, run in parts (below) | PASS |
| Doc tests of `gridops-core` and `gridops-host-agent` | PASS (there are none) |
| Server start and API smoke with the agent binary | Not run: no HTTP API changed, and the agent needs a server. The tests start the real cache; the `main.rs` wiring of the setting was checked by reading. |
| Web tests and Playwright | Not run: no web file changed. |

**The workspace run.** `cargo test --workspace --locked` stopped in `gridops-manager`, which this change does not touch:
103 passed, 14 failed, every one with `path must be shorter than SUN_LEN`. The run's `TMPDIR`, with the leak check's
directory under it, is too long for a Unix socket path. Everything before that crate passed, the host agent included.
The crates it had not reached were then run with a short `TMPDIR`: `gridops-manager` 117, `gridops-reconciler` 195 and
`gridops-tart-agent` 54 passed, nothing left behind.

## Tier 2 results

| Check | Result |
|---|---|
| Coverage of the acceptance criteria | PASS |
| Test quality: one behaviour each, cheapest tier, no duplicate | PASS |
| Types: no `unsafe`, no `unwrap` added | PASS |
| Error paths: no room, write failure, unreadable memory, wrong file system, cancellation | PASS |
| Data integrity: running out of memory never marks a mirror broken; a named missing object still does | PASS |
| Security: random name, 0700, create fails if the name exists, tmpfs proven first; the agent mounts nothing from `/dev/shm` into a container and passes no `--ipc` | PASS |
| `docs/fleet-agent.md` against the code: place, amount, unit, runner budget, fallback, cgroup limits, turning it off | PASS |
| Migration safety | N/A |

## Acceptance criteria status

| Criterion | Status |
|---|---|
| The choice between the approaches is written down with its reason | PASS: issue comment 1, restated in `handoff-F.md`. The PR body should link the comment. |
| Existing tests of the check pass unchanged; an incomplete pack from a whole mirror still fails | PASS: the 67 earlier tests; test 2. |
| Tests for memory short, cap exceeded, room running out part way, leftovers | PASS: tests 5, 3, 4 and 7, and the write-failure test. |
| The check never uses more than the set amount, all checks together; the docs take it out of the runner budget | PASS: tests 4 and 6; the settings row and "Check mirrors in memory". |
| `docs/fleet-agent.md` says where the copy goes, the cap, and how to turn it off | PASS: test 11 for the row; the rest read. |
| Disk writes per check on a CI host, before and after | NOT DONE: needs an installation. The PR says `Refs #406`. |

Required tests 1 to 8 of the brief are Phase 4's tests 1 to 8, all passing.

## Blocking issues

None. No UI surface, so U is N/A.

## Advisory notes

- The start-up sweep runs when the Git cache starts. With the whole cache turned off after an agent was killed, a copy
  stays in memory until a reboot. The docs' "whatever the setting is then" is about the amount.
- A check in memory that fails for a reason other than room (no missing object named, or the 30-minute timeout) costs a
  second check on disk, so such a mirror is found broken later than before.
- The tmpfs's free space is compared per check, not held across checks. The worst case is a failed write and a check on
  disk, which the new test covers.
- When a check is cancelled, removing its copy blocks a runtime thread for the removal.
- For the operator, outside this change: the `gridops-manager` socket tests fail under a long `TMPDIR`.
- Builds used the pipeline's build environment, which sets the run's own cargo target directory, although the brief
  says never to set `CARGO_TARGET_DIR`. Jobs and test threads stayed at 2.
