# Handoff-S: Phase 8 - Verified runner cache (action archives, tool cache) and the verify/prune pass (#299)

**Date:** 2026-12-10
**Branch:** feat/299-runner-cache (head 6f96401; production code is F's 34e90ff, nothing changed since T-green)
**Issue:** #299
**Handoff-T reviewed:** docs/handoffs/0299-runner-cache/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0299-runner-cache/handoff-A.md (plan review, round 3) and handoff-A-dup.md (anti-duplication gate)
**Handoff-F reviewed:** docs/handoffs/0299-runner-cache/handoff-F.md
**Operator-facing report:** N/A (no visual surface; a Rust host agent with no UI)

## A precondition
Confirmed, by the override path, and flagged for O. `handoff-A.md` in the tree is round 3 of the plan review and says **BLOCK** (the worker-log signal). That is not an unresolved block:
- The operator (aangel) approved a fourth review, run by hand with the architecture-reviewer role. It returned **PASS**, recorded as a comment on #299 (the issue text I read confirms "Round 4 of the architecture review (plan): PASS", with each round-3 finding resolved against actions/runner f9900d8).
- `decisions.md` ends the round-3 entry with the journaled `review-loop` override ("BLOCKED, overridden by aangel").
- The code-level gate after F, `handoff-A-dup.md`, is **PASS** (two warns, no block).

So no unresolved A block exists. Nobody appended round 4 to `handoff-A.md`, by the operator's read-only instruction; O may want to say so in the PR body.

## T precondition
Confirmed: `handoff-T-green.md` reports "Blocking issues: None". I did not re-run Tier 1 or Tier 2.

## Visual-diff-tool precondition (visual / web projects only)
N/A. No rendered surface, so the browser and pixel-diff preconditions, the visual comparison and the HTML report do not apply. Nothing was written to a screenshot folder.

## Visual diff results
N/A (no visual surface).

## Preview / spec sanity check
The brief (the issue body, amended through round 4) is internally consistent, and I found no source-of-truth defect: the caps, the lock rules, the Cleanup order and the AC list agree with each other and with the siblings (#297, #298). No ADVISORY-HOLD.

## Spec compliance
Checked by reading the diff `66e044a..HEAD` (production: `runner_cache/mod.rs`, `tree.rs`, `docker.rs`, `main.rs`, `lib.rs`, the two `git_cache` visibility lines; docs: `docs/fleet-agent.md`, `CHANGELOG.md`) against the brief, and the tests against each AC.

| Requirement | Compliant | Evidence |
|---|---|---|
| Opt-in `GRIDOPS_AGENT_RUNNER_CACHE=on`; unset leaves `docker create` unchanged (AC1) | YES | `enabled()` takes only `on`; the field is `None` otherwise; `a_github_runner_gets_only_the_runner_cache_mounts_and_variables` compares the plain and cached create argument lists |
| Seam: `with_runner_cache` in its own `impl`, `DockerRuntime::new` unchanged, a pure `runner_args(environment, shared)` | PARTIAL | `with_runner_cache` and the unchanged `new` yes. `runner_args` exists but Start does not call it (finding 2) |
| Archives mounted read-only at `/gridops-runner-cache/actions` with `--mount`, `actions/` created first | YES | `archive_args`, `start_args` (`create_dir_all` before the mount) |
| Archive built with `git fetch --depth=1` + `git archive`, SHA checked, `.sha256` and `.used` written, rename under the lock, failure leaves nothing (AC3) | YES | `build_archive`/`build_in` (staging, `rev-parse --verify <sha>^{commit}` equals `<sha>`); AC3 test with a `file://` upstream |
| Verify on use: mismatched, unreadable or unrecorded archive deleted before create (AC2) | YES | `verify_archives` per entry, before the lock for create; test covers a flipped byte and a missing `.sha256` |
| Worker-log parser reads the `Check if action archive '<owner>/<repo>@<sha>'` trace, drops malformed lines and names (AC6, AC9b) | YES | `parse_worker_log`, `ActionRef::checked` (#297's `mirror_path` plus 40 lowercase hex); two unit tests |
| Last use from the worker log at Cleanup for both log locations; 14-day unused, 14 days after build when no `.used`; tools expire 30 days after harvest (AC7) | YES | `record_worker_logs`, `cleanup_sources` (`WorkerLog::Host`/`Container`), `verify_and_expire`; tests for the container log, the socket case and the pass |
| Tool store with manifest (every file, link, mode, self-hash); copy-while-hashing in Prepare; evict on mismatch; `<arch>.complete` (AC4) | YES | `copy_tree`, `manifest_text`, `fill_runner_tools`, `place_runner_tool` |
| Per-runner folder 0777 at all three levels, `--mount`, `RUNNER_TOOL_CACHE`/`AGENT_TOOLSDIRECTORY` via `-e`; socket profile: rename to `<work>/_tool`, no second variable pair, `EXDEV` or other error gives an empty `_tool` | YES | `shared_folder`, `tool_args`, `move_into_work_folder`. The rename and `EXDEV` branch have no test (see Quality audit) |
| Harvest after `docker rm`, before `remove_shared_folders`; only `.complete` entries; never follows links; refuses absolute and escaping links and special files; staged copy then rename (AC5, AC9a) | YES | `docker.rs` Cleanup arm (`finish()` after `rm`); `complete_entries`, `copy_tree` (`symlink_metadata`, `dev`/`ino` re-check), `stage_harvest` (`link_out_of` on the staged copy); three tests (Cleanup harvest after `docker rm` with only `.complete` entries; the socket-profile harvest; refusal of escaping links and special files) |
| Cleanup order: worker log with `docker cp` before `docker rm`; archive builds in a bounded background worker | YES | `copy_worker_logs`, `RunnerCleanup`; `Queue` bounded at 32, deduplicated, one builder |
| Per-runner folder lifecycle: removed at Cleanup (via the leftover parser), on every Start failure path, by the hourly pass under the lock with `docker ps -a` keyed by environment, `remove_tree` then `remove_shared_folder` (AC10) | YES | `parse_shared_folders_leftover_in`, `start()` wrapper, `check_runner_cache`/`remove_stale_runner_tools`/`move_stale_runner_tools_aside`; tests for the pass, a failed Start, and the cap not counting these folders |
| Hourly pass; one lock inside the cloneable handle, held per entry; Start takes it around "create folders, then `docker create`" | YES | `RunnerCache::lock`, `add_runner_cache`; released right after `create` (documented by F) |
| Disk cap `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` (default 10) measures only `actions/` and `tools/store/`; LRU archives, then oldest-harvest tools, to 90%; nothing outside `runner-cache/` (AC8) | YES | `enforce_cap`; test |
| Every eviction logged at info with entry, reason, bytes; one summary per pass | YES | `evict_archive`, `evict_tool`, `check_runner_cache` |
| Failures never fail a runner; cache off with a warning under `GRIDOPS_AGENT_HELPER_SOCKET` | YES | every cache call in `docker.rs` logs and continues; `main.rs` `runner_cache()` |
| `_MAX_GB` parse: warn and default | YES | `main.rs` `runner_cache()`; docs row says the same |
| Git helper hardened like #297's, same owner/repo validator, injectable upstream | YES | reuses `git_cache::git` and `mirror_path`; `with_upstream` |
| Docker calls only in `docker.rs`; `docker` depends on `runner_cache`, never the reverse; reuse `remove_tree`, `link_out_of` | YES | A-dup confirmed; `tree.rs` is a pure move |
| Docs: "Runner cache" section (what, settings, integrity and trust limit, pass, last use and expiry, cap and three-cap worst case, not cached and why, settings rows); CHANGELOG | YES | `docs/fleet-agent.md`, `CHANGELOG.md`; the trust text matches the brief's wording |
| AC11: clippy and workspace tests | YES, with a caveat | CI's clippy command exit 0 and fmt clean (F, reproduced by T). Two timing tests in untouched crates fail under full-workspace load and pass alone (T reproduced; `git diff origin/master -- crates/gridops-core crates/gridops-api` is empty) |

Deviations F documented, both acceptable: (1) an evicted archive is "requeued" by the next runner's worker log (which names it on the miss) rather than by an immediate queue entry; this keeps the rule that nothing is split back out of `<owner>_<repo>`, and the end state is the same; (2) no size-and-mtime fast path, which the brief allows only when a full hash is measured above 1 s per start on Io, and nobody measured.

## Quality audit
| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP, fleet-protocol or `HelperRequest` change |
| Error handling | PASS | A failed build leaves nothing; a failed Start removes the folder; escaping or absolute links and special files refuse the whole entry; cache errors log and the runner proceeds. One fail-open (advisory 1) |
| UI/UX match to spec | N/A | No UI |
| Accessibility | N/A | No UI |
| Architecture gate | PASS | Plan review PASS on round 4 by the operator's override (see A precondition); A-dup PASS. No quality finding below conflicts with an A verdict |
| Code organization | FAIL (finding 2) | `RunnerCache::runner_args` is public but production Start uses `start_args`; the shared-or-not decision is written twice. Otherwise well organized: no TODOs, no commented-out code, no new dependencies, no `#[allow]` |
| Security | FAIL (finding 1) | Validation, `--mount` read-only archives, setuid masking, no link following and the hardened git helper are right. The worker-log reader is the one job-controlled input that is unbounded (see finding 1) |
| Performance | PASS with an advisory | Start re-hashes every archive (the brief's default when unmeasured); the pass and Prepare take the lock per entry only |
| Visual regression | N/A | No visual surface |
| Naming consistency | PASS | `runner_cache`, `.used`, `.sha256`, `<arch>.complete`, the reason strings `hash-mismatch`, `no-manifest`, `unused`, `expired`, `over-cap` all match the brief |
| Test quality (`testing/test-quality.md` §7) | FAIL (finding 2, one test) | 16 tests, one per AC with two tier-distinct pairs; proportionate for a feature story; T's mutations (20 in RED, 3 in GREEN) show the suite trips on real regressions. One test fails criterion 2: see finding 2. No smell from §6 otherwise: no assertion-free test, no snapshot, no wall-clock dependence |

### Test-quality detail
- **Fails the rubric:** `a_runner_sharing_the_socket_gets_the_archives_and_no_second_tool_cache` (`tests/runner_cache.rs:897-922`). It asserts the output of `RunnerCache::runner_args(env, true)`. Production Start never calls that function (`docker.rs:585` calls `start_args`; `grep runner_args` finds no other caller). Break `start_args`' socket branch so a socket runner also gets `RUNNER_TOOL_CACHE`, and this test stays green. It guards a function, not the behaviour its comment names.
- **Fine, not duplicates:** `only_the_value_on_turns_the_runner_cache_on` (the setting) vs the Start-argument test (the create arguments); `the_worker_log_parser_takes_each_action_the_runner_looked_up` (AC6 format) vs `worker_log_names_that_fail_validation_are_dropped` (AC9 names; the malformed-SHA rows belong to the first only); the pass test (`the_pass_evicts_…`) vs the Cleanup test for last use (different entry points, same AC7 clause).
- **Proportionality:** the 1786-line file is mostly the stand-in `docker` and fixtures; the 16 tests map to the ACs. No test to delete or merge other than the one above.

## Scope check
F delivered the brief's Work list: the new module and `tests/runner_cache.rs`, the mounts, variables, worker-log read and harvest in `docker.rs`, the setting and pass in `main.rs`, the docs section, settings rows and CHANGELOG. Two additions beyond the Work list, both justified and minimal: `tree.rs` (a pure move of four helpers so `runner_cache` can reuse them without importing `docker.rs`, as the brief's dependency rule requires) and two lines widening #297's `git()` to `pub(crate)`. No change to `gridops-core`, the fleet protocol, the journal or the server. No under-delivery against the AC list.

## Verdict

REWORK — the following must be addressed before commit:

1. **[security / robustness] The worker-log reader is unbounded and quadratic on job-controlled input.** `read_worker_logs` (`crates/gridops-host-agent/src/runner_cache/mod.rs:1422-1445`) collects every distinct valid lookup line of every `Worker_*.log` into a `Vec` and de-duplicates with `actions.contains(&action)` (line 1439), an O(n) scan per line. The log is written inside the runner container, where a root job can write anything (the brief's "Untrusted job output" rule exists for this). Validation drops bad names, and the queue is bounded at 32, but the list that feeds the queue is not.
   - I measured the same dedupe loop in a scratch program: 10k distinct lines 0.12 s, 20k 0.50 s, 40k 2.0 s, so it is quadratic. One 64 MB log (`MAX_LOG_BYTES`) holds roughly 500,000 distinct valid lines, which is on the order of 5 to 10 minutes of one blocking thread. The number of log files is not bounded either, and `actions` grows across files, so time and memory grow with each extra file.
   - Effect: `RunnerCleanup::finish` (`docker.rs`) awaits this before `remove_shared_folders`, so a hostile job can stall its own Cleanup and leave the runner's work folder behind, and can leak a blocking thread and memory in the agent. That contradicts "Failures never fail a runner" in spirit, and the cache is a new way for a container to reach the agent process.
   - Required: de-duplicate with a `HashSet<ActionRef>` (it already derives `Hash` and `Eq`), stop collecting after a fixed number of distinct actions per Cleanup (a generous bound; a real job names tens), and bound the number of `Worker_*.log` files read. Add a deterministic test through the public `record_worker_logs`: a `_diag` log with more distinct valid lookup lines than the bound returns at most the bound. Count-based, no timing.
2. **[code organization / test quality] The brief's pure seam `runner_args(environment, shared)` is not what Start uses, and its test guards the wrong function.** `runner_args` (`runner_cache/mod.rs:406`) is `pub` and so draws no dead-code warning, but production calls `start_args` (`mod.rs:846`, called at `docker.rs:585`), which re-implements the same "socket runner gets archives only" decision. The only test of the socket case (`tests/runner_cache.rs:897-922`) pins `runner_args`, so a regression in the production branch (`start_args(.., Some(work))`) would pass. T-red knew the socket Start is untestable with absolute roots and chose the pure function; the production code then did not route through it.
   - Required, either: (a) make `start_args` build its arguments through `runner_args` (or one private helper that both call) so the decision is written once and the unit test guards the production path; or (b) delete `runner_args` and that test, and say in the docs/handoff that the socket Start's arguments are covered by reading only. (a) is preferred because the brief names `runner_args` as the seam.

`reworkKind`: production (finding 1 and finding 2 (a) change `src/`; the new bound test and the adjusted socket test are T's to repair afterwards).

Files: `crates/gridops-host-agent/src/runner_cache/mod.rs`, `crates/gridops-host-agent/tests/runner_cache.rs`.

Everything else I checked is compliant. Rerun A-dup, T-green and S after the fix; nothing else needs to change.

## Advisory notes
Non-blocking; none of these is a reason to hold the commit.
1. **`check_archive` fails open on a join error** (`runner_cache/mod.rs:1154-1156`: `.await.ok()?` answers "no problem"). T flagged it. A join error needs a panic or a shutting-down runtime and `hash_file` cannot panic, so it is unreachable in practice; but the operator's rule is "a job never runs on unverified content", so treat a join error as a mismatch (the archive is then evicted and rebuilt). One line; fold it in while in the file.
2. **Start's full hash is unmeasured on Io.** F built no fast path, correctly per the brief, but nobody has timed Start's re-hash of a real archive set on the slow machine. The first Io run should record it; more than 1 s per start is the brief's trigger for the size-and-mtime shortcut.
3. **Untested by design, as on #297 and #298:** the `main.rs` wiring (`_MAX_GB` parse, off with a helper socket, the hourly task), the background builder and its requeue, a socket Start's rename to `<work>/_tool` and its `EXDEV` fallback, root-owned files, and the lock. I read each; they match the brief. If finding 2 goes the way of (a), the socket decision at least becomes pinned.
4. **`docker cp` of `_diag` copies the whole folder.** Its size is job-controlled and `runner-cache/staging` is outside the cap. It is removed straight after the read and a job can already fill its own container's disk, so I am not asking for a change; the docs' disk-use section could say staging is transient.
5. **A-dup's two warns stand as follow-ups:** a third copy of the "sum file sizes" walk (`tree_bytes`, beside `package_cache::used_bytes` and `git_cache::maintenance::size`), and two near-identical `touch` helpers. A shared `tree::size` would fold the first.
6. **Environmental:** two load-sensitive timing tests in `gridops-core` and `gridops-api` fail in a full parallel workspace run and pass alone, in crates this branch does not touch. CI should confirm.
7. **Still open from A's round-3 note:** the follow-up issue for #298's package-cache integrity pass has no number yet, and the new docs section does not mention it; O may want to file it and link it.
