# Handoff-S: Phase 8 (round 2, after S's REWORK) - Verified runner cache (action archives, tool cache) and the verify/prune pass (#299)

**Date:** 2026-12-10
**Branch:** feat/299-runner-cache (head f4b75db; production code is F's rework commit c2634b0, tests are T's 4d5ded7, no change since)
**Issue:** #299
**Handoff-T reviewed:** docs/handoffs/0299-runner-cache/handoff-T-green.md (round 2) and handoff-T-red.md
**Handoff-A reviewed:** docs/handoffs/0299-runner-cache/handoff-A.md (plan review, round 3) and handoff-A-dup.md (anti-duplication gate, round 2)
**Handoff-F reviewed:** docs/handoffs/0299-runner-cache/handoff-F.md (S rework round 1)
**Operator-facing report:** N/A (no visual surface; a Rust host agent with no UI)

This round re-audits against my previous REWORK (findings 1 and 2, advisory 1). Everything else in the previous
round's compliance table was found compliant and the diff `3a43c29..HEAD` does not touch it
(`crates/gridops-host-agent/src/runner_cache/mod.rs`, `tests/runner_cache.rs`, `docs/fleet-agent.md`, and handoff files only;
`docker.rs`, `main.rs`, `tree.rs`, `CHANGELOG.md` unchanged).

## A precondition
Confirmed, by the override path, as in the previous round. `handoff-A.md` in the tree is round 3 of the plan review and says **BLOCK**
(the worker-log signal). That is not an unresolved block:
- The operator (aangel) approved a fourth review, run by hand with the architecture-reviewer role. It returned **PASS**, recorded on #299
  ("Round 4 of the architecture review (plan): PASS", each round-3 finding resolved against actions/runner f9900d8).
- `decisions.md` records the journaled `review-loop` override ("BLOCKED, overridden by aangel").
- The code-level gate after F, `handoff-A-dup.md`, is **PASS** for this round too (three warns, no block; the rework removed the duplicated
  socket decision it would otherwise have flagged).

O may want to say in the PR body that round 4 was run by hand and is not appended to `handoff-A.md`.

## T precondition
Confirmed: `handoff-T-green.md` (round 2) reports "Blocking issues: None". I did not re-run Tier 1 or Tier 2 as a gate. As a spot confirmation
at HEAD I ran `cargo test -p gridops-host-agent --test runner_cache` with the run's build env and process guard: 17 passed, 0 failed, and the
worktree stayed clean.

## Visual-diff-tool precondition (visual / web projects only)
N/A. No rendered surface, so the browser and pixel-diff preconditions, the visual comparison and the HTML report do not apply. Nothing was
written to a screenshot folder.

## Visual diff results
N/A (no visual surface).

## Preview / spec sanity check
The brief (the issue body, amended through round 4) is internally consistent and I found no source-of-truth defect. No ADVISORY-HOLD.

## Previous findings, re-checked

