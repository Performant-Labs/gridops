## Phase 3 Architecture (A, up-front plan review) - 2026-12-10T02:46:57+00:00
- **Decided:** BLOCK, with 1 block finding and 7 warn findings (docs/handoffs/0304-playwright-cache/handoff-A.md).
  - The plan's shape is right. It is a separate opt-in cache (its own module, setting, root, cap, lock and hourly task) that reuses #299's verified-tree code, with the Docker side in `docker.rs`.
  - Block 1 [correctness]: `.used` is touched "when Prepare copies it", and Prepare copies every store entry into every runner. Every Prepare therefore touches every entry, so the LRU order in AC5 never tells used entries from unused ones, and with no expiry the cap is the only way out.
    - This is #299's round-1 block 2. #299 resolved it for its tool store, the analogous object, with harvest-age expiry and oldest-harvest-first under the cap.
    - Fix (a), recommended: the same rule here (30 days after harvest, oldest harvest first, no `.used`).
    - Fix (b): touch `.used` at Cleanup for store entries still present in a runner folder that has Playwright's `.links/`, plus an expiry fallback.
  - Warns:
    - (2) Name the seam for the generalised helpers: a crate-private neutral module beside `tree.rs`, not ~300 copied lines.
    - (3) Naming: `playwright_cache`, the per-runner folder `playwright-cache/runners/<environment>`, and #299's manifest format.
    - (4) `docker.rs` seams; extract one owned-environment listing; `parse_shared_folders_leftover_in` takes a slice of roots.
    - (5) Lock order and how long Start waits on a browser copy; #298's `RwLock` shape is an option.
    - (6) `pl-runner` sets `PLAYWRIGHT_BROWSERS_PATH=/ms-playwright` with preinstalled browsers, which the cache's `-e` hides. Socket runners get the same mount.
    - (7) Harvest copies into staging and never renames the job's directory; check the marker as a regular file; no `regex` dependency.
    - (8) One `_MAX_GB` helper, what the cap measures, and the docs list.
- **Assumed:**
  - With no `survey.md`, the brief's reuse paragraph and its "Code" bullet are the Reuse map. #299's merged code (0f89215) and its brief, docs and journal are the pattern baseline.
  - "Prepare copies each verified store entry" means all entries, as in #299's `fill_runner_tools`. Nothing in the brief filters by the job's Playwright version, and the agent cannot know it at Prepare.
  - The lossy-host runners that motivate the issue use `pl-runner` or an image like it.
- **Hedged:**
  - Block 1 could be read as a spec defect rather than architecture. It is a block because it drops the eviction rule #299 settled for the same copy-per-runner mechanism, and AC5 as written cannot work in production. The same hedge was journaled on #299.
  - Fix (b) relies on Playwright's install-time GC. It was read in playwright-core 1.63.0's bundle, not run, and it is skipped when a job sets `PLAYWRIGHT_SKIP_BROWSER_GC`.
  - Warn 2 is a warn, not a block: the crate has both precedents (`tree.rs` as a neutral home, and `runner_cache` importing `pub(crate)` items from `git_cache`), so neither dominates.
  - `DEPENDENCIES_VALIDATED` skipping the host check for copied entries is outside my dimensions. It is noted for O and S, not made a finding.
- **Evidence:**
  - Read: the brief; `runner_cache/mod.rs` (whole), `tree.rs`, `lib.rs`, `package_cache.rs`, and `Cargo.toml` (no `regex`) in `crates/gridops-host-agent`.
  - Also read: `docker.rs` (Prepare, Start, the runner- and package-cache seams, the Cleanup arm, the shared-folder helpers) and `main.rs` (wiring, `runner_cache()`, the hourly loops, the `_MAX_GB` parses); the head of `git_cache/mod.rs` and the function index of `tests/runner_cache.rs`.
  - Docs: `docs/fleet-agent.md` "Runner cache" and the settings table; `docs/handoffs/0299-runner-cache/brief.md` and `decisions.md`; `gridops-reconciler/src/fleet.rs` (the Start deadline).
  - Playwright source: in `playwright-core` 1.63.0 (`/home/deploy/Projects/aftersight/node_modules`, `lib/coreBundle.js`): `INSTALLATION_COMPLETE`, the directory naming `replace(/-/g, "_") + "-" + revision`, the `_special` overrides, `DEPENDENCIES_VALIDATED` with its 30-day revalidation, and `_validateInstallationCache` / `PLAYWRIGHT_SKIP_BROWSER_GC`.
  - `docker image inspect pl-runner:1.70.4`: `PLAYWRIGHT_BROWSERS_PATH=/ms-playwright`. A throwaway `docker run --rm --network none` of the image listed `chromium-1228`, `chromium_headless_shell-1228`, `ffmpeg-1011` and `.links` (646 MB).

