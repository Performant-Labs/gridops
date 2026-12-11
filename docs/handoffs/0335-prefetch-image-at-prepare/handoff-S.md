# Handoff-S: Phase 8 - Run the skipped start-time Playwright prefetch at the first Prepare that names the runner image

**Date:** 2026-12-11
**Branch:** fix/335-prefetch-image-at-prepare (HEAD 169772e; code base 4d3ca8e)
**Issue:** #335 (reopened; Rules, Acceptance 7)
**Brief:** docs/handoffs/0335-prefetch-image-at-prepare/brief.md
**Handoff-T reviewed:** docs/handoffs/0335-prefetch-image-at-prepare/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0335-prefetch-image-at-prepare/handoff-A.md (plan) and handoff-A-dup.md (anti-duplication)
**Handoff-F reviewed:** docs/handoffs/0335-prefetch-image-at-prepare/handoff-F.md
**Operator-facing report:** N/A (no visual surface; agent behaviour, logs and docs only)

## A precondition
Confirmed. A returned PASS on the plan (`handoff-A.md`, three warn findings, two of them rulings, no block) and PASS on the anti-duplication gate (`handoff-A-dup.md`, one warn that is a deliberate repeat of an existing call).

## T precondition
Confirmed. `handoff-T-green.md`: Tier 1 and Tier 2 PASS, "Blocking issues: None". F's "Tests that look wrong" is "None".

## Visual-diff-tool precondition
N/A. The project change is a Rust host-agent (decision state, one runtime call, log text, docs). It has no rendered surface, so the browser-tool and visual-diff preconditions, the pixel diffs and the HTML report do not apply.

## Preview / spec sanity check
The source of truth (issue #335 Rules and Acceptance 7, plus the brief) is internally consistent and matches conventions: a skipped check is an info line, not a failure; real failures keep their one-hour back-off; no protocol, server or setting change. No defect to flag, so no ADVISORY-HOLD.

## Visual diff results
N/A (non-visual).

## Evidence of my own
- Read in full: the brief, issue #335 (`gh issue view 335`), all five phase handoffs, `decisions.md`, the production and docs diff `4d3ca8e..HEAD` (6 files), `Prefetch::begin()`/`State`/`Check::finish` in `prefetch.rs`, `DockerRuntime::prepare` and `add_playwright_cache` in `docker.rs`, and the three new tests.
- `git diff --stat d8e3593 HEAD -- crates docs/fleet-agent.md` is empty: no source or doc change after F's commit. `git diff --stat 4cd372a d8e3593 -- crates/gridops-host-agent/tests` is empty: F did not touch T's tests. So T-green's results describe HEAD.
- I re-ran `cargo test -p gridops-host-agent --locked --test playwright_prefetch` under the run's build env and process guard, rebuilt from this worktree: `14 passed; 0 failed`, including the three new tests. (A confirmation of HEAD only; Tier 1 and Tier 2 remain T's.)
- Grepped the repo (outside `docs/handoffs/`) for the old wording ("started with the cache", "no GitHub runner has started", "checked now", "an hour later", "at agent start"). The remaining hits are the sibling runner and package caches (`runner_cache/mod.rs`, `package_cache.rs`), which keep remembering only at Start and are out of scope, the new and updated texts, and unrelated reconciler and health code.
- Grepped the added lines for private host, tailnet or account names, `TODO`/`FIXME`, `dbg!`/`println!`, `unwrap()` and `#[allow]`: none.

## Spec compliance

