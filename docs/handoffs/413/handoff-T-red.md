# Handoff-T-red: Phase 4 - Git cache gc only when due and quiet (#413), a work folder's memory peak (#418)

**Date:** 2026-12-23
**Branch:** issue-413-gc-and-peak-use
**Brief / wireframe reviewed:** `docs/handoffs/413-brief.md`. No wireframe: no UI surface.

## A precondition

N/A: at `single-review` no architecture review runs before T-red. The tests are written from the brief alone.

## The names the tests need

A test module cannot compile against items that do not exist, so each test file has a `scaffold` module with do-nothing
stand-ins. The test macros glob-import the real module, so **F's items win as soon as they exist**. F leaves the scaffolds
alone; T removes them at Phase 6. Until then an `unused` allowance on them is expected.

**Part A, `src/activity.rs`** (`pub(crate)`):

| Item | Meaning |
|---|---|
| `Starts` (`Default`) | The record of starts. |
| `Starts::begin(&self)` | A guard: a prepare or start is under way until it drops, and the drop records the time. |
| `Starts::happened(&self)` | A start-like event now (a job picked up, a job's fetch). |
| `Starts::quiet(&self, window: Duration) -> bool` | Nothing under way, and nothing ended or happened within `window`. With a zero window: nothing under way. |
| `starts()` | The process's own record, as something that derefs to `Starts` for `'static`. |

**Part A, `src/git_cache/maintenance.rs`:**

| Item | Meaning |
|---|---|
| `Policy` (`Default` = production) | `lock_timeout`, `longest`, `quiet`, `bound`, `retry`: `Duration`; `loose_objects`, `packs`: `u64`. Further fields are fine: the tests take their production default. |
| `async fn upkeep(&Store, max_bytes: u64, &Policy, &Starts)` | One pass. It replaces `pass`. |

`retry` is how long the pass waits before it tries a busy lock again. The marker is `gridops-gc`.

**Part B** needs no new Rust name. The file is `<runner root>/.gridops-memory-peak`. The log line must contain
`its work folder in memory`, `memory peak` (as in "memory peaked at") and, when it cannot be read, `memory peak could not
be read`.

## Tests authored

Unit tests in the crate, with real `git` and a real journal:

| Test | Pins |
|---|---|
| `a_start_under_way_is_never_quiet_and_its_end_starts_the_window` | The record itself. |
| `preparing_and_starting_a_runner_are_starts_and_a_routine_check_is_not` | The dispatcher's guard, a failed Start included; a routine check does not count. |
| `a_job_picked_up_starts_the_window_and_other_output_does_not` | The "Complete job name" line. |
| `a_jobs_fetch_starts_the_window_and_a_warm_up_does_not` | A real request through the proxy. A warm-up runs every few minutes, so counting it would leave no quiet moment. |
| `the_agent_collects_at_gits_own_limits_or_after_a_day_and_waits_half_an_hour_at_most` | The production figures. |
| `a_mirror_is_collected_at_enough_loose_objects_or_packs_and_not_for_a_refresh` | Both limits, one below and exactly at. |
| `a_mirror_with_anything_to_collect_is_collected_a_day_after_its_last_gc_across_restarts` | Marker missing, 23 h, 25 h, in the future, nothing to collect; a new `Store` for each pass. |
| `a_dropped_want_ref_forces_no_gc_and_its_objects_go_at_the_longest_interval` | "Want refs dropped since the last `gc`" counts as something to collect. |
| `a_failed_gc_does_not_renew_the_marker_or_end_the_pass` | The marker means success. |
| `a_pass_that_collects_nothing_still_evicts_and_waits_for_no_quiet_moment` | Eviction in a pass without `gc`. |
| `due_mirrors_wait_for_a_quiet_moment_with_no_lock_held_and_are_collected_at_the_bound` | One bound for the pass; readers and a warm-up are never held up; eviction comes before the wait. |
| `a_due_mirror_is_collected_once_the_window_has_passed_since_the_last_start` | Quiet before the bound. |
| `a_start_that_comes_while_the_mirror_is_in_use_is_waited_out_too` | The second look, with the lock in hand. |
| `a_mirror_in_use_past_the_bound_is_left_for_the_next_pass_and_takes_new_readers` | It never queues for the lock. |

The existing `a_pass_skips_a_mirror_a_reader_holds_...` test moved with its module to `maintenance/tests.rs`. It passes now
and must keep passing. Its assertions are unchanged; it now calls the pass through the macro.

In `tests/work_in_memory.rs`, against the stand-in `docker` (CI runs these):

| Test | Pins |
|---|---|
| `cleanup_warns_of_a_memory_peak_over_80_percent_that_the_end_figure_hides` | The line and its level for 13 cases: over and exactly at 80%, missing, malformed, too big, a link, a folder, a named pipe; then neither figure readable. |
| `only_a_runner_with_its_folder_in_memory_records_its_memory_peak_as_it_exits` | Every other script byte for byte as before, a folder that fell back to disk included. The script is run: its exit status is kept when the write works, when it cannot, and when registration fails. |

On a real Docker, `#[ignore]`d: `a_job_that_filled_its_folder_and_emptied_it_is_warned_of`. **It compiles and was not run**,
as the brief asks.

**An existing test was edited:** `the_docker_arguments_change_only_for_a_listed_pools_runner_that_shares_the_socket`
compared the whole argument list, script included, between a runner in memory and one on disk. The brief makes the scripts
differ, so it now leaves the script out of that one comparison. The new script test pins it instead.

Test-only edits in production files: one `mod` line each in `activity.rs`, `proxy.rs` and `maintenance.rs`.

## RED confirmation

`cargo test -p gridops-host-agent --lib`: `66 passed; 14 failed; 1 ignored`.
`cargo test -p gridops-host-agent --test work_in_memory`: `12 passed; 2 failed; 7 ignored`.
Everything compiles; `cargo fmt --check` and clippy with CI's flags are clean. The 16 failures, each on behavior
(`Figures` shortened):

| Test | Failing output |
|---|---|
| `a_start_under_way_...` | `quiet with two under way` |
| `preparing_and_starting_...` | `prepare: the runtime was called 1 time(s); while it ran the agent was quiet: [true]` |
| `a_job_picked_up_...` | `a job picked up did not start the window` |
| `a_jobs_fetch_...` | `a job's fetch through the cache did not start the window` |
| `the_agent_collects_...` | `left: (0, 0) right: (6700, 50)` |
| `a_mirror_is_collected_...` | `a pass under both limits, after a refresh: loose: 3, packs: 1 became loose: 0, packs: 1` |
| `a_mirror_with_anything_...` | `the first pass over a mirror without a marker wrote none` |
| `a_dropped_want_ref_...` | `a pass that dropped a want ref: packs: 1 became packs: 0` |
| `a_failed_gc_...` | `beside one that failed: the marker was not renewed: Ok(172800.03s)` |
| `a_pass_that_collects_nothing_...` | `a pass that only had to evict: loose: 3, packs: 0 became loose: 0, packs: 1` |
| `due_mirrors_wait_...`, `a_due_mirror_...` | `while a runner was being started: loose: 3, packs: 0 became loose: 0, packs: 1` |
| `a_start_that_comes_...` | `while the second runner was being started: loose: 3, packs: 0 became loose: 0, packs: 1` |
| `a_mirror_in_use_...` | `the pass ended before it waited: Ok(31.9ms)` |
| `cleanup_warns_...` | `40 MiB at the end, Mib(2049) the peak: expected one WARN line with "40 MiB" and "2560 MiB", got [ INFO ... ]` |
| `only_a_runner_with_...` | `ephemeral, writable true: the script does not record memory.peak in .gridops-memory-peak` (reached after every "unchanged" comparison passed on today's code) |

The four record tests and the figures test fail against the stand-ins, since today's code has no such record or policy.

**The tests can pass.** A throwaway prototype in scratch (not a proposed design) passed all of them, and the crate's
existing `--lib`, `work_in_memory`, `git_cache` and `dispatch` tests. The crate's other test files were not run with it.

**They notice breaks.** 14 single faults were put into the prototype, one at a time, and each failed a test meant for it:
waiting with the lock held, queueing for it, no second look for quiet, a bound per mirror, marker renewed before the `gc`,
dropped want refs forgotten, eviction after the wait, a warm-up or any command counted as a start, the guard ended early,
the peak file opened whatever it is, no warning on the peak, a failed write changing the exit status, and the trap in
every shared runner's script. An earlier round of this check was thrown out because two of T's runs overlapped; these
results are from one clean, single run.

## What F should know

- **Open the peak file safely.** The runner root is the job's to write to. A link must not be followed, and opening a named
  pipe blocks: check the type, or open with no-follow and non-blocking flags.
- **The trap must come before registration** and must not replace the script's exit status. `instrumented_runner_script`
  sets its own `TERM INT` trap, which an `EXIT` trap does not touch.
- **`request.environment_id` gives the runner root** at Cleanup; `log_use` runs before that folder is removed.
- **A mirror can be evicted between being found due and its turn**: do not make it again.
- **Remembering dropped want refs across a restart is not pinned.** The brief does not say; kept in memory only, a restart
  delays those objects until something else makes the mirror due.
- **Keep `github_runner_script(mode, shared)` callable as it is**: `src/docker/externals_tests.rs` calls it, and a changed
  signature stops every unit test of the crate from compiling. Add the trap through a second function, or pass a setup part.
  If the signature must change, say so in `handoff-F.md`; T changes that call.

- **Build limits changed** after the brief: the operator's coordinating session now allows a build when the machine is GREEN
  or YELLOW, `pressure=0`, `avail_mb` at least 25000 and `load1` under 40. RED or PAUSE means stop.

## Not covered

- The info line per `gc` (mirror, reason, wait) and the debug line for a mirror left for the next pass: read at review.
- The read limit of 64 bytes: a longer valid number cannot be told apart from an overflow by its result.
- Docs and changelog text. Disk writes over a day and fetch times: only measurable after installing.

## Ready for F

Confirmed: RED is valid. F may implement against these tests.
