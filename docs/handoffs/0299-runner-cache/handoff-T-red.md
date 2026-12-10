# Handoff-T-red: Phase 4 - Verified runner cache (action archives, tool cache) and the verify/prune pass (#299)

**Date:** 2026-12-10
**Branch:** feat/299-runner-cache (head 682a105; no production code yet)
**Brief / wireframe reviewed:** `docs/handoffs/0299-runner-cache/brief.md` (amended after round 3), `handoff-A.md` (round 3), `decisions.md`, and the round-4 verdict comment on #299. Wireframe: N/A (no UI).

## A precondition
Confirmed, by the override path. A's last pipeline round (round 3, 682a105) returned **BLOCK**. The operator (aangel) then approved a fourth review. It was run by hand with the pipeline's architecture-reviewer role and returned **PASS**; the verdict is a comment on #299 (2026-12-10T00:11:48Z). The run continues under a journaled `review-loop` override (the last line of `decisions.md`). The amended brief resolves round 3's block: the worker-log signal is now the `Check if action archive '<owner>/<repo>@<sha>' …` Info trace. I checked that line against actions/runner f9900d8 (`ActionManager.cs:1281`, header format `HostTraceListener.cs` `[{0:u} {1} {2}] `), and the AC6 fixtures use it.

The tests follow the brief's engineering rules:
- the `with_runner_cache` seam and the pure `runner_args(environment, shared)`;
- `--mount`, read-only for the archives;
- harvest after `docker rm`; the worker log read before it;
- testable roots for the socket case;
- owner and repository as separate fields;
- `docker ps -a` keyed by environment;
- per-runner folders not counted.

## Branch base
This branch is still on `decc23d`. #297 and #298 have merged into `origin/master` (66e044a), and the brief tells F to rebase onto it. The suite is **one new file**, `crates/gridops-host-agent/tests/runner_cache.rs`, with its own stand-in `docker`. No other test file and no `Cargo.toml` change, so it carries across the rebase. I compiled it against `origin/master` too: the same 12 contract errors, nothing else.