| Previous finding | Fixed | Evidence |
|---|---|---|
| 1. Worker-log reader unbounded and quadratic on job-controlled input | YES | `read_worker_logs` (`runner_cache/mod.rs:1475-1516`): dedupe is `HashSet<ActionRef>` (`ActionRef` derives `Hash` + `Eq`), first-seen order kept in the `Vec`; reads at most `MAX_WORKER_LOGS` = 16 files (`take` after the name/regular-file filter, listing is lazy, not collected); `MAX_LOG_BYTES` = 64 MiB is now one budget for all files (`take(budget)`, `saturating_sub`); parses line by line and stops at `MAX_WORKER_LOG_ACTIONS` = 256 distinct actions, checked both inside the line loop and before each next file. Missing or unreadable `_diag` still gives an empty list. `record_worker_logs` doc and `docs/fleet-agent.md` "What gets cached" now state the bound (16 files, 64 MiB in all, first 256 distinct actions), and the numbers match the code. Cleanup awaits `record_worker_logs` before harvest and folder removal (`docker.rs:657-666`), so the bound now also bounds the stall a hostile log can cause |
| 1b. Required deterministic test through `record_worker_logs` | YES | `a_worker_log_naming_more_actions_than_the_bound_is_read_only_up_to_the_bound` (`tests/runner_cache.rs`, added at 1395-1447). `MAX_WORKER_LOG_ACTIONS + 50` distinct valid lines, each written twice, answers exactly the bound; a second log of 3 lines / 2 distinct answers 2. Count-based, offline cache, bound read from the `pub` constant. T's mutation (remove both `>= MAX_WORKER_LOG_ACTIONS` checks) fails it with `306 ... got 306`. See test-quality note below on what each half pins |
| 2. Socket decision written twice; test guards `runner_args`, not the production path | YES (option a, the preferred one) | Private `enum Mount { Archives, Tools }` and `fn mounts(shared)` (`mod.rs:142-160`) are the only place the decision is made. `runner_args(environment, shared)` flattens `mounts(shared)` through `mount_args`; `start_args(environment, work)` iterates `mounts(work.is_some())`, filters by `set_up` (the same `create_dir_all` / `shared_folder` and the same warnings as before) and builds through the same `mount_args`; the socket rename into `<work>/_tool` still follows the arguments. Argument order (archives, then tools) is unchanged. `docker.rs:583-585` passes a work folder exactly when the runner shares the socket (F's evidence entry, which I re-read). `runner_args`' public signature is unchanged, so the socket test needed no edit and now guards the shared decision. T's mutation (`mounts(true)` also returns `Tools`) fails it |
| Advisory 1. `check_archive` fails open on a join error | YES | `mod.rs:1204-1207`: `.unwrap_or_else(\|error\| Err(io::Error::other(error)))`, so a join error falls into `HashMismatch` (evict and rebuild), not into "no problem" |

## Spec compliance
All items of the previous round's table remain YES. The two PARTIAL/FAIL items of that round (the seam row and the test-quality row) are now YES
per the table above. The spec points this rework touches, re-checked against the brief:

| Requirement | Compliant | Evidence |
|---|---|---|
| Seam: `with_runner_cache` in its own `impl`, `new` unchanged, a pure `runner_args(environment, shared)` | YES | Start and `runner_args` now share `mounts`/`mount_args`; `runner_args` has no side effects |
| "Untrusted job output": the worker log is job-controlled, the queue and list are bounded; owner, repo and SHA validated before any path or URL | YES | The list that feeds the queue is bounded at 256 and the queue at 32 (`MAX_QUEUED`); validation unchanged (`ActionRef::checked`) |
| "Failures never fail a runner" | YES | A read error still logs and Cleanup proceeds; the bound shortens the window in which a hostile log can delay `remove_shared_folders` |
| "A job never runs on unverified content" (operator's rule) | YES | `check_archive` now fails closed on a join error; the verify-on-use path has no fail-open branch left |
| Docs | YES | The new sentence is in the existing "What gets cached" bullet; no second section; values match the constants |
| AC1-AC11 | YES | `handoff-T-green.md` maps each AC to a test; I re-ran the 17-test file at HEAD (all pass). AC11 caveat unchanged: plain clippy without CI's `-A clippy::unused_async_trait_impl` fails only in `gridops-tart-agent`, untouched; the two load-sensitive timing tests in `gridops-core`/`gridops-api` are in untouched crates |

## Quality audit
| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP, fleet-protocol or `HelperRequest` change |
| Error handling | PASS | Cache errors log and the runner proceeds; the one fail-open (`check_archive`) is now closed |
| UI/UX match to spec | N/A | No UI |
| Accessibility | N/A | No UI |
| Architecture gate | PASS | Plan review PASS on round 4 by the operator's override (see A precondition); A-dup PASS in both rounds. No quality finding below conflicts with an A verdict |
| Code organization | PASS | The shared-or-not decision is written once. No TODOs, no commented-out code, no `#[allow]`, no new dependency (`HashSet` is std). `MAX_WORKER_LOG_ACTIONS` is the only new `pub` item and is used by the test, which is the reason it is `pub` |
| Security | PASS | The previous round's unbounded, quadratic read of job-controlled input is bounded in time (linear), files, bytes and distinct actions. Validation, read-only `--mount` archives, no link following and the hardened git helper unchanged |
| Performance | PASS | Dedupe is O(1) per line; the byte budget is shared across files; the file listing is lazy. Start's full re-hash remains unmeasured on the lossy host (advisory 2) |
| Visual regression | N/A | No visual surface |
| Naming consistency | PASS | `Mount`, `mounts`, `mount_args`, `set_up`, `MAX_WORKER_LOGS`, `MAX_WORKER_LOG_ACTIONS` follow the module's existing naming |
| Test quality (`testing/test-quality.md` §7) | PASS | 17 tests, one per AC with two tier-distinct pairs; proportionate for a feature story. The new test fails for the right reason (T's mutation), is count-based with no timing, uses the public entry point (`record_worker_logs`) and reads the bound from the constant. The socket test now guards the production decision (mutation-verified). No tautological, assertion-free, duplicate-signal or snapshot test; nothing to delete or merge |

### Test-quality note on the new test (not blocking)
The test has two parts with different jobs. The first half (306 distinct lines, each twice) pins the bound only: without dedupe it still
answers 256 (the first 256 lines are 128 actions twice, and the bound counts pushes), so it would not catch a missing dedupe. The second half
(three lines, two distinct, answers 2) is what pins the dedupe. Both parts are needed and the second is cheap, so I am not asking for a split;
a rename or a comment that says the second part is the dedupe guard would make the first half's limits clear to the next reader.

## Scope check
F's round delivered exactly findings 1, 2 and advisory 1, plus the one docs sentence for the bound, with no other change to production code,
`docker.rs`, `main.rs` or the fleet protocol. T added exactly one test and edited no production file. No over-delivery, no under-delivery
against the brief's Work list and the AC list.

## Verdict

PASS — all acceptance criteria met, spec-compliant, quality acceptable. Ready for O to commit.

Both required findings from the previous round are fixed in the code, the docs and the tests, and each fix is pinned by a test that T showed
fails when the fix is removed.

## Advisory notes
Non-blocking; none of these is a reason to hold the commit.
1. **The 16-file bound (`MAX_WORKER_LOGS`) has no test.** It is private and the brief names no file count; the action bound and the byte budget
   dominate for any realistic log set, so T's call to leave it is reasonable. A cheap test (more than 16 one-action logs, answer at most 16)
   would need the number hard-coded or the constant made `pub`. Optional.
2. **Start's full hash is unmeasured on the lossy host.** The brief allows a size-and-mtime fast path only when a full hash costs more than 1 second per
   start; the first the lossy host run should time it. Unchanged from the previous round.
3. **Untested by design, as on #297 and #298:** the `main.rs` wiring (`_MAX_GB` parse, off with a helper socket, the hourly task), the
   background builder and its requeue, a socket Start's rename to `<work>/_tool` and its `EXDEV` fallback, root-owned files, the lock.
   One residue of the seam fix: the test pins `mounts(true)` through `runner_args`, but `start_args` choosing its argument as
   `work.is_some()` is read-verified only (it is one expression, and `docker.rs:583-585` makes `work` present exactly when `shared`).
4. **`docker cp` of `_diag` copies the whole folder.** Its size is job-controlled and staging is outside the cap; it is removed straight after the
   read. The docs' disk-use section could say staging is transient.
5. **A-dup's warns stand as follow-ups:** a third copy of the "sum file sizes" walk (`tree_bytes`, beside `package_cache::used_bytes` and
   `git_cache::maintenance::size`; a shared `tree::size` would fold it), and two near-identical `touch` helpers.
6. **Environmental:** two load-sensitive timing tests in `gridops-core` and `gridops-api` fail in a full parallel workspace run and pass alone,
   in crates this branch does not touch. CI should confirm.
7. **Still open:** the follow-up issue for #298's package-cache integrity pass has no number, and the new docs section does not mention it; O
   may want to file it and link it.
