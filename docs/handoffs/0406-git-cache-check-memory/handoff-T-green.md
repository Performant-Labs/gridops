# Handoff-T-green: git-cache: check a mirror's history in memory, up to an amount set per host (#406), fix round on PR #416

**Date:** 2026-12-23
**Branch:** issue-406-git-cache-check-memory
**Issue:** #406
**Handoff-F reviewed:** `docs/handoffs/0406-git-cache-check-memory/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0406-git-cache-check-memory/handoff-T-red.md`

**Verdict: PASS.** No production code has to change.

The first round's handoff is this file's previous version, in commit `22eca3f`.

## What this round changed (tests only)

| Finding | Change |
|---|---|
| R 3 (PR-Agent "Untested behaviour") | New test `a_copy_a_killed_agent_left_in_memory_is_removed_with_the_amount_at_0` in `tests/git_cache.rs`. It shares test 7's body, now the helper `leftover_removed_by_a_restart`. Test 7 asserts what it did before. |
| R 4 (PR-Agent "Silent test pass") | `the_machines_available_memory_can_be_read` in `memory.rs` writes a `SKIPPED` line naming cgroup v1 to stderr before it returns. |

R 4 goes one step past PR-Agent's suggested lines. The early return was taken whenever `cgroup_room` gave no answer, which
also happens on cgroup v2 when a limit's use cannot be read. The test now skips only when `/proc/self/cgroup` names the
v1 `memory` controller, so the `SKIPPED` line is true and the other case fails the test.

F's fixes for R 1 and R 2 were read against the code and hold: each of the two steps of a check has its own half hour,
and `git_cache::start` is what runs the sweep.

## GREEN confirmation

With `GRIDOPS_TEST_REQUIRE_TMPFS=1`, 6 build jobs and 2 test threads, on HEAD `bbd2250` plus the changes above:

```
cargo test -p gridops-host-agent --locked --lib git_cache        21 passed; 0 failed
cargo test -p gridops-host-agent --locked --test git_cache       80 passed; 0 failed
```

No `SKIPPED` line, and no `gridops` entry left in `/dev/shm`. The machine state read GREEN before each command.

**The new test fails when the behaviour is removed.** With `check_memory.remove_leftovers()` moved inside
`if config.check_memory > 0`:

```
a_copy_a_killed_agent_left_in_memory_is_removed_at_start ................ ok
a_copy_a_killed_agent_left_in_memory_is_removed_with_the_amount_at_0 .... FAILED
  Error: the restarted agent kept the copy a killed one left
      after 20s the memory still holds [one copy]
```

So only the new test catches it. `mod.rs` was then restored and shows no change.

**The `SKIPPED` line shows.** With the test given a cgroup v1 line in place of `/proc/self/cgroup`, a run without
`--nocapture` printed `SKIPPED the_machines_available_memory_can_be_read: cgroup v1 limits memory on this machine, and
the agent does not read it`. The line was then restored.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| `scripts/check-temp-leaks.sh cargo test --workspace --locked --exclude gridops-manager` | PASS, nothing left behind |
| `scripts/check-temp-leaks.sh cargo test -p gridops-manager --locked`, short `TMPDIR` | PASS: 117 passed, nothing left behind |
| Server start and API smoke with the agent binary | Not run: no HTTP API changed, and the agent needs a server |
| Web tests and Playwright | Not run: no web file changed by this work |

`gridops-manager` runs apart because its Unix socket tests fail under this run's long `TMPDIR` (`path must be shorter
than SUN_LEN`), as the first round found.

F reported 21 unit and 79 Git cache tests. The only difference here is the one test added.

## Tier 2 results

| Check | Result |
|---|---|
| Coverage of the acceptance criteria, and of R's four findings | PASS |
| Test quality: the new test names one behaviour, fails alone for its own reason, shares its body with test 7 rather than copying it | PASS |
| Types, error paths, security, data integrity | PASS: no production code changed since the first round, apart from comments |
| `origin/master` | The branch is not behind it |
| No host names or home paths in the branch's added lines, commit messages or the PR body | PASS |
| Migration safety | N/A |

## Acceptance criteria status

| Criterion | Status |
|---|---|
| The choice between the approaches is written down with its reason | PASS: issue comment 1 |
| Existing tests of the check pass unchanged; an incomplete pack from a whole mirror still fails | PASS: the earlier tests; test 2 |
| Tests for memory short, cap exceeded, room running out part way, leftovers | PASS: tests 5, 3, 4 and 7, the write-failure test, and the new amount-0 test |
| The check never uses more than the set amount, all checks together; the docs take it out of the runner budget | PASS: tests 4 and 6 |
| `docs/fleet-agent.md` says where the copy goes, the cap, and how to turn it off | PASS: test 11 for the row; the rest read |
| Disk writes per check on a CI host, before and after | NOT DONE: needs an installation. The PR says `Refs #406` |

## Blocking issues

None. No UI surface, so U is N/A.

## Still to do before and after the push (not T's)

- The PR's head was still `520afcd` during this phase. PR-Agent's review of it has three findings, which are R 2, 3 and
  4; all three are now settled, for the PR comment.
- `origin/master` should be fetched again just before the push.

## Advisory notes

- The sweep removes only the copies of a cache with the same root. A leftover from before the root was changed stays
  until a reboot; the docs do not say so.
- The first round's advisory notes on the doubled check time for a broken mirror, the per-check free-space comparison and
  the blocking removal at cancellation stand.
- Builds used the pipeline's build environment, which sets the run's own cargo target directory.
