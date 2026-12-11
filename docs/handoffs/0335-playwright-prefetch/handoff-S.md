# Handoff-S: Phase 8 - Prefetch new Playwright browser revisions into the browser cache (#335)

**Date:** 2026-12-11
**Branch:** feat/335-playwright-prefetch (HEAD ac42adb; production code last changed in F's commit 3913682)
**Issue:** #335
**Brief (spec):** docs/handoffs/0335-playwright-prefetch/brief.md (issue #335, the operator rulings, the Option B amendment and the adopted review rulings)
**Handoff-T reviewed:** docs/handoffs/0335-playwright-prefetch/handoff-T-green.md (and handoff-T-red.md for the RED record)
**Handoff-A reviewed:** docs/handoffs/0335-playwright-prefetch/handoff-A.md (plan review, rounds 1 and 2) and handoff-A-dup.md (anti-duplication gate)
**Handoff-F reviewed:** docs/handoffs/0335-playwright-prefetch/handoff-F.md (and evidence.md)
**Operator-facing report:** N/A (no visual surface; see below)

## A precondition

Confirmed. `handoff-A.md` round 2 is PASS (no block findings; round 1's one block finding, how a version maps to revisions, was resolved by the Option B amendment). `handoff-A-dup.md` is PASS (three warns, none blocking; every floor check holds).

## T precondition

Confirmed. `handoff-T-green.md` reports "Blocking issues: None". `git diff 3913682 HEAD -- crates docs/fleet-agent.md` is empty and `git diff 6c5b614 HEAD -- crates/gridops-host-agent/tests` is empty, so the code T verified is the code audited here and F changed no test.

## Visual-diff-tool precondition

N/A. The change is a Rust host-agent module, a setting, logs and Markdown docs. No page, screen, wireframe or CSS is touched, so there is no Tier 3 visual diff and no operator HTML report. The browser-tool and visual-diff preconditions apply to visual / web projects only.

## Preview / spec sanity check

Done, nothing to hold on. The brief is consistent with the conventions that apply to it:
- The Option B amendment removes round 1's contradiction ("the version only" vs "no container"): Acceptance 2 reads "one dry-run container, no install container".
- The consequence A flagged (right after an agent start no runner image is known, so the start-time check skips and backs off) is written into the brief's rulings and into the docs. It is a documented limit of "never pull an image", not a defect in the spec.
- The trust claim ("narrower than a job's") holds: the agent picks the version and runs the official installer, through the same harvest.

Verdict is not ADVISORY-HOLD.

## Spec compliance

Checked against the brief, item by item, by reading the diff (`b681dae..HEAD`: `prefetch.rs`, `docker.rs`, `main.rs`, `playwright_cache.rs`, `docs/fleet-agent.md`) and by running the suites (below).

| Requirement | Compliant | Where it is met |
|---|---|---|
| Opt-in `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH=on`, needs the cache on, warning naming the setting otherwise, off by default | YES | `prefetch_enabled` (exact `on`, pure, unit-tested). `main.rs::start_playwright_prefetch` returns when off, warns naming both settings when the cache is off (`playwright_cache()` is `None` for the helper-socket case too), else spawns the loop. |
| (a) Check on agent start, then once a day; registry read is `playwright-core/latest`, version only | YES | `Prefetch::begin` (first round "at agent start", then `daily`, default 24 h). `REGISTRY`/`PACKAGE` consts; `with_registry` "For tests". |
| Store lacks any pinned browser, of the kinds the store holds | YES | `kinds_of` (`chromium`/`chromium_headless_shell` to `chromium`, `firefox`, `webkit`; `ffmpeg` and unmapped names add nothing; empty kinds ends the check before any container). Pins come from the dry run's `Install location:` lines (`pinned_folders`), Option B. |
| Throwaway container, GitHub runner image already on the machine, never pulled; none present: log and skip | YES | `Check::image()` is `PlaywrightCache::image()`; no image scan, pull or persistence. `--pull=never`. None: warn, back-off, no container (tested with a positive control). |
| Non-root, network on, no Docker socket, no other mount, memory and time limits | YES | `prefetch_container`: `--rm --pull=never --cap-drop ALL --security-opt no-new-privileges --user <agent uid:gid, else 65534> --memory 2g`, no `--network`, no label, exactly the one `--mount`. Limits 5 min (dry run) and 1 h (install), `rm -f` before each run and after a failed ending. |
| `npx --yes playwright@<version> install <browsers>` into a fresh agent-owned folder as `PLAYWRIGHT_BROWSERS_PATH` | YES | `prefetch_args`; `Version` is a validated newtype (at most 64 bytes, digit first, `[A-Za-z0-9.+-]`), passed as argv after `--entrypoint npx`, never through `sh -c`. Folder: `playwright-cache/prefetch/<uuid>` made with `shared_folder`. |
| Then the existing harvest unchanged, then the folder is removed | YES | `make_readable`, `cache.harvest(folder)` unchanged, `remove_runner_folder` on every exit path. Floor checks re-run here: no caller of `stage_harvest`, `place_harvest` or `new_staging(.., "harvest")` outside `harvest`; no rename into `store/` or manifest write in `prefetch.rs`. |
| (b) Poll runners' own folders; first sighting of a revision the store lacks runs the check at once | YES | `runner_revisions` (`children` + `browser_name`, links not followed), polled every `SIGHTING_INTERVAL` (30 s); sighted-set so each revision triggers once. No file-watch dependency. |
| One prefetch at a time per machine | YES | `running` flag in the state shared by clones (cleared by `Check::drop`), plus the fixed container name per cache root. |
| Failure: warning with reason, back-off of at least an hour, never affects Prepare, Start, Cleanup | YES | `prefetch_playwright_browsers` warns `{error:#}` and `finish(false)` sets `not_before` and `due` to +1 h. `DockerRuntime`, Prepare, Start, Cleanup and `runner_args` are untouched (diff). |
| Prefetched entries like harvested ones (manifest, hourly re-hash, 30-day expiry, size limit, eviction) | YES | Only `harvest` writes the store; the passes read `store/` as before. |
| Operator ruling: no change to what a job's container gets | YES | No change to `runner_args`, `start_args`, Prepare or Start. |
| Operator ruling: tests use a fake registry and a fake container runtime; no download | YES | `tests/playwright_prefetch.rs`: loopback stand-in registry, stand-in `docker` on PATH that plays `npx`. |
| Placement rulings (no-Docker side in `playwright_cache`, one `pub async fn` in `docker.rs`, no `DockerRuntime` field, no `crate::docker` import) | YES | Checked by grep: only rustdoc links to `crate::docker`; no prefetch field in `DockerRuntime`; the only shared-code change is `npm_verify_container` calling `cache_container` (same output). |
| Settings and HTTP rulings (pure parser, const URL with test override, plain HTTP only on loopback, timeouts, user agent, bounded body, `Playwright cache:` log lines) | YES | `latest_version`: loopback-only HTTP, 10 s connect and 30 s total timeouts, `GridOps host agent/<version>` user agent, no redirects, 1 MiB bound (by `Content-Length` and while reading). main.rs's own warning does not start with `Playwright cache:`, as the brief's ruling for it asks only that it name the setting. |
| Docs and comment sweep (module doc, `prefetch/` in Layout, Integrity and trust, first-job note, Disk use, new subsection, Settings row, main.rs module doc) | YES | All present; the new section's claims (limits, container flags, log lines, version rule) match the code. See the advisory notes for two wording points. |
| AC1 (newer version prefetched; next Prepare copies it) | YES | `a_newer_version_is_prefetched_and_the_next_prepare_copies_it` |
| AC2 (browsers present: one dry run, no install) | YES | `a_version_whose_browsers_the_store_has_installs_nothing` |
| AC3 (sighting triggers once, several runners) | YES | `a_new_revision_in_runner_folders_triggers_one_check`, `a_sighting_during_a_prefetch_does_not_start_a_second` |
| AC4 (failure logged, backs off, runners unaffected, partial never stored) | YES | `a_failed_registry_read_...`, `a_failed_install_...`, `a_dry_run_that_fails_...`, `with_no_runner_image_yet_...`, `an_unsafe_or_oversized_registry_answer_...` |
| AC5 (setting or cache off: no registry read, no container; existing tests unchanged) | YES | Parser unit test; `main.rs` gating read here (it returns before the spawn); `tests/playwright_cache.rs` and the other suites unchanged and green. |
| AC6 (`docs/fleet-agent.md`: setting, downloads, timing, logs, failures) | YES | Settings row, "Prefetch of new Playwright releases" (When, What a check does and downloads, The container, Failures, Logs). |

**Real Playwright check.** The dry-run format is the contract Option B rests on, and no test downloads a browser, so I ran Playwright's own `install --dry-run chromium` offline with `PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright`, on two local copies (playwright-core 1.63.0 and a 1.66 alpha; no network, no browser). Both print `  Install location:    /gridops-playwright/<name>` for `chromium-N`, `ffmpeg-M` and `chromium_headless_shell-N` (and `firefox-N`, `webkit-N` with those kinds), which is exactly what `pinned_folders` accepts. This closes the "assumed format" item in F's Known issues for those two versions. `npx` on the remembered image's PATH and `HOME=/tmp` for a uid absent from the image's passwd remain runtime matters; a mismatch surfaces as a warning and a back-off, never a silent pass.

**Suites re-run for this audit** (run's build env and process guard): `cargo test -p gridops-host-agent --test playwright_prefetch --test playwright_cache` gave 12 passed (prefetch) and 11 passed (cache), 0 failed. The tree is unchanged since T-green's full-crate, `fmt` and `clippy` runs, so I did not repeat them.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP API change. |
| Error handling | PASS | Every failure is a `Result` that becomes a warning with `{error:#}` and a back-off; no `unwrap`/`expect` in `prefetch.rs`; a panic mid-check still clears the running flag (`Check::drop`); a poisoned mutex is tolerated. |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | A round 2 PASS and A-dup PASS. I found no conflict between my quality findings and A's verdict. |
| Code organization | PASS | One new submodule, one `pub async fn` and three small private helpers in `docker.rs` beside `check_playwright_cache`, a thin loop in `main.rs`. No new dependency. |
| Security | PASS | Version validated and passed as argv; the dry run's output is treated as untrusted (exact `/gridops-playwright/<browser_name>` only, compared never turned into a path); bounded registry body; loopback-only plain HTTP; container hardened and sees only its own folder; harvest refusals unchanged. |
| Performance | PASS | Registry read and containers only when due; the 30 s sighting poll is a few directory listings. Cost of a persistent failure is one registry read plus one dry-run container per hour, documented in F's handoff. |
| Visual regression | N/A | No visual surface. |
| Naming consistency | PASS | `Playwright cache:` log prefix, `prefetch/` folder, the `with_registry`/`with_warm_interval` builders mirror `with_upstream`/`with_warm_interval` elsewhere. |
| Test quality (`testing/test-quality.md` §7) | PASS | See below; one advisory, no "delete or merge" finding that blocks. |

**Test-quality audit.** 12 tests for the behaviours the brief names, which is proportionate to a feature story: AC1 to AC5 each have a test, plus the container hardening, the kinds mapping, the single-flight rule and the unsafe-answer guard. Per test:
- Each names one behaviour in its title and fails in isolation for the right reason. T's RED handoff shows each failing on its own assertion against today's behaviour (stub v1), passing against a minimal implementation (stub v2), and 25 of 26 mutations caught by the intended test. T-green reports its own mutation (no `make_readable` before the harvest) failing only AC1's test.
- Tier-correct: one pure unit test (the setting parser); the rest are integration through the round, the stand-in registry and the stand-in `docker`, because the decision, the argv and the store can only be seen together. No test is repeated at another tier.
- Behavioural: they assert registry reads, `docker run` argv (unobservable any other way, since it is the container's hardening), the store listing, manifests and the next Prepare's copy; not private functions.
- No §6 smell found: no assertion-free test, no unreachable outcome (the first no-image draft was caught and given a positive control), no snapshot, no padding.
- One advisory (not a finding that gates): `an_unsafe_or_oversized_registry_answer_starts_no_container` loops over ten answers, of which the first six all go through the one `Version::parse` check (shell text, a space, `$(id)`, a newline, an option, empty). They are one branch with different clauses; one representative per clause (a shell-metacharacter string, an option-shaped string that is otherwise valid such as `-1.0`, and the empty string) would prove the same. It is one test function and fast, so it does not inflate the suite. Note that the leading-digit clause is guarded only by the empty string today, since the other option-shaped value fails the character set first.

## Scope check

F delivered the phase scope and no more. Production: the no-Docker side, the Docker side, the thin loop and the setting. Docs: the sweep the brief lists. The one change to shared code (`cache_container` extracted from `npm_verify_container`) is the refactor-to-extend the brief's "fixed name per cache root" ruling calls for, with the npm name byte-identical. No `Cargo.toml` or `Cargo.lock` change. `evidence.md` is a handoff artefact. Nothing under-delivered: all six acceptance items have a test or a read-through, and the deliberately untested items (two time limits, `rm -f` after a timeout, non-loopback plain HTTP refusal, the 1 h length, the `main.rs` wiring) were declared in T's RED and T-green handoffs and were read here against the code.

## Verdict

PASS - all acceptance criteria met, spec-compliant, quality acceptable. Ready for O to commit.

## Advisory notes

Non-blocking; none needs a rework cycle.

1. **Docs wording on the start-time check (`docs/fleet-agent.md`, "The container" section, last paragraph).** It says the first prefetch runs "an hour or more after the first GitHub runner has started". The code retries one hour after the failed start-time check, so it runs at the first hourly retry after a GitHub runner has started with the cache, which is between 0 and 1 hour after that runner (and no sooner than 1 hour after the agent started). The direction of the error is conservative. A one-line fix: "the first prefetch runs at the first hourly retry after a GitHub runner has started with the cache".
2. **Log label after a back-off.** The retry that follows a failure is logged as `prefetch check (daily)`, because the back-off sets the next due time. The docs list only `(at agent start)`, `(daily)` and the sighting form. Cosmetic; a `(retry)` label would be clearer.
3. **Docs formatting.** In "Integrity and trust" and "Disk use of the browser cache" the new sentences were spliced into the existing paragraph and left unwrapped (lines of about 190 characters in a file wrapped near 100). Re-wrap when next touched.
4. **Rate of sighting-triggered checks.** A job can create `<browser>-<digits>` folder names in its own folder, and each new name triggers a check (a registry read and a dry-run container that downloads the `playwright` package) at the next 30 s round, one at a time. Jobs on a machine are already trusted to the same degree by the cache's trust model, and the brief sets no rate limit, so this is not a deviation. If it matters, a minimum gap between sighting-triggered checks would bound it. The sighted set also keeps names that never reach the store (bounded by distinct names, small strings).
5. **`CHANGELOG.md`** has no entry. `docs/releasing.md` says the changelog is written in the pull request that bumps the version, and #327 added none, though #298, #299 and #304 did. O may add a line under "Unreleased / Added" if the operator wants it in this pull request.
6. **A-dup's three warns stand as written** (sibling of `throwaway_run`, the version and client code echoing `native.rs` and `client.rs`, blocking `std::fs::metadata` in `prefetch_user`); none is a gate finding here.
7. **PR body:** per CLAUDE.md, check that it carries `Closes #335`.
