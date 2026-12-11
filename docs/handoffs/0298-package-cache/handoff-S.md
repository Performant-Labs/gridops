# Handoff-S: Phase 8 - Shared host package cache (npm, Cargo) (#298)

**Date:** 2026-12-09
**Branch:** feat/298-package-cache (head a9c90e1; production and test code last changed at 9bc5626, F's implementation)
**Issue:** #298
**Handoff-T reviewed:** docs/handoffs/0298-package-cache/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0298-package-cache/handoff-A.md (up-front plan review) and handoff-A-dup.md (anti-duplication gate)
**Handoff-F reviewed:** docs/handoffs/0298-package-cache/handoff-F.md (and evidence.md)
**Spec:** the issue body, verbatim in docs/handoffs/0298-package-cache/brief.md
**Operator-facing report:** N/A (no visual surface; see below)

## A precondition
Confirmed: A returned PASS on the plan (0 block, 8 warn) and the anti-duplication gate returned PASS (2 warn). All eight plan warnings are addressed in the diff (checked below under "Spec compliance").

## T precondition
Confirmed: T-red PASS, T-green PASS, "Blocking issues: None". `git diff 9bc5626..HEAD` over `crates/`, `docs/fleet-agent.md` and `CHANGELOG.md` is empty, so what T verified is what is on the branch now.

## Visual-diff-tool precondition
N/A. This is a Rust CLI agent (`gridops-host-agent`) with no web or visual surface, so the browser-tool and visual-diff-tool preconditions, the pixel diff and the HTML report do not apply. The audit is spec compliance, test quality, final quality and security, from the diff and the source.

## Visual diff results
N/A (no UI).

## Spec compliance

Diff scope against base decc23d (no handoff files): `CHANGELOG.md`, `docs/fleet-agent.md`, `crates/gridops-host-agent/src/{docker,lib,main,package_cache}.rs`, `crates/gridops-host-agent/tests/package_cache.rs`. No `Cargo.toml` or `Cargo.lock` change. No existing test file is edited (0 removed lines under `tests/`).

### Design

| Requirement (brief) | Where | Compliant |
|---|---|---|
| Opt-in per machine with `GRIDOPS_AGENT_PACKAGE_CACHE=on`; unset or anything else is off and runner containers are created exactly as today | `package_cache::enabled` is `value == Some("on")`. `DockerRuntime::new` sets `package_cache: None`, and `add_package_cache` returns `Ok(None)` without touching `args`. Pinned by `only_the_exact_value_on_turns_the_package_cache_on` and by the plain-versus-cached comparison | YES |
| Only GitHub runner containers; not GitLab, not native | The block sits in the GitHub branch of `start`, after the `is_gitlab()` early return (docker.rs:150-153). Native runners go through `native.rs`, unchanged. `a_gitlab_runner_never_gets_the_package_cache` | YES |
| Read-write bind mount of `<state dir>/package-cache` at `/gridops-cache` | `--mount type=bind,source=<root>,target=/gridops-cache`, no `readonly`, never `-v` (the daemon would create a missing source as root, A warn 4) | YES |
| Agent creates `npm/` and `cargo/`, mode 0755, before the first runner uses it | `prepare()` on every cached Start, explicit 0755 after creation (umask-proof), existing folders kept, a file in a folder's place is an error. The stand-in records that both folders exist at `docker create` time | YES |
| `npm_config_cache=/gridops-cache/npm`, `CARGO_HOME=/gridops-cache/cargo`, `GRIDOPS_HOST_CACHE=on` | Exactly these three `-e` pairs, and the test asserts the set is exactly these three | YES |
| The whole `CARGO_HOME` moves (Cargo's lock files shared); toolchain stays on `PATH` and in `RUSTUP_HOME` | `CARGO_HOME` is the cache's `cargo/` folder root; nothing sets `RUSTUP_HOME` or `PATH`. AC5 asserts `.package-cache` lives in the shared `CARGO_HOME` | YES |
| No target directory, no sccache shared | Nothing else is mounted or set | YES |
| Trust: stated plainly in the docs | `### Trust` section, with the same-degree-of-trust rule, the Docker-socket reasoning, Cargo trusting an extracted source marked complete | YES |
| Disk: over `GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB` (default 30), emptied only when no runner container runs, checked hourly, refilled on demand | `check_package_cache` plus the hourly loop in `main.rs`. Default `DEFAULT_MAX_GB = 30`. Size is a whole-tree walk. Idle means an all-blank `docker ps -q --filter label=io.gridops.fleet.environment` listing | YES |
| Turning the setting off stops new mounts; the directory stays until removed by hand (documented) | With the setting off, `package_cache` is `None`, so nothing mounts. Docs: "The folder stays: remove `<state dir>/package-cache` by hand", with the `sudo rm -rf` caveat | YES |
| Keep the `DockerRuntime::start` change small and self-contained (#297 merges the same function) | A 5-line block plus one field and one initialiser line. The builder and helper live in a separate `impl DockerRuntime` block, so the shared spots are minimal | YES |

### Acceptance criteria

| AC | Evidence | Compliant |
|---|---|---|
| 1. Setting unset: `docker create` arguments exactly as before | The plain run's arguments are compared with the cached run's arguments minus the cache's own pairs (all before the image): they are equal. The untouched `docker_runtime.rs` and `docker_gitlab.rs` suites stay green. With the cache off, none of `/gridops-cache`, `package-cache`, `npm_config_cache`, `CARGO_HOME`, `GRIDOPS_HOST_CACHE` appears in the arguments and no folder is created | YES |
| 2. On: GitHub gets the mount and the three variables; GitLab does not | `a_github_runner_gets_the_package_cache_mount_and_variables_and_nothing_else`, `a_gitlab_runner_never_gets_the_package_cache` | YES |
| 3. Directories created when missing; a missing or unwritable state directory fails the start with a configuration error, no runner without its cache | `a_cached_start_creates_missing_folders_and_refuses_without_a_usable_state_dir`. `Failed{Configuration,false}` for a missing state dir (nothing created, no `docker create`) and for an unwritable one (ran here at uid 1001, not skipped). `create_folder` uses `DirBuilder::create`, never `create_dir_all`, so the state dir is never invented. The refusal comes from the runner Start, which `answer()` also logs at warn | YES |
| 4. The size check empties only when over the limit and no runner of the agent runs (test with a fake listing) | The pure decision `should_empty` is tested over fake listings (boundary `==` max, blank lines). `the_hourly_check_empties_a_full_cache_only_when_no_runner_runs` drives the real function end to end: no image known leaves it alone, under the limit leaves it alone with no Docker call, busy leaves it alone, idle empties through one throwaway container (`--rm`, `--network none`, the runner's image, `find /w -mindepth 1 -delete`) and leaves fresh 0755 folders | YES |
| 5. Real concurrency check | `two_cargo_fetches_sharing_the_runner_cargo_home_both_succeed`: two real concurrent `cargo fetch` processes with the `CARGO_HOME` taken from `runner_args()` and mapped to the host path, against an offline local registry (12 crates of 40 files), so no network. Both succeed, one extraction folder is shared, and `.package-cache` is in the shared root | YES |
| 6. `cargo clippy --workspace --all-targets -- -D warnings` and the workspace tests pass | T reproduced F's numbers with CI's exact command (`.github/workflows/ci.yml:192`, including `--locked` and `-A clippy::unused_async_trait_impl`) and `cargo fmt --check`. The host-agent suite is green: package_cache 7/7, and the rest as before. `cargo doc -D warnings` has one pre-existing error (dispatch.rs:125), outside this diff and not run by CI | YES (T-verified; I did not repeat Tier 1 or 2) |
| 7. `docs/fleet-agent.md` documents the feature, the trust caveat and the setting | New `## Package cache` section: what is shared, turning it on (systemd drop-in), concurrent jobs, trust, disk and cleanup, the `GRIDOPS_HOST_CACHE` signal with an example step. Two rows in the settings table. State-dir row updated | YES |

### A's plan warnings, as built

| A warn | Built as |
|---|---|
| 1. Emptying as root-owned files | Rename aside under the lock, fresh folders, then the existing `remove_shared_folder` with the remembered image (called, not copied). Leftovers `package-cache.emptying-*` are retried at the next check. Not `remove_tree`, not `std::fs` |
| 2. Pure versus Docker split | `package_cache.rs` has no Docker import; `docker.rs` imports it. The dependency runs `docker` to `package_cache` only |
| 3. Seam | `DockerRuntime::with_package_cache`; `new(network, socket)` unchanged |
| 4. `--mount` | Yes |
| 5. Refusal on every cached Start | Yes: `NotFound` and `PermissionDenied` give `Configuration, false`; other IO errors give `Runtime, true`. The Runtime mapping is read only (no test), and matches A's split |
| 6. Process, lock, listing scope | Wired only in `serve`'s in-process runtime; with `GRIDOPS_AGENT_HELPER_SOCKET` set, one warning and the cache stays off, so `HelperRequest` is unchanged. One `RwLock` is shared by Start (read, held to the end of `start`) and the check (write, across `docker ps` and the rename aside). This is a deliberate deviation from A's "one `Mutex`" wording, explained in F's handoff, and it is sound. The listing scope is recorded in F's handoff, the docs and the doc comment |
| 7. Setting parse | A pure `enabled`; `_MAX_GB` through one `env_value` helper (only read when the cache is on); GB to bytes in one place |
| 8. Docs and lists | `main.rs` doc comment, state-dir row, CHANGELOG `Unreleased` / `Added`, and a section separate from #297's |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP, protocol or helper change. `HelperRequest`, `AgentOperation`, the journal and `gridops-core` are untouched |
| Error handling | PASS | Cache problems refuse the Start with the right code and retryability, or only warn (startup `prepare`, the hourly check). They never end `serve`. An invalid `_MAX_GB` is a startup error naming the variable, as the sibling agents do. `move_aside` followed by a failed `prepare` leaves the root missing until the next Start recreates it or refuses cleanly (T noted this; low risk) |
| UI/UX match to spec | N/A | No UI |
| Accessibility | N/A | No UI |
| Architecture gate | PASS | A: PASS (0 block, 8 warn, all addressed). A-dup: PASS (2 warn, accepted: the `env_value` copy of the tart agent's, and the `host_runtime_with` seam). No conflict between my findings and A's verdict |
| Code organization | PASS | Small functions, doc comments say why, no dead or commented-out code, no TODO or `dbg!`, no `unwrap`, `expect`, `panic` or `unsafe` in the new production code. Lock guard is bound to a named variable (`_package_cache`), so it lives to the end of `start` |
| Security | PASS | Opt-in on exact `on`. The shared-write risk is the brief's stated trade-off, documented plainly (planted content, Cargo trusting an extracted source, the moved `cargo install` tools and `credentials.toml`, non-root images). Emptying uses a networkless, cap-dropped throwaway container with `--pull=never`. No secrets handled or logged. `GRIDOPS_HOST_CACHE` carries nothing sensitive |
| Performance | PASS | The size walk runs on a blocking thread, hourly. Under the limit makes no Docker call. Start takes the lock shared, so concurrent Starts do not serialise. The check's write lock is held only across `docker ps` plus one rename |
| Visual regression | N/A | No UI |
| Naming consistency | PASS | `GRIDOPS_AGENT_*` for agent settings, `GRIDOPS_HOST_CACHE` job-facing (as A said), `package_cache` / `with_package_cache` match `with_git_cache`'s sibling shape. The brief's names (`/gridops-cache`, `npm/`, `cargo/`) are exact |
| Test quality (`testing/test-quality.md` §7) | PASS | See below |

### Test quality (`testing/test-quality.md` §7)
Seven tests in a new `tests/package_cache.rs` for a feature with five testable ACs: proportionate, with no edits to the neighbouring test files (which keeps the #297 merge clean).
- `only_the_exact_value_on_turns_the_package_cache_on` (unit, one behavior; the off-values list is the exact-match rule, not padding).
- `the_cache_is_emptied_only_when_over_the_limit_and_no_runner_runs` (unit over fake listings; guards the decision at its boundary; T showed removing the "no runner" half fails it).
- `a_github_runner_gets_..._and_nothing_else` (integration through a stand-in `docker`; asserts the observable `docker create` arguments, not internals).
- `a_gitlab_runner_never_gets_the_package_cache` (a distinct negative case on a distinct code path).
- `a_cached_start_creates_missing_folders_and_refuses_without_a_usable_state_dir` (AC3; folder modes, recreation, the preserved file, the two refusals).
- `the_hourly_check_empties_a_full_cache_only_when_no_runner_runs` (AC4 end to end).
- `two_cargo_fetches_sharing_the_runner_cargo_home_both_succeed` (AC5; real cargo, offline).

Each can fail for the right reason: T-red recorded eight mutations caught against a minimal implementation (`-v` mount, emptying while busy, `std::fs` delete, `create_dir_all`, top-level-only size, arguments after the image, GitLab gets the cache, wrong Cargo home), and T-green re-ran the "emptying while busy" mutation against the real implementation (2 of 7 failed). Smells: no assertion-free or tautological tests, no snapshot-everything, no coverage padding.

Findings, none blocking (no "delete or merge" finding):
- `the_hourly_check_empties_...` walks five states in one test. It overlaps the pure decision test only on "busy means no", which is the wiring check (listing to decision to emptying) at a different tier. Splitting it would add setup, not signal. Left as is.
- AC5's test cannot distinguish "whole `CARGO_HOME`" from "only `registry/` and `git/`" on one host, because it runs both processes on one host regardless. It guards the design's premise (Cargo's own lock in the one shared root, both fetches succeed, one extraction) and the `runner_args()` to `prepare()` mapping. That is what the AC asks for, so it stands.

## Scope check
F delivered the brief's Work list and nothing beyond it: the `docker.rs` change, the new `package_cache.rs`, the `main.rs` wiring, the docs section, the settings rows, plus the CHANGELOG entry and `main.rs` doc comment A warn 8 asked for. No over-delivery. Two choices go slightly past the brief and are within its intent: the `actions/setup-node` `cache:` example for the signal, and the non-root-image and moved-`CARGO_HOME` caveats in the trust section (A flagged these for O and S).

The rollout step (deploy to the lossy host, set the setting, measure a cold and a warm aftersight `npm ci`) is the operator's and is not part of this diff.

## Verdict

PASS - all acceptance criteria met, spec-compliant, quality acceptable. Ready for O to commit.

## Advisory notes
Non-blocking, for O and the operator.
1. **Non-root runner images.** The agent passes no `--user`, and the cache folders are 0755 and agent-owned. An image that runs jobs as another user (GridOps' own `gridops-ci-runner`, `USER runner`) cannot write them, and Cargo then fails on an unwritable `CARGO_HOME`. The brief prescribes 0755, and the docs say "Don't turn the cache on for machines that run such images", so this is documented rather than guarded. A follow-up could make the Start refuse or warn for such an image. Check which image a machine runs before turning the setting on.
2. **Size undercount fails safe.** `used_bytes` counts a folder the agent cannot read as empty. If a job's umask made some folder unreadable to `gridops-agent`, the disk limit would undercount and might not trigger. The failure direction is "not emptied", never "emptied under a job". Normal npm and Cargo writes are 0755 and readable.
3. **Persistent or always-busy machines never empty.** Every labelled runner container counts as running, GitLab ones included, so a machine that always runs a runner never has its cache emptied. F chose this over a `volume=` filter (a non-matching filter would empty the cache under live jobs), and the docs and the function's doc comment say so. The 30 GB limit is then advisory on such a machine.
4. **A state dir with a comma** would break the CSV `--mount` value (and a colon would break `remove_shared_folder`'s `-v`, which is existing behavior). Real state dirs (`/var/lib/gridops-agent`, `~/.gridops/host-agent`) have neither.
5. **Not covered by tests, reviewed by reading and found correct:** the `main.rs` wiring (helper-socket off switch, `_MAX_GB` parse, GB-to-bytes with `saturating_mul`, the hourly loop that skips the first tick), the Start/check `RwLock` (no nested acquisition, no lock-order cycle with `externals_lock`, no deadlock under tokio's fair queue), the `Runtime, true` mapping, and the log levels (debug for routine, info for emptying, warn for failures).
6. **Merge with #297.** The shared spots are the field and its initialiser, one block in `start`, the `serve` `_` arm and `host_runtime`, the `main.rs` doc comment, the settings table and the CHANGELOG `Added` list. Whichever PR merges second should reuse the `env_value` helper rather than add another, and `host_runtime_with` takes one `DockerRuntime`, so both builders chain on it.
7. **Windows** was not compiled (mode bits are `cfg(unix)`); it is not a deployment target.