| # | Requirement (brief / issue) | Where | Compliant |
|---|---|---|---|
| 1 | Learn the image at Prepare, GitHub only, after `ensure_image` succeeds | `docker.rs:179`: `cache.remember_image(&image)` inside the existing `.filter(\|_\| !prepare.target.is_gitlab())` Playwright block, after `ensure_image` (`:151`), before `fill_runner_folder`. Start's `remember_image` (`:1098`) is kept. | YES |
| 1b | GitLab targets unchanged (no remember) | Same filter; test `a_gitlab_prepare_does_not_make_the_runner_image_known` asserts the GitLab Prepare succeeds, then that no check follows. | YES |
| 2a | No image: no container, one `info` line, no `BACK_OFF`/`not_before` | `prefetch.rs` `begin()`: after the running/back-off gate, `if !image_known` sets `awaiting_image`, logs one `info!` line the first time, returns `None`. `due` and `not_before` untouched; `Check::finish` unchanged. | YES |
| 2b | Check stays owed; `begin()` cheap while no image; reason "the runner image is now known" at the first round after | `awaiting_image` plus `due == None` yields `"the runner image is now known"`. If the image was known at the very first round the reason stays `at agent start` (A and F hedged this as cosmetic). The image is read before the state lock, so the two mutexes are never held together. | YES |
| 2c | Leftover removal must not loop or spam while waiting | Leftover removal lives in `prefetch_check`, which `begin()` no longer reaches without an image, so it waits for the image (the brief's "otherwise skip it until the image is known"). The waiting round logs one info line and nothing at `warn`. | YES |
| 3 | Round interval stays 30 s; no wake-up channel | `SIGHTING_INTERVAL` is still `Duration::from_secs(30)`; no channel, `Notify` or coupling from `DockerRuntime` to `Prefetch` was added. Docs say "at most 30 seconds later", which is accurate. | YES |
| 4 | Real failures still back off an hour; a sighting during a running check starts nothing; setting off means no registry read and no container | `finish(false)`, the running gate and `prefetch_enabled` are unchanged. Test `after_the_wait_for_an_image_a_failed_check_still_backs_off_an_hour` pins the back-off after the wait; the 11 older tests stay green. | YES |
| 5 | `docs/fleet-agent.md`: start-time check at the first GitHub Prepare; "no runner image yet" is an info line, not a warning | **When** rewritten (check runs as soon as an image is known, at most 30 s after the first GitHub Prepare or Start; waiting is info, once, no back-off); **The container** says "prepared or started"; the stale "logs a warning and is tried again an hour later" paragraph removed; **Failures** no longer lists "a missing runner image"; **Logs** adds the waiting info line and the `(the runner image is now known)` reason. | YES |
| 6 | Acceptance 7 (issue): no container before an image; a GitHub Prepare makes the very next round start the dry run in that image; same agent, no hour or day wait | `with_no_runner_image_yet_the_check_waits_and_runs_at_the_first_prepare_that_names_it`: same `Prefetch`, no `with_warm_interval`, a Prepare naming the distinct `PREPARED_IMAGE`; asserts the dry run and every `npx` run are in that image. | YES |
| 7 | No change to server, protocol or any setting name | The diff touches only `crates/gridops-host-agent` (src and the one test file) and `docs/fleet-agent.md`. The settings-table row for `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH` (`fleet-agent.md:361`) and the `main.rs` module doc stay accurate. | YES |
| 8 | A's finding 3 comment and log sweep | Updated: `playwright_cache.rs` (struct, `image` field, `remember_image`, `image()`), `prefetch.rs` (module doc, `State`, `new`, `begin`, `Check::image`), `docker.rs` (`with_playwright_cache`, `prefetch_playwright_browsers`, the `prefetch_check` error text), `main.rs` (`start_playwright_prefetch` doc and the startup log, which no longer says "checked now"). No stale "started with the cache" wording is left in the Playwright cache or prefetch code. | YES |

No spec requirement is missed or exceeded.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP, protocol or setting surface changed. |
| Error handling | PASS | Waiting is a skip, not an error. Real failures still go through `finish(false)` and back off. `prefetch_check`'s no-image `context(...)` is kept as an unreachable defensive failure with updated text (the image is never cleared, and `begin()` now guarantees it is known). |
| UI/UX match to spec | N/A | No UI. The operator-visible surface is the log: one `info` line while waiting, then `prefetch check (the runner image is now known)`. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | A PASS on the plan and PASS on the dup gate. The decision stays in `prefetch.rs` (no Docker); the runtime change is one call in an existing block; `Check::finish(bool)` and the module layering are unchanged. No conflict between my findings and A's verdicts. |
| Code organization | PASS | One new field, one branch, one call. `begin()` is readable; the early `drop(state)` before logging matches the existing pattern in that function. No dead or commented-out code. |
| Security | PASS | No new input, no auth change, no change to container hardening. The prefetch still runs `--pull=never`; `ensure_image` has just made the Prepare's tag local. No private host, tailnet or account name in code, docs or commit text. |
| Performance | PASS | The waiting path is one cheap mutex read of the image plus one state lock per 30 s round; no I/O, no registry read, no Docker call while waiting. |
| Visual regression | N/A | Non-visual change. |
| Naming consistency | PASS | `awaiting_image`, `image_known` and the log wording follow the module's vocabulary ("runner image", "prepared or started"). |
| Test quality (`testing/test-quality.md` §7) | PASS | See below. |

### Test-quality audit (§7)

Three new integration tests in `crates/gridops-host-agent/tests/playwright_prefetch.rs`; the superseded `with_no_runner_image_yet_the_check_starts_no_container_and_backs_off` is removed, and the other 11 tests are unchanged.

| Test | 1 Names one behavior | 2 Fails in isolation for the right reason | 3 Tier-correct, non-duplicative | 4 Behavioural |
|---|---|---|---|---|
| `with_no_runner_image_yet_the_check_waits_and_runs_at_the_first_prepare_that_names_it` | Yes: the owed start-time check waits without effects, then runs at the first Prepare that names the image. | Yes: RED at the "dry run in the prepared image" assertion on the old code; T-red's mutation (waiting logged at `warn`) fails its own no-WARN assertion. | Yes: the integration tier is the cheapest that crosses `prepare` and `begin()` (shared cache is `pub(crate)`). | Yes: asserts docker calls, registry reads and log levels at the stand-in boundary; log wording is pinned only loosely. |
| `after_the_wait_for_an_image_a_failed_check_still_backs_off_an_hour` | Yes: a real failure after the wait still backs off. | Yes: T-red's mutation (dropping `not_before` on failure) fails it with "2 registry reads". | Its setup repeats the wait-then-Prepare of test 1, but its asserted target (back-off) is independent. | Yes. |
| `a_gitlab_prepare_does_not_make_the_runner_image_known` | Yes: a GitLab Prepare does not teach the image. | Yes: T-red's mutation (remember on GitLab) fails it; the Prepare is asserted `is_succeeded`, so it tests the filter, not an early refusal. | The GitHub-Prepare tail overlaps test 1's flow, but it is what keeps the test from passing on the old code (an invalid RED) and pins that the owed check survives a GitLab Prepare. | Yes. |

- **Proportionality:** 3 new tests for the 3 behaviours the brief asks for (learn at Prepare, wait is not a failure, GitLab unchanged); zero over-production. The fix adds one branch and one call; the tests do not sweep the file.
- **Smells (§6):** none. Every test asserts effects; none is tautological. No wall-clock or time-travel dependence (the hour's back-off is never waited out; the tests rely on it not elapsing). No snapshot or coverage-padding test.
- **Independent check of mutation power:** T-green showed that removing `cache.remember_image(&image)` from `prepare` fails exactly the 3 new tests and leaves the other 11 green.
- No "delete or merge this test" finding.

## Scope check
Delivered exactly the brief: the Prepare remember, the no-image skip with an owed check, the docs, and the three tests. No wake-up channel, no new setting, no server or protocol change, no drive-by edits. The comment and log-text sweep is within A's finding 3, and nothing outside it was touched (the sibling runner and package caches keep their own wording and behaviour).

## Verdict

PASS - all acceptance criteria met, spec-compliant, quality acceptable. Ready for O to commit.

## Advisory notes
Non-blocking; none needs rework.
1. **Sightings made while waiting are consumed.** They enter `sighted` before the image gate and do not re-trigger later. The check that runs once the image is known prefetches the latest release, so it covers them. This was hedged by A and F and noted by T; I agree.
2. **`PlaywrightCache.image` now means "last prepared or started".** Its other readers (the hourly pass's leftover removal and the removal after a failed Start) can get the Prepare's tag sooner. This is benign because `ensure_image` has made the tag local, and Start overwrites it with what it ran.
3. **The reason reads `at agent start`, not `the runner image is now known`, when a Prepare lands before the first round.** Cosmetic and documented; in both cases the check runs at the first round with an image.
4. **Log wording is pinned loosely** (`Playwright cache:` plus "image") by design, so a later wording change will not break tests; the docs' **Logs** list is therefore the place that must be kept in step.
