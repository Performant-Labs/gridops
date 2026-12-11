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

## Problem

The Playwright browser cache (`GRIDOPS_AGENT_PLAYWRIGHT_CACHE=on`) stores a browser only after a job has downloaded it: each new Playwright release's browsers are first downloaded by a job, which on a machine with a slow uplink costs that job about 4 minutes per browser set. When a repository bumps Playwright (Renovate bumps to the newest release), every job that starts before the first one finishes and is harvested downloads the same revision again. On Io, with a lossy ~2 MB/s uplink, a bump makes a burst of concurrent jobs each pay the download.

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

1. With the setting on and a store holding `chromium-N`, `chromium_headless_shell-N` and `ffmpeg-M`, a registry answer naming a newer version that pins `chromium-N+1` etc. leads to a prefetch, and the next runner's Prepare copies `chromium-N+1` into its folder. Tests use a fake registry and a fake container runtime; no real download.
2. A registry answer whose browsers the store already has does nothing (no container).
3. A runner folder showing an incomplete `chromium-K` the store lacks triggers the check once, even with several runners showing it.
4. A failing install or registry read is logged, backs off, and leaves runners unaffected; a partial install is never stored.
5. With the setting off, or the Playwright cache off, no registry read and no container (existing tests unchanged).
6. `docs/fleet-agent.md` documents the setting, what it downloads and when, its logs, and its failure behaviour.
