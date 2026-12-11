# Handoff-F: Phase 6 - Run the skipped start-time Playwright prefetch at the first Prepare that names the runner image

**Date:** 2026-12-11
**Branch:** fix/335-prefetch-image-at-prepare (code base 4cd372a)
**Issue:** #335

## What was done

- `crates/gridops-host-agent/src/playwright_cache/prefetch.rs`
  - `State` gets a new `awaiting_image: bool` field.
  - `Prefetch::begin()` now gates every check kind on a known runner image (`self.cache.image()`), after the running and back-off gates:
    - **First round with no image:** sets the flag, logs one `info` line (`Playwright cache: no runner image yet, so the prefetch check waits until a GitHub runner is prepared or started`) and returns `None`.
    - **Later rounds with no image:** return `None` silently.
    - **First round once the image is known:** with `due == None` and the flag set, the check starts with the reason `the runner image is now known`. If the image was known at the very first round, the reason is still `at agent start`.
  - `due` and `not_before` are not touched while waiting, and `Check::finish(bool)` is unchanged.
  - The module doc, `State`, `Prefetch::new`, `begin` and `Check::image` comments are updated.
- `crates/gridops-host-agent/src/docker.rs`
  - `DockerRuntime::prepare` calls `cache.remember_image(&image)` inside the existing GitHub-only Playwright block, after `ensure_image` and before `fill_runner_folder`.
  - `prefetch_check`'s defensive no-image error now says "prepared or started".
  - The doc comments of `with_playwright_cache` and `prefetch_playwright_browsers` are updated.
- `crates/gridops-host-agent/src/playwright_cache.rs`: comment updates only. The remembered image is now "prepared or started", and the prefetch runs in it.
- `crates/gridops-host-agent/src/main.rs`:
  - The `start_playwright_prefetch` doc now names Prepares and Starts.
  - The startup log no longer says "checked now". It says "checked once a GitHub runner's image is known, then daily, …".
- `docs/fleet-agent.md`, the prefetch section:
  - **When.** The start-time check runs at most 30 s after the first GitHub Prepare (or Start), which is when the image is learned. Waiting is logged once at info and sets no back-off.
  - **The container.** Now reads "prepared or started".
  - The old "logs a warning and is tried again an hour later" paragraph is removed.
  - **Failures.** "a missing runner image" is removed.
  - **Logs.** Adds the waiting info line and the `(the runner image is now known)` reason.

## Design decisions

- **Where the image decision lives.** Per A's ruling 1, it is in `begin()`, not as a third outcome of `finish`. Alternative: keep the decision in `prefetch_check` and add a "skipped, still owed" outcome. That was rejected because:
  - it would set `running` every 30 s while waiting;
  - it would log `prefetch check (at agent start)` every round;
  - it would run leftover removal every round, and that removal can warn "no image to remove it with yet".
- **Read the image before taking the state lock**, like `store_names`/`runner_revisions`. The prefetch then never holds the two mutexes together.
- **The image gate comes after the running/back-off gate.** A round in a back-off, or with a check already running, still returns `None` without touching the flag. The image cannot be cleared once known, so a back-off with no image cannot happen in practice anyway.
- **Sightings while waiting** are recorded into `sighted` (unchanged code) and do not trigger again later. The image-known check covers them, since every check prefetches the latest release. A hedged this the same way.
- **`awaiting_image` is never reset.** It is read only while `due == None`, and after the first check `due` is always `Some`.
- **Prepare remembers the tag** (`prepare.image`), and Start overwrites it with what it ran (A ruling 2). This is safe because the prefetch runs with `--pull=never` and `ensure_image` has just made the tag local.

## Reuse / extend-vs-new

All changes extend existing objects; nothing new was created:
- `Prefetch`/`State`/`begin()`: one field and one branch.
- The existing filtered Playwright block of `DockerRuntime::prepare`: one call to the existing `PlaywrightCache::remember_image`.

There is no new helper, block, channel or setting.

## Architecture notes for A

- Layers touched:
  - `prefetch.rs`, the decision layer: private state only.
  - `docker.rs`, the runtime: one call inside an existing block.
- There is no new dependency, no public-interface change (`begin` stays `pub(crate)`, `State` stays private), no channel from the runtime to the prefetch, and no protocol, server or setting change.
- One shared field changes meaning: `PlaywrightCache.image` now holds the last image *prepared or started*, not only started. Its other readers get the image sooner, which is benign because the image is local after `ensure_image`:
  - leftover removal in the hourly pass;
  - removal after a failed Start.

## Deviations from spec / wireframe

None. The wireframe is N/A.

## Tier 1 self-check (incl. tests now GREEN)

All commands ran under the run's build env and process guard.

- `cargo fmt --all -- --check` → clean.
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` → `Finished`, no warnings.
- `cargo test -p gridops-host-agent --locked --test playwright_prefetch`:

```
test with_no_runner_image_yet_the_check_waits_and_runs_at_the_first_prepare_that_names_it ... ok
test after_the_wait_for_an_image_a_failed_check_still_backs_off_an_hour ... ok
test a_gitlab_prepare_does_not_make_the_runner_image_known ... ok
...
test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.94s
```

- Full workspace, `cargo test --workspace --locked`: every `test result: ok`, with no `FAILED` and no `panicked`, `EXIT=0`. The largest suites: 451 passed (1 ignored), 196 passed (4 ignored), 183 passed, 170 passed, 117 passed.
- The final tree has comment-only reflows made after the workspace run. On it, fmt and clippy were re-run (both clean), and so was `cargo test -p gridops-host-agent --locked`: all suites ok, including `playwright_prefetch` 14/14.

## Evidence appendix

None. The tests rely on no behaviour outside the diff beyond what `handoff-A.md` already cites (no clearing of `PlaywrightCache.image` exists; `ensure_image` precedes the Playwright block in `prepare`).

## Tests that look wrong (for T)

None.

## Known issues

None.

## Files changed

- crates/gridops-host-agent/src/playwright_cache/prefetch.rs
- crates/gridops-host-agent/src/docker.rs
- crates/gridops-host-agent/src/playwright_cache.rs
- crates/gridops-host-agent/src/main.rs
- docs/fleet-agent.md
