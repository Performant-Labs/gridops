# Handoff-S: Phase 9 - Playwright browser cache on the machine, verified by hash (#304)

**Date:** 2026-12-10
**Branch:** feat/304-playwright-cache (head 87d1013; brief at 8e0cd05)
**Issue:** #304
**Handoff-T reviewed:** docs/handoffs/0304-playwright-cache/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0304-playwright-cache/handoff-A.md (plan, round 2) and handoff-A-dup.md (diff gate)
**Handoff-F reviewed:** docs/handoffs/0304-playwright-cache/handoff-F.md
**Operator-facing report:** N/A. This is a Rust host-agent change with no rendered surface, so no HTML visual report is produced.

## A precondition
Confirmed. `handoff-A.md` (plan review, round 2) is PASS with 0 blocks and 5 warns. `handoff-A-dup.md` (the anti-duplication gate on the diff) is PASS, with one non-blocking warn (`BYTES_PER_GB` still lives in `runner_cache`).

## T precondition
Confirmed. `handoff-T-green.md` reports no blocking issues. Its one open item is AC6's literal clippy command. I resolved it below (the repository's own CI gate allows that lint).

## Browser-tool and visual-diff-tool preconditions
N/A. The project surface under audit is a Rust crate (`gridops-host-agent`), with no page, no UI and no screenshots. Pixel diffs and the HTML report do not apply. This is a spec and code audit only.

## Spec sanity check (run first)
- The issue's Design bullet names the manifest `<browser>-<revision>.manifest`. Engineering rule 2 of the same issue, and A's round-2 finding 1, say `.sha256`, like #299. A ruled on this and F followed it. The deviation is documented in handoff-F and is correct: it is the codebase's one suffix for verified records. Not a source-of-truth defect that needs a hold.
- AC6 quotes `cargo clippy --workspace --all-targets -- -D warnings`. On the toolchain the repository pins (rustc 1.98.1), that command fails on 7 errors that exist outside this change (details below). The repository's CI runs the same command with `-A clippy::unused_async_trait_impl`, and its comment says the lint is "allowed rather than rewritten". So AC6's wording is stale against CI, not a defect in F's work, and nothing upstream needs to change for this story to pass. I note it for O in the advisory notes. I am not holding the pipeline on it: no F, A, T, S cycle depends on it.

## Evidence I ran myself
All commands ran in the worktree under the run's build env and process guard, rustc 1.98.1.

| Check | Result |
|---|---|
| `cargo fmt --all --check` | clean |
| `cargo test -p gridops-host-agent` | every suite ok, 0 failed: lib 32, dispatch 8, docker_gitlab 11, docker_runtime 1+1+4, git_cache 9, package_cache 7, **playwright_cache 10**, **runner_cache 17 (unchanged file)**, version 1 |
| `cargo test -p gridops-api --no-fail-fast` (the one crate that depends on host-agent) | ok: 194 (4 ignored), 42, 156 |
| `cargo test --workspace` | one failure, in an untouched crate: `gridops-core` `fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` ("speed_check failed"), a timing test that ran while my other builds loaded the machine. Rerun alone, 3 of 3 passed (0.35 s each). `crates/gridops-core` is not in this diff, and `gridops-core` does not depend on the host agent. I treat it as a load-sensitive flake unrelated to #304. The other suites that ran were ok, and T-green and F both saw the whole workspace green. |
| `cargo clippy --workspace --all-targets --keep-going -- -D warnings` (AC6, literal) | FAILS: 7 errors, all `clippy::unused_async_trait_impl`, in `gridops-api` (3 sites), `gridops-host-agent` `helper.rs:188` and `native.rs:200`, `gridops-manager/src/main.rs:236`, `gridops-tart-agent/src/main.rs:448`. None of these files is in the diff (`git diff 8e0cd05..HEAD --stat` over those paths is empty). |
| The same with `-A clippy::unused_async_trait_impl` (the exact CI gate, `.github/workflows/ci.yml:192`) | clean, every crate and target, including every file this change touches |
| Playwright marker (spec: "check the marker name against Playwright's registry source") | confirmed in `playwright-core` 1.63.0, `lib/coreBundle.js`: `INSTALLATION_COMPLETE` at lines 32532 and 32710, `DEPENDENCIES_VALIDATED` at 33636, directory prefix `replace(/-/g, "_") + "-" + revision` at 32704. The agent's name rule `^[a-z_]+-[0-9]+$` fits that naming. Playwright swallows a failed write of `DEPENDENCIES_VALIDATED` (`.catch(() => {})`), so a root-owned 0755 copy is harmless to a non-root job. |
| Refactor fidelity | I diffed the old `runner_cache/mod.rs` copy/verify/harvest region against `verified_tree.rs`: the only differences are the added `skip` parameter, `pub(crate)` visibility, and `copy_checked`/`verify_entry` passing `&[]`. `runner_cache` passes `&[]` to `stage_harvest`, so its manifests stay byte-identical. No `pub` item of `runner_cache` was removed (only `pub(crate)` ones moved). `tests/runner_cache.rs` has no diff. |
| Hygiene | No `TODO`/`FIXME`/`dbg!`/`println!`/`unwrap()`/`expect(`/`unsafe`/`#[allow` in `playwright_cache.rs` or `verified_tree.rs`. No change to any `Cargo.toml` or `Cargo.lock`. No stray files in the diff outside `crates/`, `docs/` and `CHANGELOG.md`. The worktree was clean before this handoff. |

