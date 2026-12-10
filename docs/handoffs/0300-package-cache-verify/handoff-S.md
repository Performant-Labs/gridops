# Handoff-S: Phase 8 - Integrity pass for the package cache (npm verify, Cargo crate checksums)

**Date:** 2026-12-10
**Branch:** feat/300-package-cache-verify
**Issue:** #300
**Handoff-T reviewed:** docs/handoffs/0300-package-cache-verify/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0300-package-cache-verify/handoff-A.md (round 2, PASS) and handoff-A-dup.md (PASS)
**Handoff-F reviewed:** docs/handoffs/0300-package-cache-verify/handoff-F.md
**Operator-facing report:** N/A (no visual surface: a host-agent background task with no UI)

## A precondition
Confirmed. A returned PASS on the plan in round 2 (0 block, 6 warns; round 1's BLOCK is resolved by the amended brief), and A-dup returned PASS on the diff (2 warns, both "none needed" or optional follow-up).

## T precondition
Confirmed. T-green reports "Blocking issues: None". Its one advisory (a `gridops-core` speed test that fails under host load) is covered under AC7 below.

## Visual-diff-tool precondition (visual / web projects only)
N/A. The change has no rendered output. The Browser-tool and Visual-diff-tool preconditions do not apply, and no HTML report is owed (the role asks for it on visual audits only).

## Preview / spec sanity check
The brief is the spec. I found no defect that holds up the pipeline. The brief's one soft spot is that its warn line asks for "exit code and the tail of stderr", while `docker()` does not return the exit code (A's round-2 warn 6 said so). That is a detail, not a defect of the source of truth, and it is handled under "Spec compliance". No ADVISORY-HOLD.

## Visual diff results (visual / web projects only)
N/A.

## What I checked beyond the tests (Tier 3 evidence)
T's open advisory was "not run against real Docker or the real pl-runner image". The pl-runner image (`harbor.performantlabs.com/performantlabs/pl-runner:1.70.4`) and Docker 29.10.1 are on this host, so I ran the pass's real commands in scratch directories under `/tmp` (all removed afterwards; nothing in the worktree):

1. **Real `npm cache verify` with F's exact flags.** `docker run --rm --pull=never --network none --cap-drop ALL --cap-add DAC_OVERRIDE --cap-add FOWNER --entrypoint npm --name … --mount type=bind,source=<dir>/npm,target=/c/npm <image> cache verify --cache /c/npm`, as root (npm 11.19.0), on a cache I filled with `npm cache add` and then corrupted. Exit 0. The output said `Corrupted content removed: 1`, `Content garbage-collected: 1`, and the content folder was empty afterwards. So the hardening does not stop npm, and the verify does what the brief says.
2. **Real deletion container with F's exact flags.** `--entrypoint rm --mount type=bind,source=<dir>/cargo,target=/c/cargo --workdir /c/cargo <image> -rf -- <relative paths>` on a root-owned tree that held a read-only (0555) source subfolder and a symlink to a folder inside the mount. Exit 0. The `.crate`, the `.cargo-ok`, the source folder and the link were gone. The folder the link pointed at (and its `canary` file) and an unrelated source folder were untouched. So `rm` resolves through PATH, `--workdir` makes the relative paths work, `rm -rf` does not follow the link, and the agent's user does not need to own anything.
3. **Real Docker semantics behind the Start cut-off.** A SIGKILLed `docker run` client (what `kill_on_drop` does) leaves the container running; `docker rm -f <name>` then removes it. `docker rm -f` on a missing name exits 0 on this Docker (F tolerates both that and the "No such container" error). This confirms the premise of the `select!` design and of AC5.
4. **`cargo.rs` against a real Cargo home.** I built a scratch crate under `/tmp` that `#[path]`-includes the worktree's `cargo.rs` unchanged and ran `evictions` on `~/.cargo` (cargo 1.98.1; 330 crates, real sparse-index `.cache` files, the lockfile's `sha2`/`serde`/`serde_json`). Result: **0 evictions**, so no false positives and the parser reads the real on-disk format. On a copy I appended bytes to `serde-1.0.229.crate` (`hash-mismatch`, `.crate` and source), deleted a `.crate` and kept its source (`orphan-src`), and deleted the index folder `.cache/ae` (every crate under it: `no-checksum`, `.crate` and source). All three were found, and nothing else was.
5. **`cargo test -p gridops-host-agent --locked --test package_cache`** at HEAD: 16 passed, 0 failed (3.7 s). The worktree was clean afterwards.