## Contract the tests fix (F must provide these names)
In Rust a RED over new items starts as a compile RED (the #126, #297 and #298 precedent).

- `pub mod runner_cache;` in `lib.rs`.
- `runner_cache::enabled(Option<&str>) -> bool`: true for `Some("on")`; `None`, `""`, `off` and `0` are off.
- `runner_cache::ActionRef { pub owner: String, pub repo: String, pub sha: String }` (built by struct literal in AC3).
- `runner_cache::parse_worker_log(&str) -> Vec<ActionRef>`. Duplicates are allowed (the test dedups).
- `runner_cache::cleanup_sources(mounts: &[&str], work_root: &Path, runners_root: &Path, runner_cache_root: &Path) -> CleanupSources`, with `CleanupSources { pub tool_cache: Option<PathBuf>, pub worker_log: WorkerLog }` and `WorkerLog::{Host(PathBuf), Container}`. This is the brief's "Testable roots" function. `runner_cache_root` is `<state>/runner-cache`.
- `runner_cache::RunnerCache: Clone`:
  - `new(state_dir: PathBuf, max_bytes: u64)`, root `<state_dir>/runner-cache`. **It must not need a tokio runtime**: two plain `#[test]`s call it. Spawn any worker lazily.
  - `with_upstream(self, base: String) -> Self` (`#[must_use]`): the archive URL is `<base>/<owner>/<repo>.git`. The default base is `https://github.com`.
  - `runner_args(&self, PreparedEnvironmentId, shared: bool) -> Vec<String>`.
  - These four are `async` and return `Result<_, E>` with `E: Debug`:
    - `build_archive(&self, &ActionRef)`;
    - `harvest(&self, tool_cache: &Path)`: the folder holding `<tool>/<version>/<arch>`;
    - `record_worker_logs(&self, diag: &Path)`: reads every `Worker_*.log` in a `_diag` folder, touches `.used` of the cached archives it names, and queues the rest.
- `DockerRuntime::with_runner_cache(self, RunnerCache) -> Self`.
- `gridops_host_agent::docker::check_runner_cache(&RunnerCache)`, a free `async fn` (the hourly pass) returning `Result<_, E: Debug>`.

**On-disk layout the tests read or write** (all from the brief):
- `runner-cache/actions/<owner>_<repo>/<sha>.tar.gz`, with `.sha256` and `.used` beside it.
  - The tests write `.sha256` fixtures as `"<64 lowercase hex>\n"`, and F's reader must accept that.
  - F's writer must make the first whitespace-separated token that hex.
  - Last use is the mtime of `.used`.
- `runner-cache/tools/store/<tool>/<version>/<arch>/`, with the manifest `<arch>.sha256` beside it. Harvest time is the manifest's mtime. The tests never write a manifest themselves: store entries always come from `harvest`.
- `runner-cache/tools/runners/<environment uuid>/`, with `<tool>/<version>/<arch>.complete`. A folder's age is its own mtime.
- Container paths:
  - `/gridops-runner-cache/actions`, read-only, with `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`;
  - `/gridops-runner-cache/tools`, with `RUNNER_TOOL_CACHE` and `AGENT_TOOLSDIRECTORY`.

## Tests authored
All 16 are in `crates/gridops-host-agent/tests/runner_cache.rs`.

| Test | AC / behaviour | Tier, and why |
|---|---|---|
| `only_the_value_on_turns_the_runner_cache_on` | AC1: the opt-in setting | Unit, on a pure function. `main.rs` has no tests. |
| `a_github_runner_gets_only_the_runner_cache_mounts_and_variables` | AC1 + §1/§2 mounts. The same Start goes through a plain runtime and a cached one:<br>- the plain one has none of the cache's names;<br>- the cached one, minus its pairs before the image, **equals** the plain one;<br>- exactly the 3 variables and 2 `--mount`s (actions read-only, the tool folder read-write), no `-v`;<br>- both sources exist at `docker create` (the tool folder is made at Start when Prepare made none) and the tool folder is mode 0777;<br>- a GitLab Start gets none of it. | Integration with the stand-in. These are the `docker create` arguments AC1 names. |
| `a_runner_sharing_the_socket_gets_the_archives_and_no_second_tool_cache` | §2: a socket runner's `runner_args(env, true)` holds only the read-only archive mount and its variable. | Unit on the pure `runner_args`. A socket Start needs the absolute `/var/lib/gridops-agent` roots. |
| `a_damaged_or_unrecorded_archive_is_deleted_before_the_runner_is_created` | AC2. There are three archives: a good one, a damaged one (one byte flipped after recording) and an unrecorded one (no `.sha256`). At `docker create` only the good one is in the mount; the other two are deleted, and the good one is unchanged. | Integration: "before the next runner start, not mounted for it". |
| `an_archive_is_git_archive_of_exactly_its_commit_and_records_its_sha256` | AC3. There is a local bare upstream with two commits.<br>- A SHA the upstream lacks fails and leaves **no file** under `runner-cache/`.<br>- Building the **older** commit gives an archive whose gunzipped bytes equal `git archive --format=tar --prefix=<owner>-<repo>-<sha>/ <sha>`.<br>- `.sha256` records its SHA-256, and `.used` exists. | Integration with real `git` over `file://`, as the AC asks. |
| `prepare_copies_only_tool_entries_that_match_their_manifest` | AC4. Two harvested entries; one byte of `go` is changed in the store. Prepare (through the runtime) then:<br>- copies `node` identically (links as links) with `x64.complete`;<br>- leaves out `go` and evicts it from the store;<br>- makes the per-runner root, `node/` and `node/20.1.0/` mode 0777.<br>Start then mounts that folder with `node` in it. | Integration: the copy must happen in Prepare. |
| `cleanup_harvests_only_complete_tool_entries_after_the_container_is_removed` | AC5, a runner without the socket, through Cleanup.<br>- Only the entry with `.complete` is stored; the runner's folder is gone.<br>- The stand-in's `rm` plays the job's **last write as the container ends**, so the stored entry must include it (harvest after `docker rm`).<br>- The next Prepare copies the stored entry: its manifest verifies. | Integration with the stand-in (`inspect`, `cp`, `rm`, the throwaway `run`). |
| `a_socket_runner_is_harvested_from_its_work_folder_and_its_log_read_from_its_runner_root` | AC5 + AC7, the socket case, on the testable-roots function:<br>- socket mounts give `<work>/_tool` and `Host(<runner root>/_diag)`;<br>- plain mounts give `runner-cache/tools/runners/<env>` and `Container`.<br>Harvest from `<work>/_tool` stores the entry. `record_worker_logs` on the host `_diag` refreshes `.used` only for the named archive. | Unit/integration on the pure picker plus fs. Cleanup uses the absolute `SHARED_*` roots, which a test can't create. |
| `the_worker_log_parser_takes_each_action_the_runner_looked_up` | AC6. The fixture lines use the real `[2026-12-10 09:14:05Z INFO ActionManager] Check if action archive '…@…' already exists in cache directory '…'` format. It takes 3 actions (one repeated) and ignores `'@'`, `''`, short, long and non-hex SHAs, a `Found action archive …` line and a `JobRunner` line that mentions an action. | Unit, pure. |
| `worker_log_names_that_fail_validation_are_dropped` | AC9 (second half). It drops `..` as owner or repo, a space, `;`, an extra `/`, and an empty owner or repo. It keeps `good_owner/good-repo.js`, because the owner validator allows `_`. | Unit, pure. |
| `cleanup_refreshes_last_use_only_for_archives_the_worker_log_names` | AC7, a runner without the socket, through Cleanup. The log sits in the stand-in container's `/actions-runner/_diag`. The named archive's `.used` is refreshed; an unnamed one keeps its 3-day-old `.used`. The stand-in's `cp` fails after `rm`, so the log must be read before. | Integration with the stand-in. |
| `the_pass_evicts_damaged_unrecorded_unused_and_expired_entries` | §3 + AC7 (tools).<br>- Evicted: an archive with `.used` 15 days old; a damaged archive; an unrecorded archive; a tool whose manifest is 31 days old; a tool with a file changed after harvest.<br>- Kept: an archive with `.used` 13 days old (the archive file itself is 40 days old) and a tool whose manifest is 29 days old. | Integration via `check_runner_cache` (its `docker ps` goes to the stand-in). |
| `over_the_cap_the_pass_evicts_least_recently_used_archives_then_oldest_tools` | AC8 + AC10 ("per-runner folders do not count"). Three 1 MiB archives (creation order and archive mtimes disagree with `.used`), two 1 MiB tools, plus 3 MiB each in a busy runner folder, `git-cache/` and `package-cache/`.<br>- Cap 4.8 MiB: only the LRU archive goes.<br>- Cap 1.8 MiB: the other archives, then the oldest-harvested tool; the newest tool stays.<br>- The runner folder and the sibling caches are untouched. | Integration via `check_runner_cache`. |
| `harvest_refuses_entries_with_escaping_links_or_special_files` | AC9 (first half). Harvest refuses, whole, an entry with an absolute link, one with a `../…` link out of it, and one with a FIFO. A good entry with a relative link and a `here -> .` link is stored with both as links. The file a link points to is left unchanged. | fs-level (no Docker). |
| `the_pass_removes_only_stale_tool_folders_with_no_container` | AC10, the pass.<br>- Removed: a folder 2 h old with no container. "Removed" means its files appear nowhere under `runner-cache/`, so moved aside is not enough.<br>- Kept: a 2-h-old folder whose container is **exited**. The stand-in lists it only with `-a`.<br>- Kept: a folder 10 min old. | Integration via `check_runner_cache`. |
| `a_failed_start_removes_the_runner_tool_folder` | AC10, a Start failure. Prepare fills the folder, then `docker create` fails, so the Start fails and the folder is gone. | Integration with the stand-in. |

**Deliberately not tested** (left for S and the diff gate):
- `main.rs`:
  - `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB`'s warn-and-default parse;
  - the cache being off with a helper socket;
  - the hourly interval.
  `main.rs` is a binary with no tests, as on #297/#298.
- The bounded background builder and the requeue after an eviction. Neither has an observable contract in an AC; AC3 tests the build itself.
- These Start paths of a socket runner, which need the absolute `/var/lib/gridops-agent` roots:
  - the rename of the prepared folder to `<work folder>/_tool`;
  - the `EXDEV` fallback.
- Root-owned files: the tests run as uid 1001.
- The lock (it needs time control).
- Log lines.
- AC11: clippy, the workspace tests and the docs.

## RED confirmation
Every run used the run's build env and process guard: rustc 1.98.1 (CI's), git 2.53.0, uid 1001.

