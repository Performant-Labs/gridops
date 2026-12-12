# Handoff-S: Phase 10 - Host I/O pressure and disk latency in host samples and fleet health (#363, copy of gridops#352), cycle 3

**Date:** 2026-12-12
**Branch:** ab/352-in-session
**Issue:** #363 (the PR closes #363 and #352)
**Handoff-T reviewed:** docs/handoffs/0363-io-pressure/handoff-T-green.md (round 4) and handoff-T-red.md
**Handoff-A reviewed:** docs/handoffs/0363-io-pressure/handoff-A.md (plan) and handoff-A-dup.md (diff, round 3)
**Handoff-F reviewed:** docs/handoffs/0363-io-pressure/handoff-F.md (rework round 3)
**Operator-facing report:** [`phase-10-io-pressure-report.html`](phase-10-io-pressure-report.html) (wipe sliders, diff PNGs, composites and the per-section table; the Machines page images in [`screenshots/cycle-2/`](screenshots/cycle-2/), the Fleet health ones in [`screenshots/cycle-1/`](screenshots/cycle-1/); both still describe the head, see below)

## What this cycle is

Cycle 1 (e01bc44) returned REWORK for the clipped Machines-page rows and a missing 1280 px check. Cycle 2 (74c456c) passed the screens and the production code and returned a **test-only** REWORK for one duplicate case in the new browser spec. T deleted that case and adjusted the header comment (round 4), and A-dup and T-green passed.

**Delta since my cycle 2 verdict (74c456c):** `git diff --stat 74c456c..HEAD` outside `docs/handoffs` is one file, `tests/a11y/machine-io-rows.spec.ts` (2 insertions, 2 deletions: the `CASES` entry removed, the header comment reworded). I checked that `git diff 74c456c..HEAD` over `src`, `crates`, `migrations`, `docs/design`, `docs/openapi`, `docs/fleet-agent.md`, `CHANGELOG.md` and `tests/a11y/README.md` is empty. So the production tree is byte-identical to the one I audited and rendered in cycle 2, and every cycle 1 and cycle 2 finding on it stands as PASS.

**Result: PASS. The one cycle 2 item is done; nothing else is open.**

## A precondition
Confirmed. `handoff-A.md` is PASS (plan) and `handoff-A-dup.md` is PASS on the diff (round 3, two warn findings, both "none needed", carried from earlier rounds). I found no quality finding that conflicts with an A verdict.

## T precondition
Confirmed. `handoff-T-green.md` (round 4) reports "Blocking issues: None". Its Rust and vitest results are those of the earlier rounds, which is sound: the only file that changed since is a browser spec.

