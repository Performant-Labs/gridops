# Decision journal: #335 Prefetch new Playwright browser revisions into the browser cache

## Phase 3 Architecture (A, up-front plan review) - 2026-12-11T14:47:40+00:00
- **Decided:** BLOCK on 1 completeness finding, plus 8 warn findings, 6 of them rulings (docs/handoffs/0335-playwright-prefetch/handoff-A.md).
  - (1, block) The brief never names where the agent learns the `<browser>-<revision>` folders a playwright-core version pins. "The version only" from the registry rules out reading them there, because the `latest` document has no revisions; they are in `browsers.json` inside the tarball. Acceptance 2's "no container" rules out Playwright's own resolver. The amendment must choose option A (the tarball's `browsers.json`, with an archive reader and Playwright's naming rules in Rust) or option B (a dry-run in the prefetch container, with Acceptance 2 reworded).
  - (2) The no-Docker side goes in `playwright_cache`, optionally a `playwright_cache/prefetch.rs` submodule, and the Docker side in `docker.rs` beside `check_playwright_cache`. `DockerRuntime` gets no prefetch field. `playwright_cache` never imports `crate::docker`.
  - (3) `harvest` stays the only store writer. Reuse `make_readable`, `remove_runner_folder` and `shared_folder`. This floor is checked at Phase 7.
  - (4) The install container follows `verify_npm_cache`: a fixed name per cache root, leftover removal, `docker rm -f` on timeout. Its args builder lives on the cache. It is a sibling of `throwaway_run` with network, no caps, a non-root `--user`, `--memory` and one mount, and has no runner label. The version is validated and passed as argv only.
  - (5) The image is `PlaywrightCache::image()` only, with no scan, pull or persistence. The start-time check therefore normally skips and backs off until a GitHub runner has run.
  - (6) The folder goes in a new `playwright-cache/prefetch/`. `runners/` and `staging/` each conflict with existing sweeps or documented invariants, and a folder outside the state directory fails under `PrivateTmp=true`.
  - (7) Sightings are found by polling `runners/*/` with `children` + `browser_name`, with no file-watch dependency. The single-flight, back-off and sighted-revision state lives in one library object, testable with an injectable interval. `main.rs` only spawns the loop.
  - (8) The setting is parsed by a pure function like `enabled`. The warning when the cache is off is logged in `main.rs`. The registry URL has a const default and a "For tests" builder override (as `with_upstream`/`with_app_api`), and plain HTTP is allowed only on loopback. The client has timeouts and a bounded body, and log lines start `Playwright cache:`.
  - (9) A docs and comment sweep: the module doc ("four" folders), Layout, Integrity and trust ("come from a job"), the first-job note and Disk use.
- **Assumed:**
  - With no `survey.md`, the brief and the code it names stand in for the Reuse map.
  - The brief's spec text is issue #335 as the brief quotes it. The live issue has no comments, checked with `gh api`.
  - From knowledge of the npm registry and playwright-core, not fetched in this review: the `latest` document carries no browser revisions, and `browsers.json` is in the package tarball with hyphenated names and per-host `revisionOverrides`.
- **Hedged:**
  - Finding 1 could be called correctness ("the version only" contradicts what is needed) as well as completeness. It is filed as completeness because the missing piece is the source.
  - Finding 5's start-time skip may not be what the operator wants from "on agent start". That is flagged for the amendment, not ruled.
  - Finding 6 reads "never gets … the state directory" as "sees only its own folder", following the runner-folder precedent. The operator may confirm or overrule it.
  - Runtime matters were not reviewed: whether the runner image has `npx` on PATH, the container user's HOME for npm's cache, and whether `install chromium` also installs `chromium-headless-shell`/`ffmpeg`. Those belong to F and T.
- **Evidence:**
  - Read in full: `playwright_cache.rs`, `verified_tree.rs`, `git_cache/warm.rs` and `deploy/systemd/gridops-host-agent.service`.
  - Read in part:
    - `docker.rs`: the Playwright impl, `check_playwright_cache`, `make_readable`, `throwaway_run`, `remove_runner_folder`, `owned_environments`, `verify_npm_cache`, `remove_container`, `verify_package_cache`, `docker_within`, `ensure_image`, `start_runner`, Cleanup;
    - `main.rs` (the module doc, `serve`, the cache constructors and timers), `package_cache.rs` (`npm_verify_args`), `native.rs` (`latest_release`, `download`), `client.rs`, `tree.rs`, `git_cache/mod.rs` (`with_upstream`, `with_app_api`) and `git_cache/app.rs`;
    - `tests/playwright_cache.rs` (the stand-in Docker and its PATH rerun, the setting test);
    - `docs/fleet-agent.md` (Settings, Playwright browser cache).
  - Searched for: `reqwest`, `flate2`, `tar`, `notify`/inotify across the crates; the workspace dependency set; `--name`/`--user`/`--memory` in `docker.rs`.
  - Format precedent: `docs/handoffs/0327-warm-private-mirrors/handoff-A.md`.