## Phase 3 Architecture (A, up-front plan review, round 2) - 2026-12-10T03:25:35+00:00
- **Decided:** PASS, with 0 block and 5 warn findings (docs/handoffs/0304-playwright-cache/handoff-A.md).
  - Round 1 block 1 is resolved. There is no `.used` file and Prepare records no use. An entry expires 30 days after harvest (manifest mtime), the cap evicts the oldest harvest first down to 90%, and AC5 is rewritten. This is the same rule as #299's tool store.
  - Round 1 warns 2-8 are now the brief's Engineering rules 1-8.
  - Warns left:
    - (1) The Design line says `<browser>-<revision>.manifest` and rule 2 says `.sha256`. Ruled `.sha256`, the codebase's one suffix.
    - (2) Rule 1's move list leaves out `platform`, `shared_folder`, `PassSummary`, `new_staging` and StoreEntry `bytes`/`remove`. Locks stay in each cache, not passed to shared code. The `DEPENDENCIES_VALIDATED` skip is a `stage_harvest` parameter, empty for `runner_cache`.
    - (3) `remove_runner_folder` logs "Runner cache:", so let it take the cache name.
    - (4) Tokio's `RwLock` is write-preferring, so "Start never waits for another runner's copy" is too strong. The bound is one entry's copy. Re-hash under the shared lock, and take the exclusive lock only to evict.
    - (5) `PlaywrightCache` keeps its own remembered image for removing root-written folders.
- **Assumed:**
  - The re-review prompt gave no readable earlier-finding labels. B-1 in the handoff means round 1's finding 1, its only block.
  - The GitHub issue body was updated to match the brief (checked with `gh issue view 304`), and it still has the `.manifest` line.
- **Hedged:**
  - Finding 1 is a warn, not a block. Rule 2 is explicit, later and matches the codebase, so the handoff settles it for T and F without stopping the run for a one-word edit.
  - Finding 4 rests on Tokio's documented fair (write-preferring) `RwLock` policy. It was not measured on the lossy host's disk.
- **Evidence:**
  - Read: the brief and the amendment diff (8e0cd05); `runner_cache/mod.rs` (store, fill, harvest, pass, cap, copy, manifest and harvest helpers, `platform`, `shared_folder`); `tree.rs`; `lib.rs`; `package_cache.rs` (lock and image).
  - Also read: `docker.rs` (Prepare, `start_runner`, the runner- and package-cache seams, `remove_runner_folder`, `check_runner_cache`, the Cleanup arm, `parse_shared_folders_leftover_in` and its test wrapper); `main.rs` (module doc, cache wiring, `_MAX_GB` parses, hourly loops); the imports and test index of `tests/runner_cache.rs`.
  - Docs and settings: `docs/fleet-agent.md` "Runner cache" / "Disk use"; `CHANGELOG.md`; the reconciler's Start deadline.

## Phase 4 Tester (T, RED) - 2026-12-10T03:40:06+00:00
- **Decided:** RED is valid (docs/handoffs/0304-playwright-cache/handoff-T-red.md).
  - There are 10 tests in one new file, `crates/gridops-host-agent/tests/playwright_cache.rs`, with its own stand-in `docker`. No other test file and no `Cargo.toml` change.
  - The worktree has a compile RED: 8 errors, all on the contract the brief names (`playwright_cache` module, `with_playwright_cache`, `check_playwright_cache`). The untouched host-agent suites stay green.
  - Behind that, all 10 fail against a stub of today's behaviour, each on its own feature assertion.
  - A minimal scratch implementation passes all 10, and 22 plausible wrong implementations are each caught by the test meant for them.
  - Every store entry comes from a real Start, then the job, then Cleanup; there is no public `harvest`. The tests fix the manifest's location and meaning but not its text.
- **Assumed:**
  - A's round-2 warns are rulings. The manifest is `store/<name>.sha256` (finding 1), and no test asserts that Start never waits (finding 4).
  - "A mismatched or manifest-less entry is evicted from the store and not copied" means Prepare evicts a manifest-less entry. `fill_runner_tools` only skips one, so the AC2 test checks this.
  - `PlaywrightCache` need not be `Clone`; the tests build a second one over the same state dir.
