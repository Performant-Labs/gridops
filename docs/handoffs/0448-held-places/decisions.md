# Decisions: #448 runners that keep a place GitHub gives no answer about

## D (Phase 2, Design) - 2027-01-01T11:22:00-07:00
- **Decided:**
  - The pool count, with the three steps visible beside it, is a warning callout in the capacity block of "Fleet execution"; count 0 adds nothing and an unreadable count says "unknown right now".
  - A marked runner shows "No answer from GitHub · place held" on its row and a callout with the steps in its details panel; the row menu is unchanged.
  - The two events get word titles; the first gets a second line and a button that opens the steps in a dialog.
  - The console and docs do not call these runners "silent", which the runbook already uses for a machine without a heartbeat.
- **Assumed:**
  - The runner listing carries the mark's time as well as the boolean, as the brief says.
  - `silentRunners` is null as a whole when it could not be read, as `emptyPlaces` is.
- **Hedged:**
  - The pool count is visible only to system administrators with fleet execution enabled (open question 1).
  - A dialog stands for the brief's "link to the steps" (open question 2).
  - The narrow-screen row is drawn in the wireframe; the built UI has not been seen.
- **Evidence:**
  - `src/features/fleet/fleet-profile-section.tsx`, `src/features/fleet/runner-limit.ts`, `src/features/runners/runner-row.tsx`, `src/features/runner-pools/pool-events.tsx`, `crates/gridops-api/src/fleet/profiles.rs`, `crates/gridops-core/src/per_run.rs`, `docs/per-run-runners.md`.
  - `wireframe.html` rendered with Playwright Chromium and inspected.

## A (Phase 3, Up-front plan review) - 2027-01-01T11:25:01-07:00
- **Decided:**
  - PASS, no blocking finding: the plan extends existing objects and needs no route, migration or change in `fleet/mod.rs`.
  - One shared SQL predicate in `gridops-core` decides "holds a place" for both the pool count and the runners list; the mark's time comes from beside `github_gives_no_answer!`.
  - `silentRunners` goes on `CapacityRead` only, so the `PUT` answer and the audit do not change.
- **Assumed:**
  - "Holds a place" means an unreleased allocation, not every row `RUNNERS_BY_MACHINE` reads.
  - The keys of `silentRunners` are `places` and `since`; the runners list gives the time as an ISO string.
- **Hedged:**
  - The field name `silentRunners` is kept as the brief orders it, although "silent" already describes machines.
- **Evidence:**
  - `crates/gridops-core/src/fleet/admission.rs` inserts one allocation per resource domain; `crates/gridops-api/tests/fleet_http/pool_capacity.rs` compares the whole `GET` body; `src/routes/_app/index.tsx` uses `humanizeEvent`.

## T (Phase 4, RED) - 2027-01-01T11:38:00-07:00
- **Decided:**
  - RED is valid: 5 API, 9 console and 14 browser tests fail on the missing behavior.
  - The core read has no test of its own: the HTTP answer covers it and leaves the names in Rust to F.
  - The runners list sends `unansweredPlaceHeld` and `unansweredSince`.
  - The steps are compared word for word with the runbook, apart from the shape of quotes and bold.
- **Assumed:**
  - "Gone" is a deleted row and "out of service" a status outside `runner_in_service!`; neither counts while its room is still held.
- **Hedged:**
  - The tests read the details panel's time as `toLocaleString()` and the pool block's as `formatDateTime`, as handoff-D says; the wireframe draws both alike.
  - The text of `docs/fleet-api.md`, the rest of the runbook and the changelog has no test.
- **Evidence:**
  - `crates/gridops-api/tests/fleet_http/held_places.rs`, `tests/held-places.test.ts`, `tests/a11y/held-places.spec.ts`, `tests/a11y/mobile.spec.ts`.
  - A throwaway prototype passed every test, and three faults in it were each caught.

- **Waiver:** the T-red commit asked the pre-commit hook to skip its type check (AFTERSIGHT_RED_COMMIT=T-red): its tests come before their code.

## F (Phase 5, Implementation) - 2027-01-01T11:53:00-07:00
- **Decided:**
  - One SQL macro, `keeps_an_unanswered_place!`, decides "holds a place" for the pool's count and for the runners list; the mark's time shares the condition of `github_gives_no_answer!`.
  - On a marked row the "GitHub" badge shows only from 1280 px and the platform badge only from 768 px, so that the runner's name stays readable.
  - No split, although this is more than six files: the plan was passed as one and the RED suite spans it.
- **Assumed:**
  - The server always sets `unansweredPlaceHeld` and `unansweredSince` together; the console says "an unknown time" if it ever doesn't.
- **Hedged:**
  - No test holds the room for the runner's name at tablet widths; it was checked on screenshots.
  - The whole reconciler suite was not run here, only its tests about unanswered runners.