## Visual-diff-tool precondition (visual / web projects only)
This is a web project, so the browser and visual-diff preconditions apply. **Neither is met literally, and I did not return CANNOT-AUDIT**, as in cycles 1 and 2 (this run's verdict schema has no CANNOT-AUDIT value; the earlier UI audits #141, #145, #159, #169, #172 and #241 went the same way). The deviations are mine and the operator may overrule them.

- **Browser tool.** The `mcp__Claude_in_Chrome__*` tools are not in my tool list in this run. I did not fall back to cascade reasoning or prose. This cycle I again drove a real browser (headless Chromium through Playwright 1.65.1; the cached revision 1248, because the pinned 1255 is not installed on this host) and ran the repo's own spec in it, on the head and on the pre-fix page.
- **ImageMagick.** `compare`, `convert` and `magick` are not on PATH on this host. The cycle 2 pixel counts used an exact any-channel-differs counter on Playwright's PNG decoder (the same count as `compare -metric AE`), and the diff and composite PNGs were written the same way.
- **No re-render this cycle, and why.** The diff since cycle 2 contains no production file, so the Machines page and the Fleet health page render exactly as they did when I captured them. Re-capturing identical code would add no information. The cycle 2 captures (Machines page, 360/768/1280) and the cycle 1 captures (Fleet health) are reused in the report, and the report says so.
- **Reference.** No wireframe or preview exists (A: "Wireframe N/A, no new screen"). The reference is the same page built from the base commit b1972f3, with that commit's recorded fixtures, as in cycle 2.
- **No U handoff.** There is no `handoff-U.md`; the renders in this report are still the only look anyone has taken at these screens.

## Visual diff results (visual / web projects only)

Machines page, measured in cycle 2 and still valid (production code unchanged). "Whole-page delta" counts every differing pixel with the live page (two disks, loaded) laid on the reference. "New rows hidden" is the same live page with the two new rows hidden by script, which should equal the reference.

| Viewport | Pixels different | Whole-page delta | New rows hidden | Height added (2 disks / 8 disks / unknown) | Diff PNG | Composite |
|---|---|---|---|---|---|---|
| 1280x1700 | 6,038 | 0.28% | 10 px (raster noise, see note) | 104 / 284 / 34 px | `screenshots/cycle-2/t3-host-1280-diff-20261212.png` | `screenshots/cycle-2/t3-host-1280-composite-20261212.png` |
| 768x2500 | 5,745 | 0.30% | 0 px | 68 / 96 / 34 px | `screenshots/cycle-2/t3-host-768-diff-20261212.png` | `screenshots/cycle-2/t3-host-768-composite-20261212.png` |
| 360x3100 | 6,039 | 0.54% | 0 px | 84 / 204 / 34 px | `screenshots/cycle-2/t3-host-360-diff-20261212.png` | `screenshots/cycle-2/t3-host-360-composite-20261212.png` |

All three are under 2 %: presumed MATCH, and the diff PNGs confirm the red is only the new rows and the "Uptime" row that moved down.

**Note on the 10 px at 1280 in the hidden-rows control** (carried from cycle 2): one shade step in one channel at a corner of an unrelated number input, present only in the control (script hides the rows after load and forces a repaint). Computed style, attributes and box of that input are identical in both pages, the pre-fix build under the same hiding equals the fixed build under the same hiding, and a second run gave 27 such pixels. It is raster noise from my control, not a delta of this story.

### Per-section delta description

| Section | Viewport(s) | What is different | F documented it | Status |
|---|---|---|---|---|
| Machines page, Latest measurement: new "I/O pressure" and "Disk I/O" rows (two disks) | 1280 | "6.5% full · 8.01% some (5-min average)" on two lines; "sda 30% busy, 2 ms per I/O; nvme0n1 78% busy, 13 ms per I/O" on three. Both cells 159 of 159 px, nothing cut off. | Yes (handoff-F, round 3) | MATCH (cycle 1 REWORK resolved) |
| same, eight disks | 1280, 768, 360 | "Disk I/O" wraps (12, 3 and 8 lines); every disk readable. | Yes | MATCH |
| same, two disks | 768, 360 | One line each at 768 (632 of 632 px); two lines each at 360 (224 of 224 px). | Yes | MATCH |
| same, older agent (`null` / `[]`) | 360, 768, 1280 | One new row "I/O pressure: Unknown", no "Disk I/O" row, no `title`, like the other "Unknown" rows. | Yes | MATCH |
| Hover text | all | Both I/O rows carry their full text as `title`. | Yes | MATCH |
| Fleet health, Now line and concern card | 360, 768, 1280 | Read in full; unchanged since cycle 1. | Yes | MATCH |
| Everything else on the Machines page | 360, 768, 1280 | Nothing, apart from the control noise above. | n/a | MATCH |

Console errors in the cycle 2 renders: none. Horizontal page overflow: 0 px. Axe on reference and live at all three widths: the same findings on both, so no new violation. T ran the whole browser suite on the head this round: 243 of 243 (one fewer case than before).

## Preview / spec sanity check
The brief is the issue copy and I found no source-of-truth defect: its thresholds, protocol rule and "Done when" agree with each other and with the project's conventions. The one open reading, "the host view", A settled by ruling (both screens that show the latest root sample) and F followed it. No ADVISORY-HOLD.

## Spec compliance

| Requirement (brief) | What I checked | Compliant |
|---|---|---|
| Add `/proc/pressure/io` (some/full, avg10/60/300) to the agent's host samples | No Rust diff since cycle 1: `probe::parse_io_pressure` (exact two-decimal parse, `None` when the file is missing), `Measurement.io_pressure` read in `measure()` on Linux, `ObservedSample.io_pressure` in hundredths of a percent; run for real by `fleet_http io_pressure::the_agent_reports_...` per T. | YES |
| Add per-disk await and util for the disk(s) backing Docker and the runner workspaces | `DiskIoReader` from two `/proc/diskstats` readings, `workspace_disks`/`backing_disk` through `st_dev` and `/sys/dev/block`; limitations documented in `docs/fleet-agent.md` and allowed by A. | YES |
| Show them in the host view | Machines page "Latest measurement": rendered and legible at 360, 768 and 1280 px, with two and with eight disks, and for an older agent. Fleet health machine detail: rendered and legible at all three widths. | YES |
| Raise a fleet-health concern when I/O pressure stays high (e.g. full avg300 >= 5 % for 15 min), naming the host and disk | `io-pressure:<host>` in `collect_live`'s loop, one aggregate read, two root samples covering the window, non-NULL and at least 500 basis points, warning, computed afresh so it clears; the title names the host and the detail names the busiest disk. | YES |
| Choose thresholds from measured data and document them | `docs/design/fleet-health.md` row (loaded host 6 to 7 %, this pipeline host 0.13 % over 19 days). | YES |
| Done when: a loaded host shows its I/O pressure in fleet health | Fleet health Now line and concern card read in full at all widths; the Machines rows do as well; `fleet_http io_pressure`, `the_page_matches_the_oracle_on_the_seeded_fleet`, `tests/fleet-health-363-io-pressure.test.ts`, `tests/a11y/machine-io-rows.spec.ts`. | YES |
| Done when: a test raises and clears the concern | `io_pressure_held_high_for_fifteen_minutes_raises_a_concern_and_a_calm_sample_clears_it` (5.00 % high, 4.99 % clears; mutation-checked by T) and `io_pressure_raises_no_concern_from_an_unknown_sample_or_a_short_window`. | YES |
| Done when: the protocol change follows the server-first deploy order | Both new `ObservedSample` fields are `#[serde(default, skip_serializing_if)]`, the protocol version is unchanged, an older agent's heartbeat re-serializes byte for byte (`fleet_io_pressure`), and CHANGELOG "Upgrading" and `docs/fleet-agent.md` carry "Upgrade GridOps before its agents: an older GridOps refuses a sample from a newer agent." The PR body must carry the same sentence and close #363 and #352 (O's step; A asked for it). | YES |
| Scope | `pressure_from`, `pressure_state`, admission, the headroom score, `fleet_host_hourly` and retention are not in the diff. Names are `io_*` and "I/O pressure". This cycle changed one test file and nothing else outside the handoffs. | YES, no over- or under-delivery |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | `MeasurementReadV1` and `SampleReadV1` gain the same two always-present fields; the OpenAPI example equals `fixture.json`. Unchanged since cycle 1. |
| Error handling | PASS | Out-of-range basis points, more than 8 disks, a repeated device and a negative await are refused; a counter that went backwards gives no rate (unknown, never 0). Unchanged. |
| UI/UX match to spec | PASS | Machines page rows read in full at all three widths; cycle 1 FAIL resolved in cycle 2, code unchanged since. |
| Accessibility | PASS | Axe: no new violation at any width; the rows are real text; the full text is also the `title`. |
| Architecture gate | PASS | A and A-dup PASS; nothing below conflicts with them. |
| Code organization | PASS | This cycle's change removes a test case and rewords one comment. No TODO, commented-out code or new dependency anywhere in the branch. |
| Security | PASS | Unchanged; no production change this cycle. |
| Performance | PASS | Unchanged. |
| Visual regression | PASS | No Playwright VR baselines exist in the repo; the before/after render against b1972f3 stands in (above). |
| Naming consistency | PASS | `io_*` in code, "I/O pressure" in the UI. |
| Test quality (`testing/test-quality.md` §7) | PASS | The cycle 2 finding is fixed; see below. |

