# Handoff-T-red: Phase 4 - git-cache: check a mirror's history in memory, up to an amount set per host (#406)

**Date:** 2026-12-23
**Branch:** issue-406-git-cache-check-memory
**Brief / wireframe reviewed:** `docs/handoffs/0406-git-cache-check-memory/brief.md`. No wireframe: no UI surface.

## A precondition

There is no `handoff-A.md` or plan in the run's directory (rigor single-review). The tests are written from the brief
alone, so the "points to settle in the plan" are still F's to settle and write down. The tests fix only the names below.

## The names the tests need

Public methods on `git_cache::Config`:

| Method | Meaning |
|---|---|
| `with_check_memory(u64)` | Bytes all checks together may hold in memory. 0, the default, is off. |
| `with_check_memory_dir(PathBuf)` | For tests: the directory copies go under, in place of the agent's own. It may hold files that are not the cache's. |
| `with_available_memory(impl Fn() -> Option<u64> + Send + Sync + 'static)` | For tests: reads the available memory in bytes, in place of `MemAvailable`. `None`: could not be read. |
| `with_check_memory_estimate(u64)` | For tests: what every check takes its copy to need, in place of the estimate from the mirror. |

The setting is `GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB`, default 0. The brief left the name open; MB because the amount
comes out of a memory budget and one copy is about 510 MB.

The test file has a trait, `CheckMemory`, whose methods do nothing, so the file compiles today and the tests fail on what
they assert. Once `Config` has its own methods, Rust calls those. T removes the trait at Phase 6; F leaves it.

## Tests authored

All in `crates/gridops-host-agent/tests/git_cache.rs`. All but the last are integration tests with real `git` writing to a
real tmpfs, as the brief requires. Where a check put its copy is read from the `git index-pack` calls the cache made.

| # | Test | Pins |
|---|---|---|
| 1 | `a_whole_mirror_is_checked_in_memory_with_nothing_beside_it` | Required test 1. Also: the copy sits behind a 0700 directory, the job is served, the memory is freed. |
| 2 | `an_incomplete_pack_from_a_whole_mirror_fails_the_check_in_memory` | Required test 2. Real `pack-objects` succeeds but leaves out history the mirror holds, once. A second try on disk would pass, so it is not allowed. |
| 3 | `a_mirror_larger_than_the_amount_is_checked_on_disk` | Required test 3: on disk with no try in memory, while a small mirror uses memory. |
| 4 | `a_check_that_runs_out_of_memory_part_way_runs_again_on_disk` | Required test 4. Also: never over the amount, and the memory is freed before the disk check starts. |
| 5 | `a_machine_short_of_available_memory_checks_on_disk` | Required test 5: 0.5 MiB more than the copy is too little (a margin exists); an unreadable value means disk; with plenty, memory. |
| 6 | `two_checks_at_once_never_hold_more_memory_than_the_amount` | Required test 6: one in memory, one on disk, neither waiting for the other. |
| 7 | `a_copy_a_killed_agent_left_in_memory_is_removed_at_start` | Required test 7. The leftover is a real check's copy. Another program's file in the directory survives. |
| 8 | `without_an_amount_the_check_runs_on_disk_as_before` | Required test 8, for 0 and for unset. The 67 existing tests run with nothing set and cover the rest. |
| 9 | `a_check_cancelled_part_way_leaves_nothing_in_memory` | The memory is freed when the check's future is dropped. |
| 10 | `a_directory_that_is_not_on_a_memory_file_system_is_not_used` | The directory is proven to be a memory file system before use. |
| 11 | `the_check_memory_setting_is_documented_with_its_default` | The settings table in `docs/fleet-agent.md` has the row, with `default 0`. |

Tests 3, 5, 8 and 10 expect the disk, which is today's behaviour, so each also checks that the same setup uses memory
when it should. Without that they would pass before the feature exists.

**No tmpfs:** the test prints `SKIPPED <test>: ...` past the harness's capture. With `GRIDOPS_TEST_REQUIRE_TMPFS` set it
fails instead; `.github/workflows/ci.yml` now sets it on the Rust test step. Both paths were tried.

**Harness changes:** the recording `git` can cut one pack (test 2), and `Fixture::restart` calls a new `restart_with`. No
existing test was edited.

## RED confirmation

`cargo test -p gridops-host-agent --test git_cache`: `test result: FAILED. 67 passed; 11 failed`. The 67 are every test
that was there before. Each failure is the missing behaviour:

1. `a check with 8 MiB of memory set has its copy beside the mirror ([".../acme/.verifying-<id>"]), not in memory ([])`
2. `the failed check and the rebuilt mirror's put their copies: [Disk, Disk]`
3. `with 1 MiB of memory set, a mirror of a few KiB was checked in [Disk] and one of 3 MiB in [Disk]`
4. `a check whose copy outgrows its memory did not begin in memory and run again on disk: [Disk]`
5. `with Some(68719476736) bytes available, a check of a 2 MiB mirror put its copy in [Disk], not Memory`
6. `two checks at once, with memory for one, put their copies: [Disk, Disk]`
7. `the check has no copy in memory, so a killed agent would leave none`
8. `with an amount set, a check put its copy in [Disk]`
9. `the check has no copy in memory, so there is nothing to free`
10. `with a directory on a tmpfs, a check put its copy in [Disk]`
11. `docs/fleet-agent.md's settings table has no row for GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB with "default 0": None`

**The tests can pass.** A throwaway prototype in scratch (now deleted, not a proposed design) passed all 11, and the 29
existing tests run with them. Five faults were then put into it, one at a time, and each failed its test: retrying every
failure on disk (2), never retrying (4), freeing the memory late (4), no shared total (6), no margin (5).

`cargo fmt --all --check` is clean, and clippy with CI's flags is clean for this crate and its tests.

## What F should know

- **Bound the bytes before they are written.** Tests 4 and 6 sample the memory every millisecond, in whole pages, and
  count everything in the scratch repository: pack, index and `git init`'s files. An outside watch that polls the size
  can overshoot. The pack already passes through the agent, and its header gives the object count, which bounds the index.
- **No fixed minimum in the estimate.** The tests use amounts of 1 to 8 MiB. Test 6 needs a 2 MiB mirror to reserve at
  most 3.5 MiB.
- **The margin must exceed 0.5 MiB** and applies to the available memory, not to the amount.
- **Test 9 drops the runtime**, so cleanup has to happen in a synchronous `Drop`, not in a spawned task.
- **Leftovers when the amount is turned off after a crash:** nothing pins this. If the start-up sweep runs only while an
  amount is set, such a copy could stay in memory until a reboot.

## Left for Phase 6 (no test here, on purpose)

- The setting's parsing (unset, blank, 0, not a number, overflow) and its wiring in `main.rs`: the function's name is F's.
- Reading the real `MemAvailable`: every test injects it, so a busy machine cannot fail them. T adds a unit test of the parser.
- The default directory: private, made fresh, and under no path mounted into a runner or job container.
- The systemd unit, an agent `MemoryMax=`, and the docs' text on the runner budget and the fallback: checked by reading.
- The check's 30-minute timeout, which no test can set. It should share the cleanup path test 9 covers.
- Disk writes per check on a CI host: only measurable after installing.

## Ready for F

RED is valid. F may implement against these tests.
