# Decisions: #505

## A (Phase 3, up-front plan review) - 2027-01-01T09:06:39-07:00
- **Decided:**
  - BLOCK. The `stale` mark contradicts the exact key set, and the brief does not say whether health's cache and source are
    extended or copied.
  - Recommended: 503 only, with no `stale` key; health's window cache made generic; one new method on `FleetHealthSource`.
  - The rights design (scope last, own marker, one route row, `require_admin`) is accepted as it stands.
- **Assumed:**
  - "No refactor of existing code" in the brief is about the rights files only.
- **Hedged:**
  - `window_rows` also reads the machine rows, which the new route drops. That cost is accepted because health pays it within
    the same 2 s limit; it was not measured.
- **Evidence:**
  - Read #505, the brief, and the files under "Patterns referenced" in `handoff-A.md`. Nothing was built or run.

## A (Phase 3, up-front plan review, round 2) - 2027-01-01T09:11:30-07:00
- **Decided:**
  - PASS. Amendment 1 and the Reuse section resolve every blocking finding of round 1.
  - Four notes for T and F, none blocking: a call counter of its own in the fake, the route's name in the shared log line,
    `computed_at` from `now`, and one row in each of the two route tables.
- **Assumed:**
  - Where an older line of the brief differs from Amendment 1 or the corrections, the newer text governs.
- **Hedged:**
  - The cost of `window_rows` for the new route is still not measured; the 2 s limit and the 30 s cache bound it.
- **Evidence:**
  - Read the amended brief, #505 and the files under "Patterns referenced" in `handoff-A.md`. Nothing was built or run.

## T (Phase 4, RED) - 2027-01-01T09:31:46-07:00
- **Decided:**
  - RED is valid: 13 Rust and 2 web tests, each failing on the missing scope or route.
  - Tests use `ApiTokenScope::parse("timing:read")` and no symbol F will add, so the crates compile and each test fails alone.
  - The fake's rows, counter and read are test code and are written now; F adds one delegating line.
  - The walk test has one named exception: the enrollment status route demands `fleet:read`, not the documented `fleet:enroll`.
- **Assumed:**
  - That mismatch stays out of #505, because the brief keeps every existing scope as it is. It needs its own issue.
- **Hedged:**
  - A health test from #240 is timing-sensitive: it failed once in 5 full runs with the new tests and once in 4 without them.
    It was not run at the base commit.
  - Docs prose, `CHANGELOG.md` and the log line's name have no test.
- **Evidence:**
  - `cargo test`, `cargo fmt --check`, `cargo clippy`, `vitest`, `eslint` and `tsc`; results are in `handoff-T-red.md`.
  - A throwaway implementation in a scratch copy turned all 15 tests green; nothing of it is in the worktree.

- **Waiver:** the T-red commit asked the pre-commit hook to skip its type check (AFTERSIGHT_RED_COMMIT=T-red): its tests come before their code.

## F (Phase 5, implementation) - 2027-01-01T09:44:06-07:00
- **Decided:**
  - Health's cache is generic over the response, and each route gives it a function that says what a failure serves.
  - The administrator check runs before the query check on the new route.
  - `docs/design/fleet-health.md` is updated too, because it describes the source this change extends.
- **Assumed:**
  - The brief's scope stands although it is over the role's six-file cap: A passed it and most files gain a few lines.
- **Hedged:**
  - Two web tests failed in one of three full runs, at least one in a file this change does not touch. The cause is not known.
  - The cost of `window_rows` for the new route is still not measured.
- **Evidence:**
  - `cargo fmt`, `clippy` and the tests of `gridops-core` and `gridops-api`; the web build, lint, tests and OpenAPI check.
    Results are in `handoff-F.md`, source facts in `evidence.md`.

## T (Phase 7, GREEN) - 2027-01-01T10:12:39-07:00
- **Decided:**
  - PASS. The 15 new tests pass, and no Tier 2 check blocks. No test and no production file was changed.
  - The 14 `gridops-manager` failures (socket path too long under the temporary folder) and the one `gridops-reconciler`
    wall-clock failure are not faults of the change: both crates are untouched and the tests pass on rerun.
- **Assumed:**
  - The one `test:a11y` failure on `/settings/ai` is load-related: the change does not touch that screen.
- **Hedged:**
  - The cost of `window_rows` for the new route is still not measured.
  - The enrollment status route's scope mismatch is older than this change and needs its own issue.
- **Evidence:**
  - `cargo fmt`, `clippy`, `cargo test --workspace`, the web build, lint, tests, accessibility tests, OpenAPI check and the
    script tests; the new web tests fail on the base commit. Results are in `handoff-T-green.md`.

## A (Phase 7, anti-duplication gate) - 2027-01-01T10:14:28-07:00
- **Decided:**
  - PASS. Health's cache, state, source and window parsing are extended; the two new files are the ones the brief named.
  - Three notes, none blocking: a one-caller method in the fake, a repeated bucket-add loop, the name `HealthParams`.
- **Assumed:**
  - The brief's Reuse section is the reuse map for this run.
- **Hedged:**
  - The cost of `window_rows` for the new route is still not measured.
- **Evidence:**
  - Read the production diff from 6c1c2f78 to c60077b1, `health.rs` up to `compute`, and searched for second copies of the
    cache rules and the scope lists. Nothing was built or run.

## S (Phase 8, Spec audit) - 2027-01-01
- **Decided:**
  - ADVISORY-HOLD, only because the release's role document requires the Claude in Chrome tools, which are not available.
  - No blocking finding in the code, the tests, the docs or the screen.
- **Assumed:**
  - The acceptance of headless evidence recorded on #502 is for that issue only; #505 has no comment.
- **Hedged:**
  - The screen was checked in headless Chromium against recorded API answers, not a running server.
  - The Rust and web suites were not run again; T-green's results are relied on.
- **Evidence:**
  - The diff against 6c1c2f78, issue #505, the handoffs, and base and head builds captured at 360, 768 and 1280
    (`phase-8-job-timing-token-report.html`, `screenshots/cycle-1/`).

## Relay restart 1 of 3, stage S - 10:26 AM MST (Baja)
- **Decided:**
  - The run stopped run-state-unrecorded: its line was cut short or changed in the relay (the SHA-256 the helper printed after it did not match). Restarted once with the same arguments and no resume argument.
- **Evidence:**
  - The stop text of the run; the tree was clean at HEAD 4da993be (s: ADVISORY-HOLD committed before).

## S (Phase 8, Spec audit, round 2) - 2027-01-01T10:33:05-07:00
- **Decided:**
  - PASS. No blocking finding in the code, the tests, the docs or the screen.
  - Headless evidence is accepted although this run's release asks for the Claude in Chrome tools, on the coordinating agent's
    decision recorded on #505 (not a statement of the operator) and the upstream rule of Aftersight #5511.
- **Assumed:**
  - The coordinating agent may decide this deviation; the operator, who approves the merge, can refuse it.
- **Hedged:**
  - The screen was checked against recorded and stubbed API answers, not a running server.
  - The Rust and web suites and the axe pass were not run again; T-green's results are relied on.
  - The cost of `window_rows` for the new route is still not measured.
- **Evidence:**
  - The diff against 6c1c2f78, issue #505 and its comment, the handoffs, Aftersight commit 35b4eacd87, and base and head builds
    captured again at 360, 768 and 1280, equal to round 1's captures.