- **Evidence:**
  - `evidence.md`; the test results in `handoff-F.md`; `EXPLAIN QUERY PLAN` of the pool's query on the migrated schema.

## T (Phase 6, GREEN) - 2027-01-01T12:05:45-07:00
- **Decided:**
  - PASS: the suite is GREEN with no blocking Tier 2 issue; no production change is asked of F.
  - One browser test added: the marked row's runner name is not cut off at 360 to 1280 px.
- **Assumed:**
  - "Full suite" for Rust means F's targeted binaries, as the brief asks; CI runs the rest.
- **Hedged:**
  - The whole `gridops-reconciler` suite and the other test programs of `gridops-core` and `gridops-api` were not run here.
  - The hidden badges depart from the wireframe; the judgement is left to U and S.
- **Evidence:**
  - `handoff-T-green.md`: the command results, and the mutations that each made a test fail.

## A (Phase 7, Anti-duplication gate) - 2027-01-01T12:07:22-07:00
- **Decided:**
  - PASS, no finding: the change extends the named objects and builds no parallel path.
  - `held-place.tsx` is the new shared file that the plan review asked for, not a duplicate.
- **Assumed:**
  - With no reuse map in this run, the brief and `handoff-A.md` name the objects to extend.
- **Hedged:**
  - No build or test was run in this phase; T's results stand.
- **Evidence:**
  - `git diff 6c1c2f78 cc27f53e`; searches for other uses of the #434 rule, held-allocation predicates, event titles, the steps and the users of `RunnerRow`.

## U (Phase 8, UI walkthrough) - 2027-01-01T12:17:09-07:00
- **Decided:**
  - PASS: the built console behaves as the wireframe says in every state walked.
  - The hidden badges on marked rows below 1280 px are accepted.
- **Assumed:**
  - The real API answers as its `fleet_http` tests show; the walkthrough used made-up answers.
- **Hedged:**
  - The real server was not built: the shared compiler cache points at a finished run's removed temp folder.
  - A long runner name is cut on a marked row at 1024 and 1280 px; left to S.
- **Evidence:**
  - `handoff-U.md`; screenshots in the run's e2e artifact folder.

## F (round 2, S's rework) - 2027-01-01T12:42:00-07:00
- **Decided:**
  - A marked row shows its parts by its own width (container query), in a fixed order after the name and the mark; ordinary rows are unchanged.
  - On the pool's Overview at 1024 and 1100 px the mark is the line under the name, as on a phone.
- **Assumed:**
  - A name of about 21 characters, as S measured, is the size to make room for.
- **Hedged:**
  - The "GitHub" and platform badges come later than the wireframe's "wide" suggests on the Overview; the details panel has both.
  - The test for the Overview is T's and still missing.
- **Evidence:**
  - `handoff-F.md`, "Round 2": widths measured in the built console on both pages; ordinary rows compared with a build of the previous commit.

## T (Phase 7, GREEN, round 2) - 2027-01-01T12:50:14-07:00
- **Decided:**
  - PASS: the suite is GREEN and no production change is asked of F.
  - The width test now runs on the Runners page and on the pool's Overview, at 360 to 1366 px, with a 21-character name.
  - A cut name on a marked row that also has a failure reason is advisory, not blocking.
- **Assumed:**
  - 21 characters is the name length to hold, as S and F used.
- **Hedged:**
  - The widths between the tested ones were read by a probe, not held by a test.
  - The whole `gridops-reconciler` suite and the other test programs of `gridops-core` and `gridops-api` were not run here.
- **Evidence:**
  - `handoff-T-green.md`: both new tests fail on the row from `b3aaf7dd` and pass on F's; command results.

## A (Phase 7, Anti-duplication gate, round 2) - 2027-01-01T12:51:52-07:00
- **Decided:**
  - PASS, no finding: the rework extends `RunnerRow` in place and builds no second row component or other parallel path.
- **Assumed:**
  - With no reuse map in this run, the brief and `handoff-A.md` name the objects to extend.
- **Hedged:**
  - No build or test was run in this phase; T's results stand.
- **Evidence:**
  - `git diff 40a5d6e3 40ba1234` on the source and tests, `git diff 6c1c2f78 40ba1234` on the production code; searches for other users of `RunnerRow` and for other container queries.

## U, round 2 (2027-01-01)

- **Decided:** PASS. The marked runner's name is whole on the pool's Overview and the Runners page at the widths walked.
- **Assumed:** a seeded database without a reconciler or runner manager is enough to drive the console's reads and the Delete runner request.
- **Hedged:** the events header overlap and the cut ordinary name at 1024 px on the Overview are left as not from this story; loading state not walked.
- **Evidence:** `docs/handoffs/0448-held-places/handoff-U.md`, driven against the real API server.
