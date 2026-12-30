# Decisions: #502 pool setting for the size of the in-memory /tmp

## D (Phase 2, Design) - 2026-12-29T18:42:41-07:00
- **Decided:**
  - Two new rows in "Fleet execution" after "Disk per runner": the "In-memory /tmp" switch and "/tmp size" in MB.
  - With the switch off the size is shown but disabled, and the web form leaves `inMemoryTmpMib` out of the save.
  - A size of 0 or over half of memory shows an inline error, and Save shows a callout naming the field without sending a request.
- **Assumed:**
  - The API field is `inMemoryTmpMib`, and a size refusal names it.
  - The server refuses a supplied 0 always, and applies the half-of-memory limit only when the effective setting is on.
  - "MB" in the UI means MiB, as for "Memory per runner".
- **Hedged:**
  - AC7 assumes a switch that the screen does not have; adding it is a reading of the criterion.
  - Naming `inMemoryTmpMib` changes the documented refusal, which names `inMemoryTmp` today.
  - The narrow-screen layout was not rendered.
- **Evidence:**
  - Search of `src/` for `inMemoryTmp`: only the GET schema. `docs/fleet-api.md`, "In-memory `/tmp`": "The web form sends none".
  - `src/features/fleet/fleet-profile-section.tsx`, `src/components/settings-ui.tsx`, `crates/gridops-api/src/fleet/profiles.rs`.
  - `wireframe.html` rendered with Playwright Chromium and inspected.

## T-red (Phase 4, Author tests) - 2026-12-29T18:52:00-07:00
- **Decided:**
  - Extended the existing #394 tests where one more case was enough; new tests only for storing, refusing and fitting a size, and for the screen.
  - A size refusal names `inMemoryTmpMib`, so the existing test that expected `inMemoryTmp` was changed and renamed.
  - The size stays out of the profile's `config_json`, so that a rollback does not stop the pool.
  - No test for AC8 (docs); Phase 6 checks it.
- **Assumed:**
  - D's recommended answers to its four open questions hold. No approval is recorded in `handoff-D.md`.
  - Architecture review passed: the run directory has no `handoff-A.md`.
- **Hedged:**
  - A size over half sent while the option is off is not pinned: AC4 read literally refuses it, D accepts it.
- **Evidence:**
  - 6 Rust and 8 web tests fail for the missing feature; the outputs are in `handoff-T-red.md`.
  - The same tests all passed against a throwaway sketch of the feature in a scratch copy.
  - `cargo fmt --check`, `cargo clippy` on both crates and ESLint on `tests` are clean.

- **Waiver:** the T-red commit asked the pre-commit hook to skip its type check (AFTERSIGHT_RED_COMMIT=T-red): its tests come before their code.

## F (Phase 6, Implement) - 2026-12-29T19:10:00-07:00
- **Decided:**
  - The size is a nullable column on `runner_pools` (migration `0070`); NULL means 1024.
  - A new size moves the platforms' revision, also while the option is off.
  - A size over half of memory is refused only while the option is on; 0 always.
  - `FieldError` moved to `fleet-ui.tsx` instead of being copied.
- **Assumed:**
  - D's recommended answers to its four open questions hold. No approval and no `handoff-A.md` are recorded.
- **Hedged:**
  - Three tests in `fleet_schema.rs` fail until T lists the new column.
  - One lock-timing test failed in the full run and passed 3 of 3 alone; it was not run on the base commit.
  - The screen was not looked at in a browser.
- **Evidence:**
  - T's 10 Rust and 12 web tests pass, as do all 794 web tests; outputs are summarised in `handoff-F.md`.
  - With the listed edit in a scratch copy, all 17 `fleet_schema` tests pass.
  - Facts in unchanged code are in `evidence.md`.

## T-green (Phase 7, Verify) - 2026-12-29T19:23:34-07:00
- **Decided:**
  - PASS. The three `fleet_schema` failures were the test's to fix: the new column is now in its four lists.
  - The lock-timing test is not blocking: it passed 5 of 5 alone and the change does not touch `fleet_health`.
- **Assumed:**
  - D's recommended answers to its four open questions hold. No approval and no `handoff-A.md` are recorded.
- **Hedged:**
  - The suite was not run on the base commit, so the timing failure is not shown to happen there.
  - The switched-on and error states of the screen have not been seen in a browser; that is U's walk.
- **Evidence:**
  - `gridops-core` and `gridops-api`: only the timing test fails. Reconciler 657, web 794, Playwright 243 passed.
  - fmt, CI's clippy line, lint, build and OpenAPI validation are clean.
  - Breaking the revision move and the admission fit on purpose made three of the story's tests fail; both files restored.

## R (Phase 8, Combined review) - 2026-12-29T19:33:03-07:00
- **Decided:**
  - ADVISORY-HOLD, only because the Chrome browser tools the role requires are not available. No blocking finding in the code.
  - Three warnings: over half accepted while the option is off, a revision move while off, and an untested field reset.
- **Assumed:**
  - AC4's half-of-memory limit is meant for a pool with the option on (D's open question 3, not approved on record).
- **Hedged:**
  - The screen was checked in headless Chromium against recorded API answers, not a running server.
  - The test suites were not run again; T-green's results are relied on.
- **Evidence:**
  - The diff against ffdd0de3, issue #502, the handoffs in this directory.
  - Base and head builds rendered at 360, 768 and 1280; `phase-8-tmp-size-report.html` and `screenshots/cycle-1/`.

## R (Phase 8, Combined review, second round) - 2026-12-29T20:08:14-07:00
- **Decided:**
  - ADVISORY-HOLD again: the Chrome browser tools are still absent and no operator acceptance of headless evidence was found.
  - No blocking finding; the three warnings of the first round stand.
- **Assumed:**
  - The first round's captures still show the screen: no file outside `docs/handoffs/` changed since bd99f907.
- **Hedged:**
  - An acceptance given outside the issue, the branch, this directory and the task text would not be visible here.
- **Evidence:**
  - The diff against ffdd0de3, issue #502 (no comments), no pull request for the branch, `handoff-U.md` (PASS).

## R (Phase 8, Combined review, third round) - 2026-12-29T20:21:59-07:00
- **Decided:**
  - PASS. The only reason for the earlier holds is lifted: #502 records the operator's acceptance of headless Playwright evidence.
  - No blocking finding; the three warnings stand.
- **Assumed:**
  - The comment on #502 is the operator's. It was posted under the account this run's `gh` uses, so GitHub alone does not show who typed it.
- **Hedged:**
  - The test suites were not run again; T-green's results are relied on, as no file outside `docs/handoffs/` changed since bd99f907.
- **Evidence:**
  - The diff against ffdd0de3, the comment on #502, the remote base still at ffdd0de3, the state captures in `screenshots/cycle-1/`.

## R (Phase 8, Combined review, fourth round) - 2026-12-29T21:03:55-07:00
- **Decided:**
  - PASS. No blocking finding; the three warnings stand, and one wording note on the OpenAPI description is added.
- **Assumed:**
  - The operator's acceptance recorded on #502 still applies to this round; it was posted under the account this run's `gh` uses.
- **Hedged:**
  - The test suites and captures were not run again: no file outside `docs/handoffs/` changed since bd99f907.
- **Evidence:**
  - The diff against ffdd0de3; since the third round only `handoff-U.md` changed; the remote `master` is still at ffdd0de3.
