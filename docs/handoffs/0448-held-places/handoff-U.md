# Handoff-U: Phase 8 - Runners that keep a place GitHub gives no answer about (#448)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Issue:** #448
**Handoff-T-green reviewed:** `docs/handoffs/0448-held-places/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0448-held-places/handoff-F.md`
**Approved wireframe:** `docs/handoffs/0448-held-places/wireframe.html`

**Verdict: PASS.** No behavioral defect and no wireframe divergence that needs a fix.

## T precondition
Confirmed: T-green returned no blocking issue.

## Run environment and its limit
- Console: `npm run build` on this branch, served by `npx vite preview --host 127.0.0.1 --port 4448 --strictPort`; headless Chromium (Playwright).
- API: **not the real server.** Every `/api/v1` answer was made up in the walkthrough script from `tests/a11y/api-fixtures.json` (role admin), with the new fields added per state.
- Why: `cargo build -p gridops-api` failed here before compiling this change. The machine's shared compiler-cache server still points at the temp folder of another, finished run, and this run's hook refuses an override of the compiler wrapper. No workaround was used and the server was not touched. This is for the operator to fix; it would stop any later Rust build in this state.
- So the real API's answers were not driven in the browser. They rest on T's `fleet_http` tests; I compared the field names and types in the diff of `profiles.rs`, `limits.rs` and `resources.rs` with what the console reads and what the made-up answers used.
- Nothing live was called and no shared state changed. Nothing to restore.
- Pages were reached by clicking the console's own links (client-side routing; no reload, checked by a window marker), then reloaded as a spot check.

## Wireframe conformance
| Screen / state | Result |
| --- | --- |
| A1 one place, A2 many | Matches: titles, "Since" / "The first since", link, steps; placed after the limit sentence and before the empty-places notice |
| A3 none, field absent | Nothing added, no "0" |
| A4 unreadable | "...is unknown right now." and no callout; with empty places also unreadable, both sentences follow each other |
| Capacity request fails | Block absent, as before |
| B1 wide row | Badge, warning dot, tooltip text match at 1280 px and above. Below 1280 px the "GitHub" badge, and below 768 px the platform badge, are hidden on marked rows (F's stated departure). Accepted: the wireframe draws "wide" only, and both values are in the panel |
| B2 phone | Second line "No answer from GitHub · place held" |
| B3 panel | Warning above the list with time, machine and steps; one scrolling area for warning and list; "You can't manage this runner..." when `canManage` is false |
| B4 menu | Unchanged, confirm dialog unchanged |
| B5 not marked | No badge, line or warning |
| C, C2 events | Both titles, the extra line only under the first, dialog "Clear a runner by hand" with the three steps |

## State matrix walked
| Control / state | Action | Observed | Result |
| --- | --- | --- | --- |
| Runners, one marked | sidebar link | 1 mark; the other rows as before | PASS |
| Runners, many (3) | reload | 3 marks | PASS |
| Runners, answered again (0) | wait for the refresh | mark gone without reload; still gone after navigating away and back | PASS |
| Badge | hover; click | tooltip with the time; click opens the panel | PASS |
| Row | Enter on the focused row; close button; Escape | panel opens and closes | PASS |
| Unmarked row | open | no warning in the panel | PASS |
| Menu, Delete runner | Cancel | no request sent | PASS |
| Menu, Delete runner | Confirm | one `POST .../runners/{id}/action`, row and mark gone | PASS |
| Pool settings: one, many, 0, null, absent, both unknown, with empty places, request failed | Runner pools, pool, Configuration | as in the conformance table; reload gives the same | PASS |
| "Show the pool's runners" | click | pool Overview with the marked row and the events | PASS |
| "How to clear it by hand" | click, Close; Enter, Escape | dialog opens and closes, focus returns, no event row expands or collapses | PASS |
| Events, empty | reload | "No activity yet", no extra line | PASS |
| Dashboard activity | open `/` | both event titles in words | PASS |
| Loading state | not walked separately | nothing is added until the answer arrives | not asserted |

**Widths.** Rows at 360, 639, 640, 768, 900, 1024, 1279, 1280 and 1440 px: one mark at each; the name `pool-a-7f3c` is never cut.
**360 px, light and dark:** rows, panel, settings (one and many), activity, dialog; no sideways overflow.
**Short screens** (360x640, 375x553, 320x568, 667x375, 844x390, 1280x600, 1280x500): the panel scrolls as one, so the warning, the steps and the list stay reachable.

## Console
No page error. The only console error is a 500 on `/api/v1/runner-pools/repositories` on the pool's Configuration tab: the recorded fixtures answer it so (it comes from GitHub), and the forced capacity failure adds its own.

## Findings
None blocking. For S:
- With a 20-character name (`linux-docker-7f3c9b02`) the marked row cuts the name by 28 px at 1024 px and 17 px at 1280 px, and at 1280 px also shows the machine and pool names shortened. Unmarked rows with more chips cut names the same way, and the panel has the full values.

## Evidence
Screenshots are in the run's e2e artifact folder under `u-screenshots/`, among them `runners-1280.png`, `runners-short-640.png`, `runners-short-1024.png`, `runners-long-1280.png`, `panel-1280.png`, `pool-one-1280.png`, `pool-many-1280.png`, `pool-null-1280.png`, `pool-overview-1280.png`, `activity-1280.png`, `events-dialog-1280.png`, `m-runners-light.png`, `m-runners-dark.png`, `m-panel-settled-light.png`, `m-panel-settled-dark.png`, `m-settings-1-light.png`, `m-activity-light.png`, `m-dialog-light.png` and `dashboard.png`. (`m-panel-light.png` and `m-panel-dark.png` were taken during the opening animation; use the `settled` ones.)
