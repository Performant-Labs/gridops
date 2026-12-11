# [#335](https://github.com/Performant-Labs/gridops/issues/335) Prefetch new Playwright browser revisions into the browser cache

- Title (Conventional Commit): feat(host-agent): prefetch new Playwright browser revisions into the browser cache
- Closes (PR body): #335
- Rigor: in-session

The issue body follows; it is the spec. It extends the Playwright browser cache: read `crates/gridops-host-agent/src/playwright_cache.rs`, the shared `verified_tree` helpers it uses, the runner-cache pass it mirrors, and the "Playwright browser cache" section of `docs/fleet-agent.md` first.

Operator rulings (fixed; do not reopen):
- Reuse the existing harvest path for prefetched installs; build no second store-writing path.
- Never pull an image for the prefetch; use a GitHub runner image already on the machine. If none is present, log it and skip.
- The prefetch container never gets the Docker socket, the package cache, the state directory or any credential.
- No change to what a job's container gets.
- Tests use a fake registry and a fake container runtime; no test downloads a browser.

Amendment after the architecture review (BLOCK on how a version maps to browser revisions), operator choice **Option B**:
- The pins come from Playwright's own resolver, never from parsing the package: in the hardened prefetch container the agent runs `npx --yes playwright@<version> install --dry-run <kinds>` and reads the "Install location" lines for the `<browser>-<revision>` folder names (Playwright applies its Linux `revisionOverrides` itself). The registry read stays the version only (`version` from the `latest` document).
- If every named folder is already in the store, nothing is installed. Otherwise the same container image runs `npx --yes playwright@<version> install <kinds>`. Both runs use the hardened container below; `<version>` is validated (semver characters only) and passed as argv, never inside a `sh -c` string.
- `<kinds>` is derived from the store's browser names: `chromium` or `chromium_headless_shell` becomes `chromium` (Playwright installs both and ffmpeg), `firefox` becomes `firefox`, `webkit` becomes `webkit`; `ffmpeg` alone adds nothing.

Rulings from the review (warn findings 2-9), adopted as written in handoff-A.md:
- Placement: the no-Docker side (registry read, store-lacks check, sighting scan, decision state) lives in `playwright_cache` (a `playwright_cache/prefetch.rs` submodule is fine). The Docker side is one pub async fn in docker.rs beside `check_playwright_cache`. `playwright_cache` never imports `crate::docker`; `DockerRuntime` gets no prefetch field; Prepare, Start, Cleanup and `runner_args` are untouched.
- Reuse: call `harvest` unchanged, after `make_readable`; create the folder with `tree::shared_folder` and remove it with `remove_runner_folder`. Nothing outside `harvest` stages, places, renames into `store/` or writes a manifest.
- Container: follow `verify_npm_cache`: a fixed name per cache root (also enforcing one prefetch per agent), remove a leftover container first, `docker rm -f` on timeout. A sibling of `throwaway_run`, not `throwaway_run` itself. Flags: `--rm --pull=never --cap-drop ALL`, a non-root `--user`, `--memory`, exactly one `--mount` (the prefetch folder as `PLAYWRIGHT_BROWSERS_PATH`), no `io.gridops.fleet.environment` label, network on.
- Image: `PlaywrightCache::image()` only, as `verify_package_cache` does; no image scan, pull or persistence. Right after an agent start no image is known, so the start-time check skips (logged) and backs off until a GitHub runner has run; document this.
- Folder: a new `playwright-cache/prefetch/`, not `runners/`, not `staging/`, not outside the state directory.
- Scheduler: sightings by polling `runners/*/` with `children` + `browser_name`, no file-watch dependency. The single-flight flag, the 1 h `not_before` back-off, the daily due time and the set of sighted revisions live in one library object shared by clones, with an injectable interval as `with_warm_interval`. main.rs only spawns the loop.
- Settings and HTTP: a pure parser like `enabled`; main.rs warns when the Playwright cache is off (including because of the helper socket). The registry URL is a const with a "For tests" override like `with_upstream`; plain HTTP only on loopback. The reqwest client has timeouts, a user agent and a bounded body. Log lines start "Playwright cache:". Add the setting to main.rs's module doc and the Settings table.
- Docs and comment sweep: playwright_cache.rs's module doc (jobs install the builds; "four" folders), and in fleet-agent.md the Layout list (`prefetch/`), Integrity and trust ("The browsers come from a job"), the first-job note, Disk use, and the new prefetch subsection.