## Spec compliance

### Acceptance criteria
| AC | Requirement | Compliant | Evidence |
|---|---|---|---|
| 1 | Setting unset: `docker create` arguments unchanged | YES | `a_github_runner_gets_only_the_playwright_mount_and_variable`: the cached Start minus its own pairs equals the plain Start; the added pairs equal `runner_args`; GitLab gets none. `enabled()` is true only for `Some("on")` (unit test). Read: `main.rs` `playwright_cache()` returns `None` unless it is on. |
| 2 | Changed file: evicted, not copied; good entry copied with the marker | YES | `prepare_copies_only_browsers_that_match_their_manifest`: a one-byte change and a manifest-less entry are both evicted (with manifest) and not copied; the good entry is copied identically, links kept as links, `INSTALLATION_COMPLETE` a regular file in the copy. |
| 3 | Harvest stores only marked installs with a verifying manifest; partial ignored and removed | YES | `cleanup_harvests_only_complete_browsers_after_the_container_is_removed`: three complete installs stored (one whose marker appears only as the container ends, so harvest is after `docker rm`), the partial one not, the folder removed, and the next Prepare copies all three (so their manifests verify). `DEPENDENCIES_VALIDATED` is left out of copy and manifest. |
| 4 | Harvest refuses absolute symlink, escaping link, FIFO, off-pattern names | YES | `harvest_refuses_escaping_links_special_files_and_names_off_the_pattern`: all refused whole, plus a symlink or folder as the marker, a top-level link, and ten bad names. The store holds exactly the two good installs and their manifests. I read `browser_name` (hand-written, `split_once('-')`, so `chromium-headless-shell-1300` is rejected correctly), `complete_installs` (`is_real_dir` plus `symlink_metadata(...).is_file()`) and `copy_tree`/`stage_harvest` (no link followed; absolute refused; `link_out_of` on the staged copy; FIFO is the final `else`). |
| 5 | Cap evicts oldest-harvested first, never outside `playwright-cache/`; 30-day expiry | YES | `over_the_cap_...` (harvest order disagrees with folder mtime order on purpose; 3 MiB decoys in a running runner's folder, staging, and the other three caches stay untouched) and `the_pass_evicts_damaged_unrecorded_and_expired_browsers` (31 days evicted, 29 days kept even with a 40-day-old folder mtime). The cap measures `tree_bytes(store/)` only, and orders by the manifest's mtime. |
| 6 | Clippy and workspace tests pass; docs section | YES (see note) | Workspace tests: green on the crates this change can affect (above). Clippy: the repository's CI gate passes (above); the literal command fails only on 7 pre-existing errors, in files outside this change, that CI deliberately allows. `docs/fleet-agent.md` gains "Playwright browser cache" (line 792) with the setting, how runners use it, the layout, how to turn it on, integrity and trust, the hourly pass and expiry, and disk use. Anchors (`#trust`, `#runner-cache`, `#disk-use-of-the-browser-cache`) resolve. |

### Design and Engineering rules
| Item | Compliant | Notes |
|---|---|---|
| Setting, default 10 GB, warn-and-default, off by default, off with `GRIDOPS_AGENT_HELPER_SOCKET` plus a warning | YES | `main.rs` `playwright_cache()` mirrors `runner_cache()` line for line, and `max_gb` warns and defaults on an unparseable or overflowing value. Read, not tested (as on #297 to #299). |
| Layout `store/`, `runners/<env>` (0777), `staging/`, `removing/`, one filesystem, manifest `.sha256` | YES | Rule 2 and A finding 1 followed. No second `BYTES_PER_GB`. |
| Runner gets `PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright` and a per-runner `--mount type=bind` | YES | `runner_args`. GitHub only (`start_runner` is the GitHub path; Prepare filters `!is_gitlab()`). A socket runner gets the same. |
| Prepare copies verified entries, evicts mismatched or manifest-less ones; Start only mounts and never fails over it | YES | `fill_runner_folder`, `start_args` (a folder it cannot make is logged, and the runner gets no arguments). |
| Harvest after `docker rm`, before `remove_shared_folders`; copy then rename; never the job's own directory | YES | Cleanup arm; `harvest` stages outside the lock and takes the exclusive lock only for `place_harvest`. |
| No shared writable directory between jobs | YES | One folder per runner. |
| Hourly pass: hash-mismatch, no-manifest, expired, over-cap, orphan folders (`docker ps -a`), orphan manifests, stale staging | YES | `check_playwright_cache` plus `verify_and_expire`, `enforce_cap`, `move_stale_runner_folders_aside`. |
| No `.used` file; Prepare records no use | YES | Nothing written on copy. Expiry by the manifest's mtime. |
| Rule 1: one verified-tree module, no copies, no logging inside, parameters not a trait | YES | `verified_tree.rs` (crate-private) plus helpers in `tree.rs`. Each helper has one definition (A-dup finding 1, and I confirmed the diff). |
| Rule 3: seams (`with_playwright_cache` `#[must_use]` in its own `impl`; `check_playwright_cache` beside `check_runner_cache`; one `owned_environments`; roots passed as a slice) | YES | `remove_runner_folder` gained a `cache` name for its warning, which is the one change A finding 3 allowed. |
| Rule 4: locks (shared per entry, exclusive for evict, harvest rename and move-aside; fixed order; no pass takes both) | YES | Reviewed for lock-upgrade deadlock: none (the shared guard is dropped before every `writing()`). Eviction re-checks the entry's dev/inode under the exclusive lock. |
| Rule 5: image override documented | YES | Docs, CHANGELOG and the `runner_args` doc comment. |
| Rule 6: hand-written name check, marker as a regular file via `symlink_metadata` | YES | No `regex` dependency. |
| Rule 7: one `max_gb`; own hourly task | YES | `max_gb`, `check_playwright_cache_hourly`. |
| Rule 8: docs, settings rows, `STATE_DIR` row, disk-use worst case, `main.rs` module doc, CHANGELOG | YES | Four caps (20 + 30 + 10 + 10 GB), plus one store copy of each of the two per-runner caches per running GitHub runner. |

## Quality audit
| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP surface. The crate's public API gained only `playwright_cache::*`, `DockerRuntime::with_playwright_cache` and `docker::check_playwright_cache`, matching the brief's names. |
| Error handling | PASS | A cache failure is logged and the runner goes on; Cleanup never fails over the cache; `enabled()`, `max_gb` and the state-dir lookup never stop the agent. |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | A: PASS (plan and diff). No quality finding conflicts with A. |
| Code organization | PASS | One module for what is Playwright-specific, one neutral shared module, free helpers in `tree.rs`; dependency direction `playwright_cache` -> `verified_tree` -> `tree`, `docker.rs` -> `playwright_cache`, and no cache imports the other. |
| Security | PASS | Untrusted job output is handled as the spec requires (no link followed, absolute and escaping links refused, FIFOs refused, name and marker checks, copy into agent-owned staging). The trust note in the docs says plainly that the manifest does not protect against a job that plants content before harvest. |
| Performance | PASS (advisory) | Hashing runs in `spawn_blocking`. `evict()` calls a synchronous `remove_dir_all` from async code under the exclusive lock, as #299's `evict` does; with a browser of a few thousand files this is short, and it matches the existing pattern. Lock waits are bounded at "one entry's copy", documented and not measured on the lossy host's disk (F's Known issues; A finding 4). |
| Visual regression | N/A | No rendered surface. |
| Naming consistency | PASS | The setting, module, types and log prefix (`Playwright cache:`) follow the brief and the other caches. `.sha256` suffix per A finding 1. |
| Test quality (`testing/test-quality.md` §7) | PASS | See below. |

### Test-quality audit
`tests/playwright_cache.rs`, 10 tests (1,340 lines including a stand-in `docker` and fixtures).
- **One behavior, fails for the right reason:** each test maps to one acceptance criterion or one Design rule. T-red ran 22 mutations of a stub implementation and each was caught by the intended test. T-green's spot check of "any name accepted, marker ignored" failed exactly 2 of 10. I read the AC1, AC2 and the setting tests in full: they assert outcomes (the `docker create` argument list, the store and runner-folder contents, mode bits, manifests), not call structure.
- **Cheapest sufficient tier:** one unit test (the setting and its default, a pure function) and nine integration tests through the stand-in `docker`. Harvest and Prepare have no public entry point, so integration is the cheapest tier that can see them. No browser or UI tier is needed.
- **Proportionality:** a feature story with six criteria has ten tests, with no fan-out. Failed Start, the orphan-folder rule and the both-caches case each guard one distinct behavior. Nothing to delete or merge.
- **Smells:** no assertion-free, tautological, unreachable or mock-shaped test. `assert_eq!(DEFAULT_MAX_GB, 10)` pins a constant the spec states, and sits in the same test as the `enabled` cases. It is weak but harmless, and not worth a finding.
- **Gap, accepted:** `main.rs` (`max_gb`, off with the helper socket, the hourly task) has no tests, as on #297 to #299 (T-red and T-green both said so). I read it against `runner_cache()` and it is correct.

## Scope check
F delivered the brief's scope and no more. The diff touches only: the new `playwright_cache.rs` and `verified_tree.rs`, the code moved out of `runner_cache/mod.rs` and into `tree.rs`, the `docker.rs` and `main.rs` seams the brief names, `lib.rs`, `docs/fleet-agent.md`, `CHANGELOG.md` and the new test file. There is no new dependency and no drive-by edit of other areas. The one signature change to a shared helper (`remove_runner_folder` taking the cache's name for its log line) is the one A finding 3 asked for. Nothing under-delivered: every item of Design and rules 1 to 8 is implemented, and every AC has a test or doc evidence.

## Verdict

PASS — all acceptance criteria met, spec-compliant, quality acceptable. Ready for O to commit.

## Advisory notes
1. **AC6's wording is stale against CI (for O or the operator).** The literal `cargo clippy --workspace --all-targets -- -D warnings` fails on rustc 1.98.1 because of 7 `clippy::unused_async_trait_impl` errors in files #304 does not touch; `.github/workflows/ci.yml:192` runs it with `-A clippy::unused_async_trait_impl` on purpose. Changing the criterion text to match CI is optional. No follow-up code change is needed for this story.
2. **`gridops-core` timing test.** `classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` ("speed_check failed") failed once under load in a full `cargo test --workspace` run beside other builds, and passed 3 of 3 alone. It is outside this change. If it recurs in CI it deserves its own issue.
3. **`BYTES_PER_GB` still lives in `runner_cache`** (A-dup finding 4); `package_cache` keeps its own copy. A neutral home would be tidier, but the brief said "no second `BYTES_PER_GB`", so F's choice was right for this slice.
4. **Lock fairness is documented, not measured.** Tokio's `RwLock` is write-preferring, so a Start can wait behind a queued eviction or harvest rename plus at most one in-flight entry copy, all within Start's 30 s deadline. This is worth checking on the lossy host's disk after the first rollout.
5. **Prepare copies the whole store into every runner.** With a store of several browsers, each Prepare costs a copy of all of them, and Playwright's own GC inside the runner's folder may delete the ones its version does not use. The copy cost is named in the brief and docs (the disk-use worst case). Playwright's install-time browser GC is only in `decisions.md`, not in the docs; it acts on the runner's own copy, never on the store, so it costs a later re-download at worst. A per-job selection would need Playwright's version, which the agent does not know, so this is a design limit and not a defect.
