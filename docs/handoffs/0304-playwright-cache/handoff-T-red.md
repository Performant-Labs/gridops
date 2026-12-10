# Handoff-T-red: Phase 4 - Playwright browser cache on the machine, verified by hash (#304)

**Date:** 2026-12-10
**Branch:** feat/304-playwright-cache (head dd0f077; no production code yet)
**Brief / wireframe reviewed:** `docs/handoffs/0304-playwright-cache/brief.md` (amended at 8e0cd05), `handoff-A.md` (round 2), `decisions.md`. Wireframe: N/A (no UI).

## A precondition
Confirmed: A returned **PASS** on the plan in round 2 (dd0f077, `handoff-A.md`), with 0 blocks and 5 warns. The tests take A's warns as rulings on the brief:
- **Finding 1:** the manifest is `store/<browser>-<revision>.sha256`, not `.manifest`. One test helper (`store_manifest`) holds that path.
- **Finding 4:** no test asserts that Start never waits.
- **Findings 2, 3 and 5** concern code structure and log wording. They have no observable contract here, so they are left to S and the diff gate.

## Contract the tests fix (F must provide these names)
In Rust, a RED over new items starts as a compile RED (the #126, #297, #298 and #299 precedent). All names come from the brief's Engineering rules 2 and 3.

- `pub mod playwright_cache;` in `lib.rs`.
- `playwright_cache::enabled(Option<&str>) -> bool`: true only for `Some("on")`. `None`, `""`, `off`, `ON` and `1` are off.
- `playwright_cache::DEFAULT_MAX_GB == 10`.
- `playwright_cache::PlaywrightCache`:
  - `new(state_dir: PathBuf, max_bytes: u64)`, with root `<state_dir>/playwright-cache`;
  - `runner_args(&self, PreparedEnvironmentId) -> Vec<String>`.
  - The tests never clone it; they build a second one over the same state dir where they need one.
- `DockerRuntime::with_playwright_cache(self, PlaywrightCache) -> Self`.
- `gridops_host_agent::docker::check_playwright_cache(&PlaywrightCache)`: a free `async fn` (the hourly pass) returning `Result<_, E: Debug>`. It must finish its removals before it returns.
- There is no public `harvest`. Every store entry in the tests comes from a real Start, then the job writing into the runner's folder, then Cleanup (`harvest_through_cleanup`). The tests never write a manifest, so they fix its location and meaning but not its text. The one exception: the chromium manifest must contain `INSTALLATION_COMPLETE` and must not contain `DEPENDENCIES_VALIDATED`.

**On-disk layout the tests read or write** (brief rule 2, A finding 1):
- `playwright-cache/store/<browser>-<revision>/`, with `store/<browser>-<revision>.sha256` beside it. Harvest time is the manifest's mtime.
- `playwright-cache/runners/<environment uuid>/`: mode 0777, mounted with `--mount type=bind,source=…,target=/gridops-playwright` (read-write), plus `-e PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright`. A folder's age is its own mtime.
- `playwright-cache/staging/`: the cap test puts a fresh 3 MiB folder there, and it must not count toward the cap.

## Tests authored
All 10 tests are in one new file, `crates/gridops-host-agent/tests/playwright_cache.rs`. It has its own stand-in `docker`, copied from `tests/runner_cache.rs`, so the two files stay independent. No other test file changes, and `Cargo.toml` does not change.

| Test | AC / behaviour | Tier, and why |
|---|---|---|
| `only_the_value_on_turns_the_playwright_cache_on_and_its_cap_defaults_to_10_gb` | Design "Setting": only `on` turns the cache on, and the cap defaults to 10 | Unit, on a pure function and a constant. `main.rs` has no tests. |
| `a_github_runner_gets_only_the_playwright_mount_and_variable` | **AC1** + Design "Runners". The same Start runs through a plain runtime and a cached one:<br>- the plain one has none of the cache's names;<br>- the cached one, minus its pairs before the image, **equals** the plain one;<br>- those pairs **equal `runner_args(environment)`**: exactly one read-write `--mount` (never `-v`) of `runners/<env>` at `/gridops-playwright`, and exactly `PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright`;<br>- the source exists at `docker create` (made at Start when Prepare made none) and is mode 0777;<br>- a GitLab Start gets none of it. | Integration with the stand-in. AC1 is about `docker create` arguments. |
| `prepare_copies_only_browsers_that_match_their_manifest` | **AC2**. Two installs are harvested, then one byte of `firefox-5678` changes in the store, and `webkit-2100` sits in the store with no manifest. Prepare then:<br>- copies `chromium-1228` exactly as harvested (links stay links), with `INSTALLATION_COMPLETE` as a regular file in the copy;<br>- copies neither `firefox-5678` nor `webkit-2100`, and evicts both from the store together with any manifest;<br>- keeps `chromium-1228` and its manifest;<br>- makes the runner folder mode 0777.<br>Start then mounts that folder with the copy in it. | Integration: the copy must happen in Prepare. |
| `cleanup_harvests_only_complete_browsers_after_the_container_is_removed` | **AC3** + Design "Harvest at cleanup". The runner's folder holds four installs:<br>- `chromium-1228`, complete, with `DEPENDENCIES_VALIDATED`;<br>- `ffmpeg-1011`, complete;<br>- `firefox-5678`, partial (no marker);<br>- `webkit-2100`, whose marker the stand-in's `rm` writes **as the container ends**.<br>After Cleanup:<br>- the three complete ones are stored exactly as the job left them at `docker rm`, `chromium-1228` without `DEPENDENCIES_VALIDATED`;<br>- each has its `.sha256`, and chromium's lists the marker and not `DEPENDENCIES_VALIDATED`;<br>- the partial one is not stored;<br>- the runner folder is gone.<br>The next Prepare copies all three, so their manifests verify. | Integration with the stand-in (`inspect`, `rm`, the throwaway `run`). |
| `harvest_refuses_escaping_links_special_files_and_names_off_the_pattern` | **AC4** + Design "Untrusted job output", through Cleanup. Refused, whole:<br>- an absolute link;<br>- a `../..` link out of the install;<br>- a FIFO;<br>- a marker that is a symlink, and a marker that is a folder (rule 6: a regular file through `symlink_metadata`);<br>- a top-level link `chromium-9999 -> <outside install>`;<br>- ten names off `^[a-z_]+-[0-9]+$`: `Chromium-1300`, `chromium-13a0`, `chromium-`, `-1300`, `chromium1300`, `chromium2-1300`, `chromium-1300-beta`, `chromium-headless-shell-1300`, `chromium-1300.sha256`, `.links`.<br>Afterwards the store holds **exactly** `chromium-1228` and `chromium_headless_shell-1228` plus their two manifests. The good install's links (`browser-alias -> browser`, `here -> .`) are stored as links, and nothing outside is touched. | Integration via Cleanup: harvest has no public entry point. |
| `the_pass_evicts_damaged_unrecorded_and_expired_browsers` | Design "Integrity, expiry and cap" + **AC5** expiry. Evicted, each with its manifest:<br>- an entry with a changed file (`hash-mismatch`);<br>- an entry with its manifest deleted (`no-manifest`);<br>- an entry whose manifest is 31 days old (`expired`).<br>Kept: an entry whose manifest is 29 days old, **even though its folder's mtime is 40 days old**. | Integration via `check_playwright_cache` (its `docker ps` goes to the stand-in). |
| `over_the_cap_the_pass_evicts_the_oldest_harvested_browsers_and_nothing_else` | **AC5** cap. Three 1 MiB installs, whose harvest order (manifest mtimes 2, 20 and 10 days) disagrees with their folder mtimes (25, 1 and 5 days). Beside them, 3 MiB each in:<br>- a **running** runner's folder;<br>- fresh `playwright-cache/staging/`;<br>- `runner-cache/tools/store/`, `git-cache/` and `package-cache/`.<br>With a cap of 2.8 MiB, only the oldest harvest goes. With 1.8 MiB, the next oldest goes and the newest stays. The runner folder and everything outside `playwright-cache/` are untouched. | Integration via `check_playwright_cache`. |
| `the_pass_removes_only_stale_playwright_folders_with_no_container` | Design (#299's orphan rules).<br>- Removed: a folder 2 h old with no container. "Removed" means its files appear nowhere under `playwright-cache/`; moving it aside is not enough.<br>- Kept: a 2 h old folder whose container is **exited** (the stand-in lists it only with `-a`).<br>- Kept: a folder 10 min old. | Integration via `check_playwright_cache`. |
| `a_failed_start_removes_the_playwright_folder` | Rule 3. Prepare fills the folder, then `docker create` fails, so the Start fails and the folder is gone. | Integration with the stand-in. |
| `with_the_runner_cache_too_a_runner_gets_both_and_cleanup_clears_both_folders` | Rules 3 and 4, both caches on:<br>- one Start gets `PLAYWRIGHT_BROWSERS_PATH` and `RUNNER_TOOL_CACHE`, and takes both locks without hanging;<br>- Cleanup harvests into both stores and removes both runner folders (`parse_shared_folders_leftover_in` gets both roots). | Integration. This is the one place the two caches interact. |

**Deliberately not tested** (left for S and the diff gate):
- In `main.rs`, which is a binary with no tests (as on #297, #298 and #299):
  - the shared `max_gb` warn-and-default helper;
  - the cache staying off with `GRIDOPS_AGENT_HELPER_SOCKET`;
  - the Playwright cache's own hourly task.
- A socket runner getting the same mount and variable (rule 5). A socket Start needs the absolute `/var/lib/gridops-agent` roots. `runner_args(environment)` takes no `shared` flag, so the AC1 test pins the arguments either kind of runner gets.
- Lock modes and fairness (A finding 4). These need time control, and no test asserts that Start never waits.
- Log lines and their prefix: A findings 2 and 3 (`remove_runner_folder`'s wording).
- The remembered image for root-written folders (A finding 5). The tests run as uid 1001 and cannot make root-owned files.
- Moving the verified-tree code (rule 1). `tests/runner_cache.rs` stays unchanged and must stay green; that is the regression check.
- AC6: clippy, the workspace tests and `docs/fleet-agent.md`. These are checked at T-green and S.

## RED confirmation
Every run used the run's build env and process guard: rustc 1.98.1, uid 1001, and the run's `CARGO_TARGET_DIR`.

**1. Compile RED in the worktree (the real state). Only the contract items are missing.**
```
$ cargo test -p gridops-host-agent --test playwright_cache
error[E0432]: unresolved import `gridops_host_agent::playwright_cache`            --> tests/playwright_cache.rs:48
error[E0425]: cannot find function `check_playwright_cache` in module `docker`    (x4)
error[E0599]: no method named `with_playwright_cache` found for struct `DockerRuntime`  (x3)
error: could not compile `gridops-host-agent` (test "playwright_cache") due to 8 previous errors
```
- The untouched host-agent suites stay green beside the new file: lib 32, main 0, dispatch 8, docker_gitlab 11, docker_runtime 4, git_cache 9, package_cache 7, runner_cache 17, version 1.
- `cargo fmt -p gridops-host-agent --check` is clean.

**2. Runtime RED behind the compile RED.** These runs used throwaway stubs in a scratch copy under `/tmp`. The stubs were never in the worktree and never staged, and the copy has been deleted.

**Stub v1: today's behaviour under the new names.** `enabled` is false, `DEFAULT_MAX_GB` is 0, `runner_args` is empty, `with_playwright_cache` does nothing, and the pass returns `Ok(())`. **All 10 fail:**
```
only_the_value_on_turns_the_playwright_cache_on_and_its_cap_defaults_to_10_gb  assertion failed: playwright_cache::enabled(Some("on"))
a_github_runner_gets_only_the_playwright_mount_and_variable          Error: the runner must get exactly PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright: []
prepare_copies_only_browsers_that_match_their_manifest               Error: harvest did not store firefox-5678
cleanup_harvests_only_complete_browsers_after_the_container_is_removed  Error: …/playwright-cache/store/chromium-1228 is missing
harvest_refuses_escaping_links_special_files_and_names_off_the_pattern  Error: only the two good installs may be stored: []
the_pass_evicts_damaged_unrecorded_and_expired_browsers              Error: …/playwright-cache/store/firefox-5678.sha256 is missing
over_the_cap_the_pass_evicts_the_oldest_harvested_browsers_and_nothing_else  Error: …/playwright-cache/store/chromium-1228.sha256 is missing
the_pass_removes_only_stale_playwright_folders_with_no_container     Error: a runner folder older than an hour with no container must be removed (not moved): [...]
a_failed_start_removes_the_playwright_folder                          Error: Prepare must fill the runner's Playwright folder
with_the_runner_cache_too_a_runner_gets_both_and_cleanup_clears_both_folders  Error: a runner with both caches must get PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright: [...]
```
Four tests get their store fixtures through a Cleanup harvest: the AC2 test, both pass tests and the failed-Start test. Against v1 they stop where that harvest is missing, which is still the absent feature. Stub v2 and the mutations below show that each test then checks its own behaviour.

**Stub v2: a minimal implementation of the contract** (about 300 lines in the scratch copy):
- It reuses `runner_cache`'s copy, verify, harvest and manifest helpers, made `pub(crate)` there, plus a top-level skip list for `DEPENDENCIES_VALIDATED`.
- It hooks Prepare, Start, a failed Start and Cleanup, and passes both roots as a slice to `parse_shared_folders_leftover_in`.
- It adds `check_playwright_cache`.
- Result: **10 passed, 0 failed** (about 2.3 s), so the suite and its stand-in can be satisfied.
- `cargo clippy -p gridops-host-agent --test playwright_cache -- -D warnings` is clean on the test file. The stub's own library lints were allowed in scratch only.

**Mutations of stub v2. All 22 were caught, each by the test meant to catch it:**
| Mutation | Caught by |
|---|---|
| mount read-only | AC1 (`must be a read-write bind mount`) |
| no folder made at Start | AC1 (`must exist when the runner is created`) |
| Prepare keeps a manifest-less entry in the store | AC2 (`webkit-2100 … must be evicted from the store`) |
| Prepare keeps a damaged entry in the store | AC2 (`firefox-5678 … must be evicted from the store`) |
| Prepare copies without verifying | AC2 (`firefox-5678 … was copied into the runner's folder`) |
| copy loses `INSTALLATION_COMPLETE` | AC2, AC3's next Prepare, and failed Start |
| any name accepted | AC4 (`only the two good installs may be stored`) |
| marker checked by following links | AC4 (`firefox-1111` stored) |
| marker ignored | AC3 (`an install with no INSTALLATION_COMPLETE marker was harvested`) and AC4 |
| `DEPENDENCIES_VALIDATED` kept | AC3 (`… without DEPENDENCIES_VALIDATED`) |
| harvest before `docker rm` | AC3 (`store/webkit-2100 is missing`) |
| Playwright root not passed to the leftover parse | AC3 (`Cleanup must remove the runner's folder`) and the both-caches test |
| failed Start keeps the folder | failed Start |
| pass keeps a manifest-less entry | pass (`an entry with no manifest … must be evicted`) |
| no expiry | pass (`an entry harvested 31 days ago … must be evicted`) |
| expiry by the folder's mtime | pass (same line) |
| pass does not re-hash | pass (`an entry with a changed file … must be evicted`) |
| cap measures all of `playwright-cache/` | cap (`only the oldest harvest was needed`) |
| cap ordered by the folder's mtime | cap (`the oldest-harvested entry must be evicted first`) |
| cap evicts the newest first | cap (same line) |
| orphans removed whatever their age | orphans (`a folder made in the last hour must be kept`) |
| orphan listing without `-a` | orphans (`a stopped container still owns its folder`) |

## Notes for F
- **The stand-in `docker`** is the one in `tests/runner_cache.rs`:
  - `inspect` with a `.Mounts` template prints the `inspect-mounts` file: the image, then one mount source per line, taken from the last create's `--mount`/`-v` sources;
  - `rm` writes `written-at-exit` into each mount source that has its parent folder;
  - `ps` lists stopped containers only with `-a`/`--all`, and prints the environment id when `--format` names `.Label`;
  - `run` empties a `/w` mount, but only inside the test's state dir.

  Cleanup can find the runner's Playwright folder from the mounts (a direct child of `playwright-cache/runners`) or from the request's environment id; both work here.
- **Prepare evicts a manifest-less entry** (the brief's "A mismatched or manifest-less entry is evicted from the store and not copied", rule 4: under the exclusive lock). This differs from `fill_runner_tools`, which skips one. The AC2 test checks it.
- **AC4 checks the whole store listing**, so a refused install must leave nothing behind in `store/`: no empty folder and no manifest.
- **Cap sizes:** the tests use 1 MiB files with margins over 200 KiB, so both file lengths and `du` block counts work. The cap must measure `playwright-cache/store/` only; staging and runner folders hold 3 MiB each in that test.
- **Clippy:** `cargo clippy -p gridops-host-agent --lib -- -D warnings` already fails on clean code (`helper.rs:188`, `native.rs:200`). It does so only with `--lib`. AC6's command is `--workspace --all-targets`, which is the one to run.

## Ready for F
RED is valid. Each of the 10 new tests fails before the feature, for the right reason:
- in the worktree, the only errors are the 8 missing-contract errors (E0432/E0425/E0599), all in `tests/playwright_cache.rs`, and the untouched suites stay green;
- behind that, against today's behaviour (stub v1), each test fails on its own feature assertion.

A minimal implementation passes all 10, and 22 plausible wrong implementations are each caught. F may implement against these tests.
