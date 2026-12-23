# Handoff-F: git-cache: check a mirror's history in memory, up to an amount set per host (#406), fix round on PR #416

**Date:** 2026-12-23
**Branch:** issue-406-git-cache-check-memory
**Issue:** #406

This round settles the review of PR #416. The first round's handoff is this file's previous version, in commit `07e58e0`;
its design decisions stand.

## What was done

- `crates/gridops-host-agent/src/git_cache/maintenance.rs`: the comment on `LEFTOVER_AFTER` states the new bound.
- `docs/fleet-agent.md`: "Turn it off" says a leftover copy is removed only when the agent starts with the Git cache on.
- `crates/gridops-host-agent/src/git_cache/memory.rs`: the module comment made the same claim as the docs; one word changed.

Comments and docs only: no code changed.

## Findings of this round

PR-Agent's review of `520afcd` (score 91) has three findings, the same as R's 2, 3 and 4.

| Finding | Status | What was done, or why not |
|---|---|---|
| R 1: stale time bound at `LEFTOVER_AFTER` | Fixed | The comment now says four half hours: two in memory, then two on disk when the first did not finish. With the fetch's hour and the swap's wait that is about three hours, so the 6-hour limit is unchanged. |
| R 2, PR-Agent "Doc overclaim" | Fixed | The docs now say that with the Git cache off, the copy stays until the machine reboots. |
| R 3, PR-Agent "Untested behaviour" | Open, for T-green | A test only. The sweep in `git_cache::start` is already outside the `if`, so production code needs no change. |
| R 4, PR-Agent "Silent test pass" | Open, for T-green | A test only, in the test module of `memory.rs`. |
| PR-Agent's risk checks (sensitive paths, removed functions) | No action | They flag kinds of change, not defects. The three functions listed as removed are `size`, `check` and `check_pack`, whose visibility or signature changed. |
| PR-Agent: disk writes per check not measured | Out of scope | It needs an installation on a CI host. The PR says `Refs #406` for this reason. |

## For T-green

- **R 3.** `in_memory(config, &memory, 0)` in the `restart_with` of a variant of required test 7 should do it. The test
  directory must still be set, or the sweep looks in `/dev/shm`. Prove the guard by moving
  `check_memory.remove_leftovers()` into `if config.check_memory > 0`, seeing the new test fail, and restoring it.
- **R 4.** `the_machines_available_memory_can_be_read` should write a `SKIPPED` line naming cgroup v1 to stderr before it
  returns early. PR-Agent's suggested line fits.

## Design decisions

None new.

## Reuse / extend-vs-new

Nothing new was created.

## Architecture notes for A

None.

## Deviations from spec / wireframe

None.

## Tier 1 self-check (incl. tests now GREEN)

Run on HEAD `4dd8468` (which holds the merge of `origin/master`) plus this round's changes, with 6 build jobs, 2 test
threads and `GRIDOPS_TEST_REQUIRE_TMPFS` on. The machine state read GREEN before each command.

```
cargo fmt --all -- --check                                       exit 0
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
                                                                 exit 0
cargo test -p gridops-host-agent --locked --lib git_cache        21 passed; 0 failed
cargo test -p gridops-host-agent --locked --test git_cache       79 passed; 0 failed
```

The cargo target directory was not set by hand; the pipeline's own build prefix chooses it. These runs come before
T-green's test changes, so they must be repeated after them and before the push.

## Evidence appendix

`docs/handoffs/0406-git-cache-check-memory/evidence.md`, section "F, fix round on PR #416".

## Tests that look wrong (for T)

None is wrong. One is to be added and one changed: see "For T-green".

## Known issues

- Findings R 3 and R 4 stay open until T-green has done them.
- The first round's known issues stand, with disk writes per check on a CI host still to be measured.

## Files changed

- `crates/gridops-host-agent/src/git_cache/maintenance.rs`
- `crates/gridops-host-agent/src/git_cache/memory.rs`
- `docs/fleet-agent.md`
