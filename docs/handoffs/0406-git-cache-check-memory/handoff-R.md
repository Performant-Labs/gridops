# Handoff-R: Phase 1 - git-cache: check a mirror's history in memory, up to an amount set per host  (combined review)

**Date:** 2026-12-23
**Branch:** issue-406-git-cache-check-memory
**Issue:** #406
**Diff base:** b155bdb50fff3900f32610384912be4409f4d359   **Diff head:** 22eca3fc91d184929c1c830cedbd3c3b9a7ffc6d
**Reuse map:** `docs/handoffs/0406-git-cache-check-memory/brief.md` (no `survey.md` or separate map; the brief's Scope section names the objects to extend)
**Handoff-T reviewed:** `docs/handoffs/0406-git-cache-check-memory/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0406-git-cache-check-memory/handoff-F.md`
**Verdict:** PASS

## Summary

PASS. F extended the named objects: `check` and `check_pack` in `store.rs` gained a memory path, and the disk path runs
the same commands as before. There is no second check. The new module `git_cache/memory.rs` holds only what had no
home (the shared amount, the private directory, the tmpfs proof, the available-memory reading, the start-up sweep). The
work matches the issue and its two deciding comments. The four findings are warnings; none needs a change before the
work lands.

## T precondition

Confirmed: T-green reports no blocking issues (66 unit and 79 Git cache tests on a real tmpfs). As this role requires,
I did not run the tests again; this review is from reading the diff, the changed production files and the tests.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | drift | warn | `crates/gridops-host-agent/src/git_cache/maintenance.rs:40` | The comment that justifies `LEFTOVER_AFTER` bounds a rebuild by "its check's two half hours". A check that fails in memory and runs again on disk can now take four. The six-hour limit still holds (about three hours and the swap wait), so only the comment is stale. | follow-up: state the new bound in the comment |
| 2 | spec | warn | `docs/fleet-agent.md:1006` | "removed when the agent next starts, whatever the setting is then" holds for the amount only. With the Git cache itself off, `git_cache::start` never runs, so a killed agent's copy stays until a reboot. T-green notes this too. | follow-up: add "while the Git cache is on" |
| 3 | spec | warn | `crates/gridops-host-agent/src/git_cache/mod.rs:512-514` | The sweep runs with the amount at 0, and the docs promise it, but no test pins it: moving `remove_leftovers` inside the `if` would leave every test green. | follow-up: a variant of test 7 that restarts with amount 0 |
| 4 | spec | warn | `crates/gridops-host-agent/src/git_cache/memory.rs:507-510` | `the_machines_available_memory_can_be_read` returns `Ok` without saying so where cgroup v1 limits memory. The tmpfs tests say `SKIPPED` in the same situation. | follow-up: write a `SKIPPED` line naming cgroup v1 |

## Spec compliance

| Requirement | Compliant | How checked |
|---|---|---|
| Choice between the approaches written down with its reason | YES | Issue comment 1, restated in `handoff-F.md`. The PR body should link the comment. |
| Same pack, `index-pack`, `fsck`, results | YES | The disk path passes `room = None` and runs the same commands; in memory only `git init --template=` differs. |
| Fixed amount per host, off by default | YES | `GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB`, default 0; unset, blank, 0 or unreadable is off. |
| Point 1: proven tmpfs, private, fresh, not reachable from job containers | YES | `statfs` magic before every use; random name, mode 0700, create fails if it exists; no mount from `/dev/shm` and no `--ipc` in the agent. Unit unchanged. |
| Point 2: pack and index held within the amount, shared across checks, no waiting | YES | One reservation under one lock; `pass` stops before a byte over, with index and reverse-index entries subtracted first; `--template=` keeps uncounted files out. |
| Point 3: memory really free, rule and margin named | YES | Available memory must cover all reservations plus 1 GiB; unreadable means disk. |
| Point 4: an agent memory limit | YES | The lower of `MemAvailable` and what `memory.max`/`memory.high` leave, on the cgroup and its ancestors; cgroup v1 means disk; documented. |
| Out of room never marks a mirror broken or starts a rebuild | YES | `NoRoom` and every failure naming no missing object run again on disk; only that result is recorded. |
| Incomplete pack from a whole mirror still fails | YES | A named missing object counts from memory at once (test 2). |
| Memory freed before the disk check, on cancel and on timeout | YES | The copy is dropped and awaited before the disk path; `Drop` covers a dropped future; children are `kill_on_drop`. |
| Leftovers removed at start | YES | Sweep by a prefix that carries the root's hash; see findings 2 and 3. |
| Required tests 1 to 8, real git on a real tmpfs, required in CI | YES | Present in `tests/git_cache.rs`; CI sets `GRIDOPS_TEST_REQUIRE_TMPFS`. |
| Existing tests of the check pass unchanged | YES | The only lines removed from the test file are one import, the recording `git` script line and one line of `Fixture::restart`. |
| Docs: place, amount, runner budget, fallback, turning it off; CHANGELOG | YES | Read against the code; see finding 2. |
| Disk writes per check on a CI host, before and after | NOT YET | Needs an installation. The PR says `Refs #406`, as the brief requires. |

One choice of F's goes past the letter of the brief and I accept it: every failure in memory that names no missing
object runs again on disk, not only those where room ran out. The disk result is the same check as before, so nothing
passes without a full one. The cost is a second check for a mirror that is broken in such a way.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | `memory_setting` and the `with_*` methods follow `seconds_setting` and the other `Config` builders. |
| Error handling | PASS | Every refusal is logged with its reason and falls back to disk; a failed removal keeps its reservation. |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | No duplication: `maintenance::size`, `store::lock`, `tree::hex` and the `/proc/meminfo` reader (now `probe::meminfo_kib`) are reused. `create_private` is not `private_dir`: it must fail when the directory exists. `statfs` is needed for the file system type, so `disk::filesystem_bytes` does not serve. Finding 1 is the only drift. |
| Code organization | PASS | One module and one function changed, plus wiring. `rustix` is a Linux-only direct dependency. |
| Security | PASS | Private repository content sits only in a 0700 directory with a random name; the sweep uses `remove_dir_all`, which does not follow links. |
| Performance | PASS | The pack already passed through the agent; the mirror is measured off the runtime's threads. |
| Visual regression | N/A | No UI. |
| Naming consistency | PASS | The setting follows the `GRIDOPS_AGENT_GIT_CACHE_*` names. |
| Test quality (`testing/test-quality.md` section 7) | PASS | Each test names one behaviour and fails for its own reason; the disk-expecting tests also prove the same setup uses memory. Nothing to delete or merge. Findings 3 and 4. |

## Visual diff results (visual / web projects only)

N/A: `uiSurface: false`.

## Scope check

Delivered what the brief scopes. Outside its named files: `probe.rs` (the reader made shared), `maintenance.rs`
(visibility only), `main.rs` (reads the setting), the two `Cargo.toml` files and the lock (`rustix`), and `ci.yml`
(required by the brief's CI rule). Nothing under the reconciler, `fleet/` or the API. No under-delivery except the host
measurement, which cannot be made before installing.

## Advisory notes

- The PR body should say `Refs #406` and link issue comment 1. The brief asks for a `Co-Authored-By` trailer on commit
  messages; the phase commits have none, so the squash message is the place to add it.
- Test `a_directory_that_is_not_on_a_memory_file_system_is_not_used` needs cargo's target directory on a disk. On a
  runner that keeps its work folder in memory it fails, saying why. Worth knowing while that work is in progress
  elsewhere.
- Where cgroup v1 limits memory, the start-up line still says checks use the memory, though each then goes to disk and
  logs why.
- T-green's notes on the doubled check time for a broken mirror and on the blocking removal at cancellation stand.
