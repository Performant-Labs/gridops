# Decision journal: #335 Run the skipped start-time Playwright prefetch at the first Prepare that names the runner image

## Phase 3 Architecture (A, up-front plan review) - 2026-12-11T16:49:31+00:00
- **Decided:** PASS. No block findings and 3 warn findings, 2 of them rulings (docs/handoffs/0335-prefetch-image-at-prepare/handoff-A.md).
  - (1) The "no image" decision lives in `Prefetch::begin()`, the decision layer of `prefetch.rs`, which needs no Docker.
    - `Check::finish(bool)` keeps its contract; there is no third outcome.
    - One explicit `State` flag ("awaiting image"). `due` stays `None` and `not_before` is untouched.
    - One `info` line on the first waiting round, then silence.
    - The check runs at the first round with the image known, with the reason `the runner image is now known`.
    - Every check kind is gated on a known image. Leftover removal stays inside the check, so it waits for the image.
    - `prefetch_check`'s `image.context` stays as an unreachable defensive failure, with updated text.
    - No channel from `DockerRuntime` to `Prefetch`.
  - (2) Prepare calls `cache.remember_image(&image)` inside the existing GitHub-only Playwright block of `DockerRuntime::prepare` (`docker.rs:172-178`), before `fill_runner_folder`.
    - No new block or helper, and no GitLab remember.
    - Start keeps its remember and overwrites the value with what it ran.
    - The package and runner caches are unchanged.
  - (3) A doc and comment sweep where "the last runner started" and "at agent start" are stated: `playwright_cache.rs`, `prefetch.rs`, `docker.rs`, `main.rs` (including the startup log "checked now"), and five spots in the `docs/fleet-agent.md` prefetch section (When, The container, the warning paragraph, Failures' "a missing runner image", Logs).
- **Assumed:**
  - With no `survey.md`, the objects the brief names serve as the Reuse map.
  - The remembered image is never cleared, so once `begin()` gates on it, `prefetch_check`'s no-image branch cannot be reached. This was checked by reading every `remember_image` and `image()` site; no clearing exists.
  - Remembering the Prepare's tag (instead of Start's resolved image ID for a runner sharing the socket) is safe, because the prefetch runs `--pull=never` and the tag is local after `ensure_image`. The hourly pass and the removal after a failed Start also read the image, and they get it sooner. This is judged benign, not tested.
- **Hedged:**
  - Ruling 1 picks the explicit flag over "`due` stays `None`" alone, because the single info line needs memory that the skip was already logged. F may name the field differently.
  - What the reason reads when the image is already known at the very first round (a Prepare within the first 30 s) is left at `at agent start`, a cosmetic choice.
  - Sightings made while waiting are consumed into `sighted` and do not re-trigger later. The image-known check covers them, since every check prefetches the latest release.
- **Evidence:**
  - Read in full: `crates/gridops-host-agent/src/playwright_cache/prefetch.rs`.
  - Read in part:
    - `docker.rs`: `DockerRuntime` and `prepare`/`start_runner`, `add_package_cache`, `add_runner_cache`, the Playwright cache impl block, `check_playwright_cache`, `remove_runner_folder`, `prefetch_playwright_browsers`, `prefetch_check`, `prefetch_into`, `--pull=never`, `ensure_image`;
    - `playwright_cache.rs` (`PlaywrightCache`, `remember_image`, `image`);
    - `main.rs` (`start_playwright_prefetch`, the round loop, the runtime wiring);
    - `tests/playwright_prefetch.rs` (`Machine`, the helpers, `a_failed_registry_read_is_logged_and_backs_off`, `with_no_runner_image_yet_the_check_starts_no_container_and_backs_off`);
    - `docs/fleet-agent.md` `:1209-1290`;
    - issue #335 (Rules, Acceptance 7).
  - Searched for: every `remember_image` and `.image()` site in `src/`, and the tests that pin `docs/fleet-agent.md`.
  - Format precedent: `docs/handoffs/0327-warm-private-mirrors/handoff-A.md` and its `decisions.md`.

## Phase 4 Tests RED (T) - 2026-12-11T17:02:00+00:00
- **Decided:** RED valid (docs/handoffs/0335-prefetch-image-at-prepare/handoff-T-red.md).
  - Removed `with_no_runner_image_yet_the_check_starts_no_container_and_backs_off` (it pinned the old back-off rule). Added three integration tests in `tests/playwright_prefetch.rs`:
    - `with_no_runner_image_yet_the_check_waits_and_runs_at_the_first_prepare_that_names_it`;
    - `after_the_wait_for_an_image_a_failed_check_still_backs_off_an_hour`;
    - `a_gitlab_prepare_does_not_make_the_runner_image_known`.
  - The first test Prepares in a distinct tag (`PREPARED_IMAGE`), so "the dry run is in the prepared image" cannot be met by `IMAGE` from anywhere else. The stand-in reads the Playwright image from an optional `image` file.
  - The back-off test uses a runner sighting, not `with_warm_interval`, as the trigger the back-off must suppress. After a failure, `due` is an hour away anyway, so only a sighting or the `not_before` gate tells the cases apart.
  - The GitLab test ends with a GitHub Prepare and a dry run. Without that tail it would pass on today's code (an invalid RED), and the tail also pins that the owed check survives a GitLab Prepare.
  - The log assertions of test 1 come after its dry-run assertions, so the RED shows the headline failure first.