### Test quality: `tests/a11y/machine-io-rows.spec.ts` (re-audited at the head)
- **Cycle 2 finding fixed.** The `CASES` list now holds two entries: "a desktop with two disks" (1280 px, the reported defect) and "a tablet with eight disks" (768 px, the eight-disk limit). The duplicate "a desktop with eight disks" is gone. `EIGHT_DISKS` is still used (by the tablet case) and `TWO_DISKS` by the desktop case, so no dead constant remains. The header comment now says the two-disk desktop and the eight-disk tablet, which matches the file.
- **Runs green on the head: 2 of 2.** I built the head from `git archive HEAD` into a scratch copy outside the worktree and ran the spec in headless Chromium 1248 (the repo's `playwright.config.ts` with only the port and the browser executable changed).
- **Fails on the pre-fix component, for the right reason: 2 of 2.** The same scratch build with `src/routes/_app/fleet.machines.$hostId.tsx` taken from 6c1608c (the commit before F's fix) fails on the clip assertion: "I/O pressure: needs 248px of 159px" and "Disk I/O: needs 390px of 159px" (1280 px, two disks), "Disk I/O: needs 1723px of 632px" (768 px, eight disks). These are the same numbers as in my cycle 2 run, so the spec still does what cycle 1 item 2 asked.
- **Isolation across regressions (my cycle 2 table, now without the duplicate):** wrapping removed: both fail. Wrapping only from `lg` up: the tablet case fails. Wrapping only below `lg`: the desktop case fails. `title` dropped: both fail. Disk list cut to a few: the tablet case fails. A row left unwrapped at 1280: the desktop case fails. Every regression I could name trips at least one of the two, and neither case duplicates the other.
- **Tier, behavior and proportion.** A browser test is the cheapest tier that can see a clipped line (jsdom cannot; `mobile.spec.ts` renders only phone widths). It asserts rendered width, text and the `title` attribute, not class names. Two cases for a feature story with one UI behavior is proportionate. No tautological, unreachable, mock-shaped or snapshot test in it. The README line says "1280 and 768 px", still true.
- **Other tests in the diff:** unchanged since cycle 1, where I reviewed tier and behavior per test, the raise-and-clear boundary (5.00 % raises, 4.99 % clears), the replay-digest pin, and found no smell.

## Scope check
F delivered the brief's four Fix bullets and three Done-when items, plus the `SampleReadV1` widening A recommended and the lockstep items (fixtures, OpenAPI example, oracle script, docs, CHANGELOG). T's tests cover them, and the browser spec covers the Machines rows at the widths where they had been cut off. No production over-delivery. Under-delivery: none.

## Verdict

PASS. All acceptance criteria are met, the work is spec-compliant, quality is acceptable, and the one cycle 2 finding (a duplicate test case) is resolved with no side effect. Ready for O to commit and open the pull request.

For O: the PR body must close #363 and #352 and carry the sentence "Upgrade GridOps before its agents: an older GridOps refuses a sample from a newer agent."

## Advisory notes
- The concern's text writes "5.00%", "78.00%" and "13.0 ms" (`percent_text` and a `{:.1}` format in `crates/gridops-api/src/fleet/health_live.rs`), where the two screens write "5%", "78%" and "13 ms" (`formatBasisPoints`, `formatDiskIo`). One format would read better, when that file is next touched. Not addressed, non-blocking.
- With eight disks the "Disk I/O" row at 1280 px is 12 lines (a 284 px taller side panel). That is legible and a real host has one or two disks; if it ever matters, listing the busiest disk first would help.
- The concern names a disk only when the newest sample has one (A ruled this; `docs/fleet-agent.md` documents it).
- `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` is timing-sensitive (T's advisory); out of scope here.
- The pinned Chromium (1255) is not installed on this host, so every browser run in F, T and S used the cached 1248.
- Rendered-check limits: the loaded state is injected into the recorded fixtures, not read from a live agent. The real-agent path is covered by `fleet_http io_pressure` (T), the rendering by this audit.