**1. Compile RED in the worktree (the real state): only the contract items are missing.**
```
cargo test -p gridops-host-agent --test runner_cache
      1 error[E0432]: unresolved import `gridops_host_agent::runner_cache`                       --> tests/runner_cache.rs:46
      4 error[E0425]: cannot find function `check_runner_cache` in module `docker`
      7 error[E0599]: no method named `with_runner_cache` found for struct `DockerRuntime`
error: could not compile `gridops-host-agent` (test "runner_cache") due to 12 previous errors
```
- The same 12 errors, and only those, against an `origin/master` (66e044a) copy.
- The untouched suites stay green in the worktree: lib 30, main 0, dispatch 8, docker_gitlab 10, docker_runtime 2, version 1.
- `cargo fmt -p gridops-host-agent --check` is clean.

**2. Runtime RED behind the compile RED.** These runs used throwaway stubs in a scratch copy under `/tmp`. The stubs were never in the worktree and never staged, and the copy is deleted.

**Stub v1: today's behaviour under the new names.** It answers false or empty, has no-op methods, makes `with_runner_cache` a no-op, and gives the pass `Ok(())`. All 16 fail:
```
only_the_value_on_turns_the_runner_cache_on                       assertion failed: runner_cache::enabled(Some("on"))
a_github_runner_gets_only_the_runner_cache_mounts_and_variables   Error: the runner must get exactly the three runner-cache variables: []
a_runner_sharing_the_socket_gets_the_archives_and_no_second_tool_cache  Error: a socket runner must get only the archive cache variable: []
a_damaged_or_unrecorded_archive_is_deleted_before_the_runner_is_created Error: no action archives were mounted: {}
an_archive_is_git_archive_of_exactly_its_commit_and_records_its_sha256  Error: a commit the upstream does not have must fail the build
prepare_copies_only_tool_entries_that_match_their_manifest        Error: harvest did not store go
cleanup_harvests_only_complete_tool_entries_after_the_container_is_removed  Error: …/runner-cache/tools/store/node/20.1.0/x64 is missing
a_socket_runner_is_harvested_from_its_work_folder_and_its_log_read_from_its_runner_root  Error: a socket runner's tool cache is its work folder's _tool: None
the_worker_log_parser_takes_each_action_the_runner_looked_up      assertion `left == right` failed (left: [])
worker_log_names_that_fail_validation_are_dropped                 assertion `left == right` failed (left: [])
cleanup_refreshes_last_use_only_for_archives_the_worker_log_names Error: the archive the worker log names must have its .used refreshed
the_pass_evicts_damaged_unrecorded_unused_and_expired_entries     Error: …/tools/store/go/1.21.0/x64.sha256 is missing
over_the_cap_the_pass_evicts_least_recently_used_archives_then_oldest_tools  Error: …/tools/store/zig/0.13.0/x64.sha256 is missing
harvest_refuses_entries_with_escaping_links_or_special_files      Error: …/tools/store/good/1.0.0/x64 is missing
the_pass_removes_only_stale_tool_folders_with_no_container        Error: a tool folder older than an hour with no container must be removed (not moved): [...]
a_failed_start_removes_the_runner_tool_folder                     Error: Prepare must fill the runner's tool folder
```
Four of these tests make their store fixtures through `harvest`, so against stub v1 they stop at "the manifest is missing", which is still the feature that is absent:
- the two pass tests;
- the cap test;
- the AC4 test.
Stub v2 and the mutations below show each one then checks its own behaviour.