- **Assumed:**
  - The reason text is loose: `prefetch check (` plus "image", as in A's `the runner image is now known`. The brief says "a reason like".
  - The waiting info line contains `Playwright cache:` and "image" (A ruling 1's `… no runner image yet …`).
- **Hedged:**
  - I first added a leftover folder (mode 0555) to test that removal waits for an image. The agent removed it directly, since it owns it and can make it writable, and a folder the agent cannot remove can't be made without root. So I dropped that setup. The no-`WARN` assertion still covers removal spam whenever such a leftover occurs.
- **Evidence:**
  - RED run: `cargo test -p gridops-host-agent --test playwright_prefetch` → 11 passed, 3 failed, each at its post-Prepare assertion.
  - `cargo fmt --check` clean; `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` exit 0.
  - Probe in a throwaway `/tmp` copy: A's minimal change turns all 14 green. Three mutations (wait logged at warn, no `not_before` on failure, remember on a GitLab Prepare) each fail their own test.

## Phase 6 Implement (F) - 2026-12-11T17:40:00+00:00
- **Decided:** Implemented A's rulings 1-3 (docs/handoffs/0335-prefetch-image-at-prepare/handoff-F.md).
  - `State.awaiting_image` and an image gate in `Prefetch::begin()`, placed after the running and back-off gates:
    - the first waiting round logs one `info` line and returns `None`, and later waiting rounds stay silent;
    - `due` and `not_before` are untouched;
    - the first round once an image is known starts the check with the reason `the runner image is now known`.
  - `Check::finish(bool)` is unchanged.
  - `cache.remember_image(&image)` sits in the existing GitHub-only Playwright block of `DockerRuntime::prepare`, after `ensure_image`.
  - The comment and log sweep covers `prefetch.rs`, `docker.rs`, `playwright_cache.rs` and `main.rs`; the startup line no longer says "checked now".
  - `docs/fleet-agent.md` is updated in the five spots A listed.
- **Assumed:**
  - The image is never cleared, so `awaiting_image` needs no reset: it is read only while `due == None`.
  - The image is read before the state lock is taken, so the prefetch never holds the two mutexes together.
- **Hedged:**
  - Sightings made while waiting are consumed and do not re-trigger later. The check that runs once the image is known covers them, as A noted.
  - The waiting line's exact wording is not pinned beyond `Playwright cache:` plus "image".
- **Evidence:**
  - `cargo fmt --check` is clean.
  - Workspace clippy (as CI runs it) is clean.
  - `cargo test --workspace --locked` exited 0.
  - `playwright_prefetch` passed 14/14, including the 3 new tests.

## Phase 7 Verify GREEN + Tier 2 (T) - 2026-12-11
- **Decided:** PASS. The suite is GREEN and Tier 2 has no blocking issue (docs/handoffs/0335-prefetch-image-at-prepare/handoff-T-green.md). No test needed repair; F flagged none.
- **Assumed:** a headless stand-in-docker integration run is the right check here. There is no HTTP, UI or schema surface, so there is no smoke test, E2E or migration check to run.
- **Hedged:** the log wording is pinned only loosely by the tests. Docs and the comment sweep are not test-pinned; S checks them.
- **Evidence:**
  - fmt and clippy (as CI) are clean.
  - `cargo test --workspace --locked` exited 0 with no FAILED.
  - `playwright_prefetch` 14/14.
  - Mutation probe in a `/tmp` copy: removing `remember_image` in `prepare` fails exactly the 3 new tests.

## Phase 7 Anti-duplication gate (A) - 2026-12-11
- **Decided:** PASS (docs/handoffs/0335-prefetch-image-at-prepare/handoff-A-dup.md). F extended `DockerRuntime::prepare` and `Prefetch::begin`/`State` as the brief named; there is no parallel path.
- **Assumed:** repeating `remember_image` in Prepare and Start matches the sibling caches' pattern and the brief, so it is not duplication.
- **Hedged:** none.
- **Evidence:** diff 4d3ca8e..6b84849 read in full; `remember_image` callers grepped.
