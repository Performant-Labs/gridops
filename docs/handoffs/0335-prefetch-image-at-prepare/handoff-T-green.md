# Handoff-T-green: Phase 7 - Run the skipped start-time Playwright prefetch at the first Prepare that names the runner image

**Date:** 2026-12-11
**Branch:** fix/335-prefetch-image-at-prepare
**Issue:** #335
**Handoff-F reviewed:** docs/handoffs/0335-prefetch-image-at-prepare/handoff-F.md (its "Tests that look wrong" is "None")
**Handoff-T-red:** docs/handoffs/0335-prefetch-image-at-prepare/handoff-T-red.md

## GREEN confirmation

`cargo test -p gridops-host-agent --locked --test playwright_prefetch` (run under the run's build env and guard, rebuilt from this worktree): `14 passed; 0 failed`. The three Phase-4 tests all pass:
`with_no_runner_image_yet_the_check_waits_and_runs_at_the_first_prepare_that_names_it`, `after_the_wait_for_an_image_a_failed_check_still_backs_off_an_hour`, `a_gitlab_prepare_does_not_make_the_runner_image_known`.

**Spot-check that the tests pin behavior.** In a throwaway copy under `/tmp` (removed afterwards; the worktree was not touched), I commented out F's one production line in `DockerRuntime::prepare`, `cache.remember_image(&image)`. Exactly those 3 tests failed and the other 11 stayed green. So each depends on the Prepare learning the image. T-red had already shown each test catching its own mutation (warn instead of info, no `not_before`, remember on GitLab). After the probe I ran `cargo clean -p gridops-host-agent -p gridops-core` and rebuilt from the worktree, so the final 14/14 is from the real tree.

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| Format | `cargo fmt --all -- --check` | clean, PASS |
| Lint, as CI | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | `Finished`, no warnings, PASS |
| Full suite | `cargo test --workspace --locked` | exit 0; 33 `test result: ok` lines; no `FAILED`, no `panicked`, PASS |
| F's reported commands | same as F's handoff (fmt, clippy, `playwright_prefetch` 14/14, workspace) | identical results, no discrepancy |
| Server/API smoke | N/A: the change is host-agent internal; no HTTP surface, protocol or setting changed. The stand-in-docker integration tests drive the real `DockerRuntime::prepare` and `prefetch_playwright_browsers`. | N/A |

## Tier 2 results

- **Coverage of each criterion:**
  - Req. 1 (learn at Prepare, GitHub only): tests 1 and 3.
  - Req. 2 (no image is a skip: no container, no pull, no registry read, one info line, no warning, no back-off): test 1. It runs two waiting rounds and asserts no WARN and exactly one INFO line. PASS.
  - Req. 3 (next round, same `Prefetch`, no `with_warm_interval`): test 1. PASS.
  - Req. 4 (real failures still back off an hour): test 2, plus the existing back-off tests, still green. PASS.
  - Req. 5 (docs): see below.
  - Acceptance 7: test 1.
- **Test quality:** the three tests each name one behavior and fail in isolation at the feature assertion. They sit at the integration tier, the cheapest that crosses `prepare` and `begin()`. They do not duplicate each other or the 11 older tests; the superseded test was removed. The suite is proportionate: 3 new tests for 3 criteria. They assert observable behavior (docker calls, registry reads, log levels), not internals; the log wording is pinned only loosely (`Playwright cache:` plus "image"). PASS.
- **Type safety:** Rust. No `unsafe`, no new `unwrap`, no casts. The only change in `docker.rs` is one call to the existing `remember_image`. PASS.
- **Error handling:** the no-image error in `prefetch_check` stays as a defensive path. `begin()` now prevents it in normal operation. Failures (registry, dry run, install) still return through `finish(false)` and back off, which test 2 covers. PASS.
- **Concurrency/data integrity:** the image is read before the state lock, so the two mutexes are never held together. `remember_image` is already poison-safe. `awaiting_image` is read only while `due == None`. PASS. No store or schema change.
- **Security:** no new input, no auth change, no change to container hardening. The prefetch still runs `--pull=never` in a local image, and `ensure_image` has just made the Prepare's tag local. PASS.
- **Migration safety:** N/A (no schema).
- **Docs and comments (req. 5, A finding 3):** `docs/fleet-agent.md` says the start-time check runs at most 30 s after the first GitHub Prepare or Start, that waiting is an info line, and that it sets no back-off. The stale "logs a warning and is tried again an hour later" paragraph and "a missing runner image" are removed. The startup log no longer says "checked now". I swept the touched files for leftover "started with the cache" wording and found none. The text names no private host. PASS (S re-checks).
- **Playwright E2E:** N/A. The Playwright here is the browser cache being prefetched, not this repo's UI suite; no UI surface changed.

## Acceptance criteria status

1. Learn the image at Prepare, GitHub only: PASS (tests 1 and 3, mutation probe).
2. No image is a skip, not a failure (info once, no back-off, owed check runs at the first round after the image is known with reason "the runner image is now known"): PASS (test 1).
3. 30 s round, no wake channel: PASS, nothing added.
4. Real failures still back off an hour: PASS (test 2 and the existing tests).
5. Docs: PASS.
6. Server, protocol and setting names unchanged: PASS (diff touches only host-agent code and docs).

## Blocking issues

None.

## Advisory notes

- Sightings made while waiting for an image are consumed and do not re-trigger. The image-known check covers them, since every check prefetches the latest release (F hedged the same).
- `PlaywrightCache.image` now holds the last image prepared or started, so leftover removal and removal after a failed Start can use the Prepare's tag. This is benign because `ensure_image` has made it local.
- The log reason and waiting-line wording are not pinned past a loose substring, by design.
- The probe's `cargo clean -p` removed this run's cached build outputs for two packages; they were rebuilt by the final run.
