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