## Spec compliance
Issue #300's body (via `brief.md`) is the spec.

| Requirement | Checked | Compliant |
|---|---|---|
| AC1: a `.crate` whose SHA-256 differs from its index `cksum` is deleted with its `src`; a good one and its `src` are kept (fixture in Cargo's real format, pure decision) | `a_crate_that_does_not_match_its_index_checksum_is_evicted_with_its_source`; the fixture covers `-<digit>` names, `-` in versions, mixed case, the `2/` and `3/x/` index layouts, decoy versions. Plus my real-home run (item 4). | YES |
| AC2: an orphaned `src` is deleted; a symlink at an entry level is never followed | `an_orphaned_source_is_evicted_and_links_are_never_followed`: links to folders, FIFO, link to FIFO, and a linked source folder. Code read: `symlink_metadata`/`DirEntry::file_type` only, `is_real_dir` on every folder on the path, `valid()` refuses `..`, `/`, empty and NUL. | YES |
| AC3: nothing happens while a runner container runs | `the_pass_does_nothing_while_a_runner_runs` (no `run` of either container, nothing deleted) and the pure `no_runner_running`. The listing is the same `docker ps -q --no-trunc --filter label=…` as the size check, taken under `checking()`. | YES |
| AC4: `npm cache verify` is invoked with the cache mounted; failure is logged without failing the agent | Pure `npm_verify_args` test and the stand-in test (named container, `--rm`, no runner label; `npm-mode=fail` gives a WARN with npm's stderr and `Ok`). Real run in item 1. | YES |
| AC5: a Start during `npm cache verify` gets the lock within 5 s; the container is removed with `docker rm -f` | Two tests: the Start during the verify, and A's warn 1 window (a Start that waits while the pass lists the runners before npm). Code read: `starting()` calls `notify_waiters()` before it waits for the read lock; the pass makes and `enable()`s its `Notified` before `checking().await`, polls it after the listing and after the Cargo deletion, and `select!`s on it (biased) during npm, then `docker rm -f`. T's mutations M1 to M4 each fail the matching test. Real Docker in item 3. | YES |
| AC6: the deletion container gets the list as separate arguments after `--`, `--mount type=bind`, hardening flags | `the_pass_deletes_its_evictions_in_one_hardened_container_after_a_double_dash` (one `run`, `rm` entrypoint, no `-c`, no `-v`, `--workdir`, `.cargo-ok` before its folder, no runner label). Real run in item 2. | YES |
| AC7: clippy and workspace tests pass; docs describe the pass, including that a Start cuts an npm verify short | Clippy and fmt clean (T, F). Host-agent tests all green. Docs: new "Integrity pass" subsection and a "Trust" sentence, both accurate against the code (re-hash under the lock, `.cargo-ok` first, a Start cuts npm short, a Start before npm puts it off). **One `gridops-core` test fails in a full workspace run, see below.** | YES, with the caveat below |
| Code layout: Cargo code in `src/package_cache/cargo.rs` (no rename); `no_runner_running` shared with `should_empty`; `verify_package_cache` directly after `remove_package_cache_leftovers`; one call in `check_package_cache_hourly`, only on `Ok(false)`, no new task; no new dependencies | Diff read. `Cargo.toml` and `Cargo.lock` have no diff. `add_package_cache` is unchanged. | YES |
| Deletion: one throwaway container per pass, `cache.image()`, bind mount, hardening, no runner label, shared helper in `docker.rs` also used by `remove_shared_folder` | `throwaway_run` is used by the deletion container, the npm container and `remove_shared_folder`. The args `remove_shared_folder` builds are byte-for-byte what they were on 66e044a (I compared them). | YES |
| Logging: every line starts with "Package cache …"; info for each eviction, a cut-short verify and the summary; debug for a skipped pass and a clean pass; warn for a failed verify | Read in `docker.rs`. The one line that does not start with "Package cache" is in `main.rs` ("Could not verify the package cache …"), which the brief asks to log "the same way" as the size check's error, so it follows that precedent. | YES, with two small deviations below |

**Deviations, none blocking:**
- **The failed-verify warn has no exit code, and it carries npm's whole stderr rather than a tail.** The brief asks for both. `docker()` does not return the status, and F declined to change that shared function's error message. This is what A's round-2 warn 6 and T's contract settled on, and F states it openly. Real npm failures put their reason in stderr. Adding the status to `docker()`'s one `ensure!` would be a small follow-up if the operator wants the code.
- **A pass put off because a Start is waiting is logged at info,** where the brief names debug for a skipped pass (no image, runner running). It is a different cause and a rare one, so info is defensible. It is also not noisy: at most once an hour.
- **A Start that arrives after the listing also puts off the Cargo deletion,** not only npm. The brief only bounds npm; this makes a Start wait less, and a bad crate waits an hour. F documents it, and the docs say so.

**Pre-existing failure behind AC7.** In a full `cargo test -p gridops-core --lib --locked` run on this host I got 436 passed, 1 failed:
`fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`
(a 50 ms wall-clock write-lock check, compiling 200 regexes in a debug build). F and T saw the same failure, and passed it alone 3 of 3 times. Nothing in `crates/gridops-core`, `Cargo.toml` or `Cargo.lock` differs from 66e044a, and `gridops-core` does not depend on the host agent, so the binary under test is identical to master's and the failure cannot come from #300. A rework of this slice would not touch it (and the brief keeps the slice inside `package_cache`). I am not holding #300 for it. I could not find an existing issue for it. The pull request's CI is the arbiter.

## Quality audit
| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP or protocol surface. |
| Error handling | PASS | A failed npm verify or deletion is logged and the pass answers `Ok`. The pass answers `Err` only when the walk's thread or the `docker ps` listing fails, and `main.rs` logs that at warn. An unreadable, linked or FIFO entry is a `no-checksum` eviction or a skip, never an error. `remove_container` treats "missing" and "already in progress" as done. |
| UI/UX match to spec | N/A | |
| Accessibility | N/A | |
| Architecture gate | PASS | A round 2 PASS (6 warns folded in by F: all but warn 3's test pin and warn 6's exit code are implemented as A suggested); A-dup PASS. No conflict between my findings and A's verdict. |
| Code organization | PASS | Pure and filesystem code in `package_cache/cargo.rs` and `package_cache.rs`; Docker code in `docker.rs`; dependencies still point `docker` to `package_cache`. No TODO, `dbg!`, `println!`, `unwrap`, `expect` or `#[allow]` in the diff. |
| Security | PASS | Untrusted-tree handling is sound on reading: no-follow walk; exact levels only; open with `O_NONBLOCK`, then type and `(dev, ino)` checked on the open handle (a swapped-in FIFO or link is never read); bounded index read (64 MiB); `--` before the paths, `--mount type=bind`, no `sh -c`, no runner label, hardening flags; a re-hash under the lock after no runner is confirmed. `O_NONBLOCK` is 0o4000 on Linux x86_64 and aarch64, the agent's two architectures. See advisory 3 for one hardening gap. |
| Performance | PASS | The hash walk runs on a blocking thread outside the lock. Lock hold: seconds for Cargo, and a Start cuts npm short. The deletion list is bounded at 256 KiB of path text per pass. |
| Visual regression | N/A | |
| Naming consistency | PASS | `verify_package_cache`, `no_runner_running`, `npm_verify_args`, `throwaway_run`; "Package cache" log prefix; reasons `hash-mismatch`, `no-checksum`, `orphan-src` as the brief names them. |
| Test quality (`testing/test-quality.md` §7) | PASS (one optional delete/merge) | 9 new tests for 6 behavioral criteria plus the two Start-signal directions: proportionate for a feature story. Each names one behavior and fails for its own assertion (T's RED, with 16 mutations in T-red, plus a 2-mutation re-check in T-green that turned 4 tests red). One extended stand-in, no second one. They assert effects (files deleted, lock time, container removed, WARN record) and the argument shape the brief itself specifies; the time bounds (5 s against a 20 s verify) leave a wide margin. See advisory 1 for one duplicate-signal test. |

## Scope check
F delivered the brief's scope and nothing else: `cargo.rs` (new), `package_cache.rs`, `docker.rs`, one match in `check_package_cache_hourly`, `docs/fleet-agent.md`, and T's tests in `tests/package_cache.rs`. No new dependency, no change to `add_package_cache`, `gridops-core`, `Cargo.toml` or `Cargo.lock`, and no new task. The `remove_shared_folder` refactor is the one the brief names. The 256 KiB bound on the deletion list is an addition the brief does not name, but it keeps the pass inside `E2BIG`, it is one container still, and F states it.

## Verdict

PASS — all acceptance criteria met, spec-compliant, quality acceptable. Ready for O to commit.

The real-Docker and real-Cargo-home checks I ran close T's open advisory ("not run against real Docker or the real pl-runner image"). Two items need O's eye before the pull request: the pre-existing `gridops-core` failure under AC7 (CI decides) and advisory 1 (an optional test deletion).

## Advisory notes
1. **Optional "delete or merge" (test-quality §6, duplicate signal):** `no_runner_runs_only_when_the_listing_names_no_container` (`crates/gridops-host-agent/tests/package_cache.rs:1385-1395`) asserts the idle, blank-line and busy cases of `no_runner_running`. Today `the_cache_is_emptied_only_when_over_the_limit_and_no_runner_runs` (`:469-489`) pins the same three cases through `should_empty`, which calls it, and no AC asks for a unit test of the function. It fails only when that test and the pass test also fail. I did not make it a REWORK: it is 11 lines, it hides no regression, and it is the only direct pin on `no_runner_running` if `should_empty` is later refactored not to call it. If O wants the rubric applied to the letter, it is a test-only deletion for T.
2. **The warn line has no exit code** (see "Deviations"). If the operator wants it, add the status to `docker()`'s `ensure!` message in a follow-up; every `docker()` caller would then show it.
3. **The roots `cargo/` and `npm/` themselves are not `symlink_metadata`-checked.** The walk checks every level below `cargo/`, but the cache's own root and the two folders are made by #298 and used as bind-mount sources. A job could replace `cargo/` with a link to another folder on the host, which Docker would resolve when it mounts it; the walk would then evict `registry/cache/…` and `registry/src/…` entries it finds there. I did not test this. It sits inside the docs' stated trust model (cached machines run jobs that are all trusted to the same degree, and jobs on a machine that shares the Docker socket can already reach the whole host), and the entries the walk can reach are limited to those two path shapes. A cheap guard would be `is_real_dir` on `home` at the top of `verify_package_cache`, as a follow-up and not for this slice.
4. **A pass put off by a waiting Start logs at info** (see "Deviations").
5. **Not covered by a test, reviewed by reading only:** the check-then-open race in the hashing walk (A warn 5), and the deterministic name of the npm container with its `rm -f` before `run` (A warn 3). Both are implemented as A suggested; I read them and found them correct.
6. **The `gridops-core` speed test is worth its own issue.** It reproduces in a full lib run on a busy host (F, T and S all saw it) and passes alone.
