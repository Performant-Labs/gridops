# Handoff-A: Phase 3 - Verified runner cache (action archives, tool cache) and the verify/prune pass (#299)  (up-front plan review, round 3)

**Date:** 2026-12-09
**Branch:** feat/299-runner-cache (head db00e50; no code yet; brief amended in the working tree after round 2)
**Brief reviewed:** docs/handoffs/0299-runner-cache/brief.md (amended after round 2)   **Reuse map:** no `survey.md`. As in rounds 1 and 2, the reuse map is the brief's Work list plus the externals cache and shared runner folders in `docker.rs` (#126). The sibling slices are implemented and through S but not merged: #297 `feat/297-git-cache` at 3f9323b and #298 `feat/298-package-cache` at d2dcf8b. `master` is still decc23d.   **Wireframe:** N/A (no UI)
**Verdict:** BLOCK

## Summary
BLOCK: 1 block finding (correctness) and 3 warn findings. The round-2 block is resolved.
- **Round 2, block 1 (per-runner tool folders): resolved.** The brief now says per-runner folders belong to their runner and are removed at Cleanup (found through the container's mounts), on every Start failure path, and by the hourly pass. The cap measures only `actions/` and `tools/store/`. AC10 tests both.
- **New block: the worker-log signal does not exist where the brief reads it.** I raised this as round-2 warn 3. The brief did not change for it, although its header now says "the warn findings are adopted". This round I checked it against the runner source and it is certain:
  - The `Download action repository '…' (SHA:…)` line is written only to the job log, never to `_diag/Worker_*.log`.
  - The job-log page files are deleted once they are uploaded.
  - So the parser §1 and §3 specify would match nothing on a real runner. No archive would ever be queued or built, and no `.used` would ever be touched.

  The fix is a short amendment: name the Info trace line that does reach `Worker_*.log`.
- This is the third review, so only correctness findings block. The three warns are advisory.

## Findings

### Resolved findings
- **[R-1]** **[B-1]** "A per-runner tool folder made in Prepare has no owner while no container holds it, and the cap does not say whether it counts." — The amended §2 adds "Per-runner folders are transient and belong to their runner", which removes the folder in three places:
  - at **Cleanup**, after harvest: `parse_shared_folders_leftover` also recognises a direct child of `<runner-cache>/tools/runners/`, with the root passed in, and `remove_shared_folders` removes it;
  - on **every Start failure path**, with the other `folders`;
  - in **the hourly pass**, when the folder is over an hour old and no container of its environment exists. The listing lives in `docker.rs`, `remove_tree` runs first, and `remove_shared_folder` with the last runner image is the fallback.

  The amended §3 cap "measures only what it can evict, `runner-cache/actions/` and `runner-cache/tools/store/`; per-runner folders and staging are not counted". The docs' worst case is now "the three caps plus one tool-store copy per running runner". The new AC10 tests the pass's removal, the cap's exclusion and the Start-failure removal.

  (The task's carry note could not read the earlier findings, so `B-1` is my own label for round 2's only block finding: the first row of round 2's table, in `handoff-A.md` at db00e50.)

### BLOCK findings
1. **[new, correctness] §1 "What gets cached" and §3 "Last use, Action archives" read `_diag/Worker_*.log` for `Download action repository '<owner>/<repo>@<ref>' (SHA:<sha>)` lines, but a release runner never writes that line to `Worker_*.log`.** This escalates round-2 warn 3, which the amendment left unchanged; the reasons follow. Checked against `actions/runner` at f9900d8:
   - `ActionManager.cs:1212` writes the line with `executionContext.Output(…)`.
   - `ExecutionContext.Write` (`ExecutionContext.cs:1101-1122`) sends it to the step's and the job's paging logger and to `QueueWebConsoleLine`. It makes no `Trace` call.
   - `QueueWebConsoleLine` (`JobServerQueue.cs:237`) does not trace either.
   - The worker trace runs at `Info` (`TraceSetting.cs:13-21`). It reaches `Verbose` only in a DEBUG build or with `GITHUB_ACTIONS_RUNNER_TRACE`, and nothing in GridOps sets that variable.
   - The paging logger writes `_diag/pages/<timeline>_<record>_<n>.log` (`Logging.cs:54`, `:127`). It queues each page for upload with `deleteSource: true` (`:142`, `:164`), and `JobServerQueue.cs:920-924` and `:994-998` delete the file once the upload succeeds. So the job log is not reliably on disk at Cleanup either.
   - **Effect:** a parser built to §1 and AC6 matches nothing on a real runner. The queue stays empty, no archive is ever built, and no `.used` is ever touched (AC7). Any archive that did exist would be evicted as `unused` after 14 days. T would write AC6's fixtures in a format the runner never puts in that file, and the tests would pass while the feature does nothing.
   - **The fallback does not fix this.** "if it is not, use the mtime of the queue entry instead" answers a different question: whether the line is logged on a cache hit. It is, but in the job log. And a queue entry's mtime never records use, because an action the cache serves is never queued again.
   - **The line that does reach `Worker_*.log`:** whenever `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE` names an existing folder (the brief creates `actions/` before mounting it), the worker writes this Info trace on every lookup, hit or miss (`ActionManager.cs:1281`):
     `Check if action archive '<ResolvedNameWithOwner>@<ResolvedSha>' already exists in cache directory '<dir>'`
     On a hit it adds `Found action archive '<file>' in cache directory '<dir>'` (`:1291`).
   - **Why that line is the right one.** It carries the *resolved* owner and repository, which is the name the cache path is built from (`:1283-1287`). The `Download` line carries `NameWithOwner`, which differs after a repository rename. It also covers nested actions inside composite actions, which go through the same function.
   - **Fix:**
     - In §1 and §3, name the `Check if action archive '<owner>/<repo>@<sha>'` trace line in `_diag/Worker_*.log` as the one signal for both "queue if not cached" and "touch `.used`".
     - Drop the queue-mtime fallback, or replace it with "an archive expires 14 days after it was built" for the case where the line is missing.
     - Make AC6's fixtures `Check if action archive` lines (with the ignored case being a line that names no action or carries a malformed SHA). A local action (`uses: ./…`) never reaches this function, so it produces no line to ignore.

### Warn findings (advisory; they do not block)

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 2 | warn | §2 "The hourly pass removes a per-runner folder that is older than one hour and whose environment has no container of the agent (the container listing lives in `docker.rs`, like `check_package_cache` on #298)"; Engineering rules, "Locking: one owned `tokio` Mutex … covers verify, evict, the archive builder's renames and the tool store" | pattern consistency (#298's check); cross-cutting (concurrency) | **The pass's removal of a per-runner folder can race a Start, and the brief names #298's listing without its lock or its listing filter.**<br>- **The lock.** #298's `check_package_cache` (d2dcf8b `docker.rs:460-510`) holds the lock that Start holds across the `docker ps` listing and the move-aside, "so no runner starts in between". It then deletes outside the lock. The brief's lock list does not include per-runner folder removal or Start's mount. So the pass could list no container for an environment, a Start could then `docker create` with `--mount` of that folder, and the pass could then delete it. A missing bind source fails the container's start, which goes against "Start never fails over it".<br>- **The listing filter.** #298 lists `docker ps -q` (running only), which is right for its question. Here the question is "is there *any* container of this environment". A stopped container waiting for Cleanup still owns its folder, and Cleanup's harvest reads that folder. | Under the runner-cache lock:<br>- list `docker ps -a` with the agent's label, keyed by each container's environment label;<br>- rename the stale per-runner folder aside under `runner-cache/`;<br>- release the lock, then `remove_tree`, falling back to `remove_shared_folder`.<br>Start takes the same lock around its "create the folder if missing, then `docker create`", as #298's Start does. |
| 3 | warn | §2 "For them [socket profiles], Start renames the prepared folder to `<work folder>/_tool`"; §2 Cleanup "`parse_shared_folders_leftover` also recognises a direct child of `<runner-cache>/tools/runners/` … Harvest runs first" | completeness (Cleanup for the socket profile) | **For a profile that shares the socket, the brief does not say where harvest reads the tool cache.**<br>- After the rename, the runner's tool cache is `<work folder>/_tool` (`shared_socket_args`, `docker.rs:948-967`), and nothing is mounted from `tools/runners/`.<br>- The Cleanup rule as written finds only the `tools/runners/` child, so read literally, socket-profile runners are never harvested.<br>- `remove_shared_folders` already removes the work folder, so removal is not the gap; harvest is. | State it: at Cleanup, harvest reads `<work folder>/_tool` when the inspect shows a work-folder mount (a child of `SHARED_WORK_ROOT`), and reads the `tools/runners/<environment>` mount otherwise. Run it before `remove_shared_folders`, as now. Add a fixture for the socket case to AC5. |
| 4 | warn | Brief header: "round 1's two blocks … and round 2's block … are resolved as the reviewer suggested, and the warn findings are adopted" | process (the brief's own record) | **The header says the warn findings are adopted, but most round-2 warns are not in the brief's text.** T and F read the brief, not `handoff-A.md`, so the header tells them these questions are settled when they are not.<br>Still open from round 2:<br>- (2) The lock lives inside the cloneable cache handle and is held per entry, so Start never waits for a full re-hash. The text still says "like `externals_lock`", which is a `DockerRuntime` field the spawned pass cannot share.<br>- (3) The worker-log source, now block 1.<br>- (4) Harvest after `docker rm`. The text allows it but does not require it.<br>- (5) 0777 on the per-runner `<tool>/` and `<tool>/<version>/` levels; `--mount` (not `-v`) for the writable tool mount, since the text names `--mount` only for read-only mounts; and on `EXDEV` or another rename error, an empty `_tool` and the per-runner folder removed.<br>- (6) A git helper hardened like #297's (`GIT_TERMINAL_PROMPT=0`, a timeout) and the same owner and repository validator; an injectable upstream URL for AC3's `file://` test; on requeue, split `<owner>_<repo>` at the first `_`; archive bookkeeping (`.used` at build, orphan `.sha256`/`.used` and stale staging swept).<br>- (7) Parse `_MAX_GB` with #297's warn-and-default form; rebase onto `master` after the siblings merge, rather than adding a third `host_runtime_with` shape. | Fold warns 2 and 5 into the Engineering rules: they change contracts T will test. Either fold the rest in too, or change the header to say they are carried as recommendations in `handoff-A.md`. |

**Checked and consistent (no finding):**
- **The per-runner lifecycle follows the existing pattern:**
  - Start's failure paths already remove `folders` ("No container holds the folders, so no Cleanup could ever find them", `docker.rs:214-223`).
  - Cleanup already reads the mounts before `docker rm` and removes them after it (`docker.rs:458-468`).
  - Passing the per-runner root into `parse_shared_folders_leftover` keeps it a pure, testable function. The root follows `GRIDOPS_AGENT_STATE_DIR` and is not a core constant, so it cannot be a third `gridops_core::fleet` root.
- **What the cap measures** is now one reading: the evictable set only. The docs' worst case names the transient copies. AC8 and AC10 together pin it.
- **The pass's container listing and its fallback image** match #298 as implemented: `check_package_cache`, `cache.image()`, and the `remove_shared_folder` fallback.
- **Layering.** There is still no change to the fleet protocol, `HelperRequest`, the journal, the server or `gridops-core`.
- **The seam** (`with_runner_cache` in its own `impl` block, a pure `runner_args`) matches `with_git_cache` (#297) and `with_package_cache` (#298).

## Notes for O
Amend `docs/handoffs/0299-runner-cache/brief.md`, then start a **fresh** run. Do not use `resumeFromRunId`.

1. **Block 1 (the worker-log signal).** In §1 "What gets cached", replace the `Download action repository … (SHA:…)` line with the trace line the worker actually writes to `_diag/Worker_*.log` on every archive-cache lookup:
   `Check if action archive '<owner>/<repo>@<sha>' already exists in cache directory '<dir>'`
   - It is logged when `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE` names an existing folder, on hits and misses alike.
   - It carries the resolved name the cache path uses.
   - Cite `actions/runner` `ActionManager.cs` `DownloadRepositoryActionAsync`.

   In §3 "Last use, Action archives", use the same line, and replace "if it is not, use the mtime of the queue entry instead" with "if the line is missing, an archive expires 14 days after it was built". In AC6, use `Check if action archive` fixture lines from a real pl-runner `Worker_*.log`. The ignored case becomes a line that names no action or carries a malformed SHA: a local action produces no line. This is the whole block.
2. **Recommended while amending, not blocking:**
   - Put per-runner removal and Start's mount under one lock, and list with `docker ps -a` (warn 2).
   - Say where harvest reads a socket profile's tool cache (warn 3).
   - Either fold round-2 warns 2 and 5 into the Engineering rules or correct the header's "the warn findings are adopted" (warn 4).

**Noticed, outside the architecture dimensions (for O and S, not a finding):**
- The follow-up issue for #298's package-cache integrity pass still has no number.

## Patterns referenced
- `crates/gridops-host-agent/src/docker.rs`:
  - `start` and its failure paths (`:131-225`), Cleanup (`:458-468`);
  - `shared_folders_leftover` and `parse_shared_folders_leftover` (`:774-811`), `remove_shared_folders` and `remove_shared_folder` (`:813-854`);
  - `shared_socket_args` (`:941-969`, `_tool` at `:948`).
- `feat/298-package-cache` d2dcf8b:
  - `docker.rs:460-510` (`check_package_cache`: the lock held across `docker ps` and the move-aside, `cache.image()`, the `remove_shared_folder` fallback);
  - `main.rs:366-380` (the hourly task).
- `feat/297-git-cache` 3f9323b `main.rs:317-350` (`host_runtime_with`, `_MAX_GB` warn-and-default).
- `actions/runner` at f9900d8:
  - `src/Runner.Worker/ActionManager.cs:1204-1212` (`Output`), `:1232-1291` (archive-cache lookup, Info traces);
  - `src/Runner.Worker/ExecutionContext.cs:1101-1122` (`Write`);
  - `src/Runner.Common/JobServerQueue.cs:237`, `:920-924`, `:994-998`;
  - `src/Runner.Common/TraceSetting.cs:13-21`;
  - `src/Runner.Common/Logging.cs:54`, `:127-164`.
- Rounds 1 and 2 of this review: `docs/handoffs/0299-runner-cache/handoff-A.md` at f9e09a8 and db00e50.