**Stub v2: a minimal implementation of the contract in the scratch copy.**
- About 400 lines covering the parser, the picker, `runner_args`, the git build, copy-while-hashing with a listing manifest, harvest, `record_worker_logs`, and the pass with expiry, orphan folders and the cap.
- Hooks in Prepare, Start and Cleanup, plus `check_runner_cache`.
- Result: **16 passed, 0 failed** (about 1.5 s).
- That shows the suite and its stand-in (`inspect`, `cp`, `rm`, `ps -a`, `run`, `create`) can be satisfied.
- Clippy with CI's command is clean on `tests/runner_cache.rs`.

**Mutations of stub v2. All 20 were caught, each by the test meant to catch it:**
| Mutation | Caught by |
|---|---|
| M1 archives mounted read-write | the AC1 args test and the socket-args test (`must be mounted read-only`) |
| M2 Start does not verify archives | AC2 (`the damaged archive was mounted for the runner`) and AC1 (`the source … must exist when the runner is created`) |
| M3 harvest before `docker rm` | AC5 Cleanup (`stored as the job left it when its container was removed`) |
| M4 harvest ignores `.complete` | AC5 Cleanup (`an entry with no .complete marker was harvested`) |
| M5 `.used` touched for every archive | AC7 Cleanup and the AC7 socket test (`an archive the worker log does not name must keep its .used`) |
| M6 LRU by archive mtime, not `.used` | AC8 (`the least recently used archive must be evicted first`) |
| M7 the cap measures the whole `runner-cache/` | AC8 (`only the least recently used archive was needed`) |
| M8 orphan listing without `-a` | AC10 pass (`a stopped container still owns its tool folder`) |
| M9 links not kept as links | AC9 harvest, AC5 socket and others (`store/good/… is missing`) |
| M10 tool expiry by the entry's mtime | the pass test (`a tool harvested 31 days ago must be evicted`) |
| M11 Prepare keeps a damaged entry in the store | AC4 (`the damaged entry must be evicted from the store`) |
| M12 a failed Start keeps the folder | AC10 Start (`a failed Start must remove the runner's tool folder`) |
| M13 parser takes any SHA | AC6 (`left` holds `actions/cache@0123456`, …) |
| M14 build archives the fetched tip | AC3 (`the archive must be git archive … <first>`) |
| M15 a failed build leaves its staging | AC3 (`a failed build left files behind`) |
| M16 socket runner harvested from its own folder | AC5 socket (`… is its work folder's _tool`) |
| M17 orphans removed whatever their age | AC10 pass (`a tool folder made in the last hour must be kept`) |
| M18 socket runner gets a second pair of tool variables | the socket-args test |
| M19 parser does not validate owner or repo | AC9 (`left` holds `../etc@…`, …) |
| M20 worker log read after `docker rm` | AC7 Cleanup (`must have its .used refreshed`) |