- **Hedged:**
  - The manifest is checked as text only for containing `INSTALLATION_COMPLETE` and not `DEPENDENCIES_VALIDATED` (the brief's "the manifest leaves it out"). The format itself is shared with #299 and is proven by Prepare and the pass accepting it.
  - Not tested:
    - the `main.rs` settings parse, the helper-socket off rule and the hourly task (a binary with no tests);
    - the socket-runner mount (it needs absolute roots);
    - lock modes and fairness;
    - log wording (A finding 3);
    - the remembered image for root-written folders (A finding 5; the tests run as uid 1001).
  - These are left to S and the diff gate.
  - The `INSTALLATION_COMPLETE` and `DEPENDENCIES_VALIDATED` names and the `<browser>-<revision>` naming were read in playwright-core 1.63.0's bundle, not run.
- **Evidence:**
  - Commands: `cargo test -p gridops-host-agent --test playwright_cache` (8 contract errors) and the untouched suites (lib 32, dispatch 8, docker_gitlab 11, docker_runtime 4, git_cache 9, package_cache 7, runner_cache 17, version 1, all green). Stub v1 failed 10 of 10; stub v2 passed 10 of 10; each of 22 mutations was caught.
  - Lint: `cargo fmt -p gridops-host-agent --check` is clean. `cargo clippy --test playwright_cache -- -D warnings` is clean in scratch.
  - Playwright source: `playwright-core` 1.63.0 `lib/coreBundle.js:32532`/`:32710` (`INSTALLATION_COMPLETE`), `:33636` (`DEPENDENCIES_VALIDATED`), `:32704` (`replace(/-/g, "_") + "-" + revision`), and `:33540` (`.links`).
  - Pre-existing: `cargo clippy -p gridops-host-agent --lib -- -D warnings` fails on clean code at `helper.rs:188` and `native.rs:200`, with `--lib` only.

## Phase 6 Feature (F, implementation) - 2026-12-10T03:51:35+00:00
- **Decided:** Implemented against T's RED, and all 10 tests in `tests/playwright_cache.rs` pass (docs/handoffs/0304-playwright-cache/handoff-F.md).
  - #299's verified-tree mechanics move into a crate-private `verified_tree.rs`, and the small filesystem helpers plus `platform` into `tree.rs`. Both caches call them; `runner_cache` keeps its behaviour, and its 17 tests stay green.
  - The new `playwright_cache.rs` holds only what is Playwright-specific. It has its own `RwLock` (shared per entry copy and at Start; exclusive for eviction, harvest placement and orphan move-aside) and its own remembered image.
  - The `DEPENDENCIES_VALIDATED` skip is a `stage_harvest` parameter, empty for the runner cache.
  - In `docker.rs`: one `owned_environments` listing for both passes, `parse_shared_folders_leftover_in` takes a slice of roots, and `remove_runner_folder` takes the cache's name for its warning.
  - In `main.rs`: one `max_gb` helper and an hourly task of the cache's own.
  - Docs and CHANGELOG are written.
- **Assumed:**
  - A's round-2 warns are rulings: the manifest is `.sha256`, the lock bound is "one entry's copy", and the cache keeps its own image.
  - Cleanup finds the runner's folder from the container's mounts, as the runner cache does.
- **Hedged:**
  - An eviction re-checks the entry folder's dev/inode under the exclusive lock, so a harvest that replaced an evicted entry in between is not deleted. Inode reuse in that window is not guarded.
  - AC6's clippy command fails on master's own code: 7 `unused_async_trait_impl` errors in untouched files across four crates. With only that lint allowed, the workspace is clean. They are not fixed here (out of scope).
- **Evidence:**
  - `cargo test -p gridops-host-agent`: all suites green, playwright_cache 10/10 and runner_cache 17/17.
  - `cargo clippy --workspace --all-targets --keep-going -- -D warnings -A clippy::unused_async_trait_impl` is clean.
  - The evidence appendix is docs/handoffs/0304-playwright-cache/evidence.md.

## Phase 7 Tester (T, GREEN) - 2026-12-10
- **Decided:** PASS. The suite is GREEN (playwright_cache 10/10, runner_cache 17/17, workspace tests all ok), and F changed no test file, so none needed repair (docs/handoffs/0304-playwright-cache/handoff-T-green.md).
- **Assumed:** The 7 `unused_async_trait_impl` clippy errors are pre-existing toolchain-lint debt (none of the seven files is in the diff; T-red saw two on clean code), so they are not a reason to send F back.
- **Hedged:** AC6's literal clippy command still fails on those errors; I flagged it for O/S/the operator instead of blocking.
- **Evidence:** `cargo test -p gridops-host-agent` and `cargo test --workspace` all ok; `cargo clippy --workspace --all-targets --keep-going -- -D warnings -A clippy::unused_async_trait_impl` clean; a scratch mutation (any name accepted, marker ignored) failed 2 of 10 tests.

## Phase 8 Architecture Reviewer (A, anti-duplication) - 2026-12-10
- **Decided:** PASS. F folded the verified-tree code into one shared `verified_tree.rs` and `tree.rs`, and `playwright_cache.rs` has only Playwright-specific logic (docs/handoffs/0304-playwright-cache/handoff-A-dup.md).
- **Assumed:** Reusing `runner_cache::BYTES_PER_GB` meets the brief's "no second BYTES_PER_GB".
- **Hedged:** The constant lives in `runner_cache` rather than a neutral module. I recorded it as a warn, not a block.
- **Evidence:** A grep for the moved function names in `src/` shows each defined once; the `docker.rs`/`main.rs` diffs show the shared helpers `owned_environments`, `remove_runner_folder` and `max_gb`.
