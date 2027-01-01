# Handoff-U: Phase 8, round 2 - Runners that keep a place GitHub gives no answer about (#448)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Issue:** #448
**Handoff-T-green reviewed:** `docs/handoffs/0448-held-places/handoff-T-green.md` (round 2)
**Handoff-F reviewed:** `docs/handoffs/0448-held-places/handoff-F.md` (with "Round 2")
**Handoff-S reviewed:** `docs/handoffs/0448-held-places/handoff-S.md`
**Approved wireframe:** `docs/handoffs/0448-held-places/wireframe.html`

**Verdict: PASS.** S's defect is gone: the marked runner's name is whole on the pool's Overview. No behavioral defect and no wireframe divergence that needs a fix.

## T precondition
Confirmed: T-green round 2 reported no blocking issue.

## Run environment
- This round drove the **real API server** (the Rust build worked this time), not made-up answers: `cargo build -p gridops-api`, `npm run build`, then `gridops-api` serving `dist` on `127.0.0.1` (ports 4448 and 4449) with a throwaway SQLite database in the run's temp folder. Headless Chromium.
- Settings: `GRIDOPS_FLEET_ALLOW_LOOPBACK_HTTP=true`, made-up session, encryption and client values, runner manager and GitHub proxy pointed at a closed port. The reconciler did not run.
- Seed (written straight into the database): an admin and a read-only member; pools `pool-a` (one held runner, `linux-docker-7f3c9b02`, and one ordinary), `pool-b` (three held, one of them persistent), `pool-c` (one ordinary, with an answered mark in its events), `pool-d` (empty); one machine `machine-1`. Sign-in was by a seeded session cookie.
- The first database used profile ids that are not UUIDs, so the Configuration tab said "Fleet returned an invalid response". That was the seed's fault; the second database (port 4449) was used for everything on that tab, the panel, the menu and phone widths.
- Pages were reached by clicking the console's own links (checked by a window marker), then reloaded as a spot check.
- Nothing live was called. Nothing to restore.

## Wireframe conformance
| Screen / state | Result |
| --- | --- |
| A1 one place, A2 many | Matches: titles, "Since" / "The first since", mark, link, the three steps |
| A3 none, and field absent | Nothing added, no "0" |
| A4 unreadable (real: events table out of reach) | "Whether runners GitHub gives no answer about hold places is unknown right now.", no callout |
| Capacity request fails (forced) | The block is absent |
| B1 wide row, B2 narrow | Mark as a badge, or as the line under the name where the row is narrow (F's stated departure; the Overview at 1024 px shows the line) |
| B3 panel | Warning with time, machine and steps above the list; "You can't manage this runner..." for the read-only member |
| B4 menu and confirm | Unchanged |
| B5 not marked | No mark and no warning |
| C events | Both titles, the extra line under the first only, the dialog with the three steps |

## State matrix walked
| Control / state | Action | Observed | Result |
| --- | --- | --- | --- |
| Marked row, Runners page, pool-a and pool-b Overview | widths 360, 639, 640, 768, 900, 1023, 1024, 1100, 1279, 1280, 1366, 1440, 1615, 1920 | name shown whole, one mark, no page overflow (pool-a and Runners lines read in full; see Evidence) | PASS |
| Rows, many / answered | answered event written while open | that mark left after the refresh, no reload; pool-b then says 2 places | PASS |
| Row | click; Enter; close button; Escape | panel opens and closes | PASS |
| Badge | hover; click | tooltip with the time; click opens the panel | PASS |
| Unmarked row | open | no warning | PASS |
| Menu, Delete runner | Cancel | no request | PASS |
| Menu, Delete runner | Confirm, with manager and GitHub unreachable | one `POST .../runners/{id}/action`, row and mark gone, pool-a's notice gone, no machine command | PASS |
| Pool notice: one, many, zero, empty pool | Runner pools, pool, Configuration | as above; reload gives the same | PASS |
| "Show the pool's runners" | click | pool Overview with the marked row and its name | PASS |
| "How to clear it by hand" (Overview and Activity) | click, Close; Enter, Escape | dialog opens and closes, focus returns, no event row expands | PASS |
| Events: marked, answered, none | | titles in words; empty pool says "No lifecycle events recorded yet." with no extra line | PASS |
| Dashboard activity | open `/` | both titles in words | PASS |
| 360 px, light and dark | rows, panel, notice, activity, dialog | no sideways overflow | PASS |
| Loading state | not walked separately | | not asserted |

## Console
No page error and no dead component. Errors seen, none from this story's code: 503 on `/api/v1/fleet/health` on the dashboard and 500 on `/api/v1/runner-pools/repositories` on the Configuration tab (this made-up environment), and the forced 500 of the capacity request. The only overlays were dialogs the walkthrough opened.

## Findings
None blocking. Seen, and not from this story (its diff does not change the event columns or the ordinary row):
- Pool Overview at 1024 px: the events table's "Details" and "Runner" headers overlap and the details text has no room.
- Pool Overview at 1024 px: an ordinary row cuts `pool-a-ordinary` (72 of 108 px) and the machine name.

## Evidence
In the run's e2e artifact folder, `u-screenshots/*/`: `pool-a-1024.png`, `pool-a-1280.png`, `runners-1280.png`, `panel-1280.png`, `panel-member.png`, `tooltip-1280.png`, `menu.png`, `events-dialog.png`, `activity-1280.png`, `settings-pool-*.png`, `m-runners-*.png`, `m-panel-*.png`, `m-activity-*.png`, `m-dialog-*.png`. Scratch in the run's temp folder: `settings-held-1280.png`, `m-settings-light.png`.

Name width on the pool-a Overview, pixels shown of pixels needed: 199/199 at 360, 639, 1024, 1100; 151/151 at 640 to 1023 and 1279 to 1920.