## Notes for F
- **The stand-in `docker`** answers `inspect` templates by substring:
  - one naming `.Mounts` gets the `inspect-mounts` file (the image, then one mount source per line), as today's `shared_folders_leftover` template expects;
  - one naming `.Config.WorkingDir` (or `docker image inspect`) gets `/actions-runner`;
  - one naming `Labels` gets the environment id;
  - after `rm`, every `inspect` is "No such object".

  If you need the working directory and the mounts, use two calls, or keep the `.Mounts` template as it is.
- **`docker cp <id>:<path> <dest|->`** copies from the fake container file system with `cp -a` semantics (or a tar on stdout for `-`). It fails once `rm` has run. `docker()` returns lossy UTF-8 stdout, so copy to a host folder, not `-`.
- **`docker ps`** prints, per container, the environment id when `--format` names `.Label`, `io.gridops.fleet.environment=<id>` when it names `.Labels`, and `id-<env>` otherwise. It lists stopped containers only with `-a`/`--all`. Key the listing by environment with one of the label formats.
- **`docker run`** plays the throwaway container that empties a `/w` mount (`-v` or `--mount`), only inside the test's state dir. Cleanup's removal of a per-runner folder that still holds a job's files goes through it.
- **Every test cache uses `with_upstream("file://…/no-upstream")`**, so a queued build never reaches GitHub. Leave the default base for production only.
- **The pass**, `check_runner_cache`, must finish its removals before it returns. A folder moved aside and left for later fails AC10.
- **Cap sizes**: the tests use 1 MiB files and margins of more than 200 KiB, so both file lengths and `du` block counts work.

## Ready for F
RED is valid. Each of the 16 new tests fails before the feature, for the right reason:
- in the worktree, on the missing contract items only (12 E0432/E0425/E0599 errors, all in `tests/runner_cache.rs`), and the same against `origin/master`, while the untouched suites stay green;
- behind that, against today's behaviour (stub v1), on its own feature assertion.

A minimal implementation passes all 16, and 20 plausible wrong implementations are each caught. F may implement against these tests.