## Problem

The Playwright browser cache (`GRIDOPS_AGENT_PLAYWRIGHT_CACHE=on`) stores a browser only after a job has downloaded it: each new Playwright release's browsers are first downloaded by a job, which on a machine with a slow uplink costs that job about 4 minutes per browser set. When a repository bumps Playwright (Renovate bumps to the newest release), every job that starts before the first one finishes and is harvested downloads the same revision again. On the lossy host, with a lossy ~2 MB/s uplink, a bump makes a burst of concurrent jobs each pay the download.

## Design

Opt-in per machine with `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH=on`, which needs the Playwright cache on (otherwise a warning naming the setting, and no prefetch). Off by default: nothing changes.

**(a) Ahead of time.** On agent start and then once a day, the agent asks the npm registry for the latest `playwright-core` version (`https://registry.npmjs.org/playwright-core/latest`, the version only). If the store lacks any browser that version pins, of the kinds the store already holds (for example `chromium`, `chromium_headless_shell`, `ffmpeg`; a machine whose jobs never used Firefox does not get Firefox), the agent installs them:
- in a throwaway container of a GitHub runner image already present on the machine (never pulled for this), run as a non-root user, with network, with no Docker socket, no other mount, and memory and time limits;
- `npx --yes playwright@<version> install <browsers>` into a fresh agent-owned folder mounted as `PLAYWRIGHT_BROWSERS_PATH`, exactly as a job's install would write it;
- then that folder goes through the existing harvest unchanged (`INSTALLATION_COMPLETE` marker, link and file-type refusals, hashing into staging, manifest, rename into the store), and is removed.

**(b) Fallback, on a revision a job is downloading.** While runners run, the agent watches their Playwright folders (which it owns) for a `<browser>-<revision>` folder whose revision the store lacks. On the first such sighting it runs (a)'s check at once instead of waiting for the day. That covers a bump that lands before the daily check: only the jobs that start before the prefetch finishes still download.

## Rules

- One prefetch at a time per machine; a sighting during a prefetch does not start a second.
- A failed registry read, image lookup, container start, install or harvest is logged as a warning with the reason, backs off (retried no sooner than an hour later, and the next daily check), and never affects a runner's preparation, start or cleanup.
- The prefetched store entries are like harvested ones in every respect: same manifest, same hourly re-hash, same 30-day expiry, same size limit and eviction.
- The trust model is unchanged in kind (the cache already stores what a job's install wrote), and narrower here: the agent itself chose the version and ran the official installer.
- Nothing in the job's environment changes. No workflow change is needed.

## Acceptance

1. With the setting on and a store holding `chromium-N`, `chromium_headless_shell-N` and `ffmpeg-M`, a registry answer naming a newer version that pins `chromium-N+1` etc. leads to a prefetch, and the next runner's Prepare copies `chromium-N+1` into its folder. Tests use a fake registry and a fake container runtime that answers the dry run; no real download.
2. A version whose browsers (per the dry run) the store already has installs nothing: one dry-run container, no install container.
3. A runner folder showing an incomplete `chromium-K` the store lacks triggers the check once, even with several runners showing it.
4. A failing install or registry read is logged, backs off, and leaves runners unaffected; a partial install is never stored.
5. With the setting off, or the Playwright cache off, no registry read and no container (existing tests unchanged).
6. `docs/fleet-agent.md` documents the setting, what it downloads and when, its logs, and its failure behaviour.