## Phase 3 Architecture (A, up-front plan review, round 2) - 2026-12-11T14:58:23+00:00
- **Decided:** PASS, with no block findings and 5 warn findings (docs/handoffs/0335-playwright-prefetch/handoff-A.md). Round 1's review is kept below it word for word, because the brief adopts its findings 2-9 "as written in handoff-A.md".
  - (R-1, resolves round 1's block finding 1) The amendment picks Option B. The pins come from `npx --yes playwright@<version> install --dry-run <kinds>` in the hardened prefetch container, the registry read stays the version only, and Acceptance 2 becomes "one dry-run container, no install container".
  - (1) The argument builders for the two runs and the dry-run parser go in `playwright_cache`, following `npm_verify_args` and `no_runner_running`. The parser keeps only names that pass `browser_name` and builds no path from them. An output that names no folder is a failure, not "nothing missing".
  - (2) Names outside the `<kinds>` mapping add nothing. An empty `<kinds>` starts no container, because `playwright install` with no names installs the default set.
  - (3) Each check uses one `prefetch/` child, made before the dry run, mounted by both runs and removed on every exit path, including "nothing to install".
  - (4) The two runs get two named time limits through `docker_within` (`DOCKER_LIMIT` is 10 min), with `remove_container` on the fixed name before each run and after any failed ending.
  - (5) The docs say each check downloads the `playwright` package, in the dry run and again in the install.
- **Assumed:**
  - The task text's "(none could be read)" means the driver could not parse round 1's labels. B-1 therefore names round 1's finding 1, that round's only block finding.
  - `playwright` and `playwright-core` are published at the same version, so the `playwright-core` `latest` version is a valid `playwright@<version>`.
- **Hedged:**
  - Right after a release, `playwright@<v>` may briefly fail to resolve. The brief already counts that as an install failure (warning and back-off), so the design does not change.
  - Runtime matters remain F's and T's, not reviewed here: `npx` on the remembered image's PATH (pl-runner has it at `/usr/local/bin/npx`, other GitHub runner images may not), a writable HOME for the chosen non-root `--user`, and the exact wording of the dry run's output in the targeted Playwright versions.
- **Evidence:**
  - Read: the amended brief (b681dae diff) and round 1's `handoff-A.md` and decisions.
  - Read in part:
    - `playwright_cache.rs`: module doc, `enabled`, `browser_name`, `PlaywrightCache` folders, `image`, `harvest`, `complete_installs`;
    - `docker.rs`: `verify_package_cache`, `delete_cargo_evictions`, `verify_npm_cache`, `npm_verify_container`, `remove_container`, `remove_runner_folder`, `check_playwright_cache`, `make_readable`, `throwaway_run`, `DOCKER_LIMIT`, `docker`/`docker_within`;
    - `package_cache.rs`: `no_runner_running`, `npm_verify_args`;
    - `tests/playwright_cache.rs`: the stand-in Docker;
    - `.github/runner/Dockerfile`.
  - Checked that no code changed since e5695fa.

## Phase 4 Tester (T, RED) - 2026-12-11T15:24:18+00:00
- **Decided:** RED is valid (docs/handoffs/0335-playwright-prefetch/handoff-T-red.md). 12 tests are in one new file, `crates/gridops-host-agent/tests/playwright_prefetch.rs`, with its own stand-in `docker` that also plays Playwright's `npx`, and a loopback stand-in registry.
  - The contract: `playwright_cache::prefetch_enabled`, and `playwright_cache::Prefetch` (`new`, `with_registry`, `with_warm_interval`, `Clone` with shared state). `docker::prefetch_playwright_browsers(&Prefetch)` is one round of the loop, answering `()`.
  - The behaviour is pinned at the round level: the sightings, the decision and the check are observed through registry reads, `docker run` argv and the store. No pure helper (args builder, parser, kinds mapping) is made public for the tests, so F keeps its internal shape. Its behaviour is pinned through the argv and the store.
  - Back-off is told apart from "not due yet" with a 1 ms daily interval. A failure must block even a due daily check.
- **Assumed:**
  - The dry run's output format is playwright-core 1.63.0's, captured by running its own `install --dry-run` locally with no download.
  - "Retried no sooner than an hour later" covers every trigger, the daily check included. The tests do not fix whether a sighting during a back-off is kept for later.
  - A missing runner image is a failure that backs off (A round 1, finding 5). Its log level is not fixed.
  - A complete-looking folder from a failed install is not stored (A round 2, finding 3: "harvested only after a successful install").
- **Hedged:**
  - The test forbids `--network host` as well as `none`. "Network on" does not strictly forbid host, but host networking would expose the agent's loopback services.
  - The bounded-body case uses 32 MiB, so any bound F picks below that passes.
  - The time limits, `rm -f` after a timeout and non-loopback plain HTTP are left to A-dup and S. They cannot be observed without waiting for a limit or using a routable address.
- **Evidence:**
  - Compile RED in the worktree: 4 errors, all missing contract items.
  - Stub v1 in a /tmp scratch copy: 12/12 fail on their own assertions. The first draft of the no-image test passed, so a positive control was added.
  - Stub v2: 12/12 pass, 5 runs in a row.
  - 26 mutations applied: the 25 harmful ones were all caught, and the one harmless form is explained in the handoff.
  - The scratch copy shared the run's target dir and left a stale test binary. It was cleared with `cargo clean -p gridops-host-agent`, and the scratch was deleted.

## Phase 6 Feature (F, implementation) - 2026-12-11T15:38:58+00:00
- **Decided:** All 12 RED tests pass, as does the whole host-agent suite. CI's fmt and clippy gates are clean (docs/handoffs/0335-playwright-prefetch/handoff-F.md).
  - The no-Docker side is a new `playwright_cache/prefetch.rs`: `Prefetch` with shared `Arc<Mutex<State>>`, a `Check` single-flight guard, the registry read, `Version`, `prefetch_args` and `pinned_folders`. The Docker side is `docker::prefetch_playwright_browsers` and its helpers, beside `check_playwright_cache`. `main.rs` warns or spawns a 30 s loop.
  - The order inside a check is: leftovers, image, kinds, registry, folder, dry run, lacking check, install, `make_readable`, `harvest`, post-harvest check, then removal on every path.
  - A failure blocks every check for 1 h, and the next check is due when that hour ends. An empty `<kinds>` is a success (info log, next daily).
  - The container runs as the agent's own uid:gid (nobody if the agent is root), with `HOME`/`--workdir` set to `/tmp`, `--security-opt no-new-privileges` and `--memory 2g`. The limits are 5 min for the dry run and 1 h for the install.
  - `npm_verify_container`'s hashing moved into a shared `cache_container(prefix, root)`, and the npm name is unchanged.
- **Assumed:**
  - "Retried no sooner than an hour later" means one hour after a failure, as A's finding 5 implies ("backs off until a GitHub runner has run"). It does not mean waiting for the next daily check.
  - Sightings during a running check or a back-off may be consumed. The tests leave this open.
  - Playwright writes the `PLAYWRIGHT_BROWSERS_PATH` it is given verbatim in its `Install location:` lines, so the parser requires the `/gridops-playwright/` prefix.
- **Hedged:**
  - Each run's `npx` needs a writable `HOME` when the uid is not in the image's passwd. `HOME=/tmp` is set for that, but it was not verified against a real image.
  - A failure that persists (for example, an image without `npx`) retries hourly: one registry read and one dry-run container per hour.
  - The time limits, `rm -f` after a timeout and refusing non-loopback HTTP are untested, as T's handoff already lists.
- **Evidence:**
  - `cargo test -p gridops-host-agent`: every suite passes. `playwright_prefetch` passed 12/12 in 4 runs in a row.
  - `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` both exit 0.
  - The unchanged-code facts the change relies on are in evidence.md.

## T (Phase 7, GREEN + Tier 2)
- **Decided:** PASS. The suite is GREEN (playwright_prefetch 12/12, whole crate green), fmt and CI clippy clean; no test needed repair.
- **Assumed:** the `main.rs` loop and warning are covered by reading, since the binary has no tests.
- **Hedged:** runtime behaviour against a real image (`npx`, `HOME`, real dry-run output) is not headlessly verifiable; failures degrade to a warning plus back-off.
- **Evidence:** a mutation that removed `make_readable` before `harvest` made `a_newer_version_is_prefetched_and_the_next_prepare_copies_it` fail; reverted. `evidence.md` excerpts match the source verbatim.

## A (Phase 7, anti-duplication gate)
- **Decided:** PASS. F extended `PlaywrightCache` (prefetch.rs submodule), reused `harvest`, `make_readable`, `shared_folder`, `remove_runner_folder`, `remove_container`; the only shared-code edit is the spec'd `cache_container` refactor.
- **Assumed:** the sibling `prefetch_container` (not `throwaway_run`) and the fresh registry client are deliberate per the brief; no reusable helper existed to extend.
- **Hedged:** three warns (container-helper shape, client/version validation echoing `native.rs`, blocking stat) for O to weigh; none is a parallel path.
- **Evidence:** read the diff base..head of docker.rs, main.rs, playwright_cache.rs and all of prefetch.rs; grepped for other store-writing code and HTTP clients.
