# Handoff-S: Phase 10 - Host I/O pressure and disk latency in host samples and fleet health (#363, copy of gridops#352), cycle 2

**Date:** 2026-12-12
**Branch:** ab/352-in-session
**Issue:** #363 (the PR closes #363 and #352)
**Handoff-T reviewed:** docs/handoffs/0363-io-pressure/handoff-T-green.md (round 3) and handoff-T-red.md
**Handoff-A reviewed:** docs/handoffs/0363-io-pressure/handoff-A.md (plan) and handoff-A-dup.md (diff, round 2)
**Handoff-F reviewed:** docs/handoffs/0363-io-pressure/handoff-F.md (rework round 3)
**Operator-facing report:** [`phase-10-io-pressure-report.html`](phase-10-io-pressure-report.html) (wipe sliders, diff PNGs, composites and the per-section table; this cycle's images in [`screenshots/cycle-2/`](screenshots/cycle-2/), the unchanged Fleet health ones in [`screenshots/cycle-1/`](screenshots/cycle-1/))

## What this cycle is

Cycle 1 (commit e01bc44) returned REWORK with two items: (1) the new "I/O pressure" and "Disk I/O" rows of the Machines page were cut off at 1280 px, and (2) a 1280 px browser check was missing. F fixed item 1 in one production file (`src/routes/_app/fleet.machines.$hostId.tsx`), T wrote item 2 (`tests/a11y/machine-io-rows.spec.ts`, plus a line in `tests/a11y/README.md`), and A-dup and T-green passed. I re-audited the head. `git diff e01bc44..HEAD` outside `docs/handoffs` is exactly those three files; no Rust, migration, protocol, oracle, fixture or docs file changed, so every cycle 1 finding on them stands as PASS.

**Result: the screens now pass; one test case is a duplicate and must go (test only).**

## A precondition
Confirmed. `handoff-A.md` is PASS (plan) and `handoff-A-dup.md` is PASS on the diff (round 2, 2 warn, both "none needed"). I found no quality finding that conflicts with an A verdict.

## T precondition
Confirmed. `handoff-T-green.md` (round 3) reports "Blocking issues: None". Its Rust results are those of the previous round, which is sound: the diff since then is the one TSX file and the test files.

## Visual-diff-tool precondition (visual / web projects only)
This is a web project and the diff changes two screens, so the browser and visual-diff preconditions apply. **Neither is met literally, and I did not return CANNOT-AUDIT**, as in cycle 1. The two deviations are mine; the operator may overrule them.

- **Browser tool.** The `mcp__Claude_in_Chrome__*` tools are not in my tool list in this run, and this run's verdict schema has no CANNOT-AUDIT value (as in the earlier UI audits #141, #145, #159, #169, #172 and #241). I did not fall back to cascade reasoning or prose: every claim below is from a rendered page in headless Chromium driven by Playwright 1.65.1, which is the path the role names as the only reliable one for 360/768/1280. Playwright wants Chromium revision 1255, which is not installed; I used the cached revision 1248.
- **ImageMagick.** `compare`, `convert` and `magick` are not on PATH on this host. I counted differing pixels myself (any channel different, zero fuzz: the same count as `compare -metric AE`) with Playwright's bundled PNG decoder, and wrote the diff and composite PNGs the same way. Playwright itself and an equivalent exact pixel count were present, which is what the precondition protects.
- **Reference.** There is no wireframe or preview (A: "Wireframe N/A, no new screen"). The reference is the same page built from the base commit b1972f3, with that commit's own recorded fixtures (they differ from the head's only by the I/O fields). Both builds are the same Vite build with the same build number and commit label, served statically, every `/api/v1` call answered from `tests/a11y/api-fixtures.json` for an administrator and the page clock fixed at the recording time, as `tests/a11y/api.ts` does. The recording predates this change, so for the loaded state I injected the brief's loaded reading (full avg300 6.5 %, some avg300 8.01 %, disks `sda` 30 % / 2 ms and `nvme0n1` 78 % / 13 ms) into host-i's measurement; also eight disks (the most a sample may carry) and the older-agent state (`null` and `[]`).
- **Viewports.** 360, 768 and 1280 px wide, tall (360x3100, 768x2500, 1280x1700) because the app scrolls inside its own panel, as in cycle 1.
- **Fleet health not re-rendered.** The only production file that changed since cycle 1 is the Machines page, so the cycle 1 Fleet health captures and their diffs (new "I/O pressure" line, the concern card) still describe the head; I reuse them in the report and say so there.
- **No U handoff.** There is no `handoff-U.md`; this render is still the only look anyone has taken at these screens.

## Visual diff results (visual / web projects only)

Machines page, cycle 2. "Whole-page delta" counts every differing pixel with the live page (two disks, loaded) laid on the reference. "New rows hidden" is the same live page with the two new rows hidden by script, which should equal the reference.

| Viewport | Pixels different | Whole-page delta | New rows hidden | Height added (2 disks / 8 disks / unknown) | Diff PNG | Composite |
|---|---|---|---|---|---|---|
| 1280x1700 | 6,038 | 0.28% | 10 px (see note) | 104 / 284 / 34 px | `screenshots/cycle-2/t3-host-1280-diff-20261212.png` | `screenshots/cycle-2/t3-host-1280-composite-20261212.png` |
| 768x2500 | 5,745 | 0.30% | 0 px | 68 / 96 / 34 px | `screenshots/cycle-2/t3-host-768-diff-20261212.png` | `screenshots/cycle-2/t3-host-768-composite-20261212.png` |
| 360x3100 | 6,039 | 0.54% | 0 px | 84 / 204 / 34 px | `screenshots/cycle-2/t3-host-360-diff-20261212.png` | `screenshots/cycle-2/t3-host-360-composite-20261212.png` |

All three are under 2 %: presumed MATCH, and the diff PNGs confirm the red is only the new rows and the "Uptime" row that moved down (at 1280 in the side panel; the main column does not move). The images in the report are windows around the changed region (cut from the full pages the numbers were measured on).

**Note on the 10 px at 1280 in the hidden-rows control.** They are one shade step (1 of 255 in one channel) at the bottom-right corner of an unrelated number input (the "Disk" budget, 3 %-opacity shadow). They appear only in the control, where script hides the rows after load and forces a repaint; the real comparison (loaded page against reference) has no differing pixel there (the diff PNG has no red at that corner). Computed style, attributes and box of that input are identical in both pages, the pre-fix build (6c1608c) under the same hiding equals the fixed build under the same hiding (0 px), and a second run of the control gave 27 such pixels. So it is raster noise from my control and I do not count it as a delta of this story. Cycle 1's control read 0 here.

### Per-section delta description

| Section | Viewport(s) | What is different | F documented it | Status |
|---|---|---|---|---|
| Machines page, Latest measurement: new "I/O pressure" and "Disk I/O" rows (two disks) | 1280 | "6.5% full · 8.01% some (5-min average)" on two lines; "sda 30% busy, 2 ms per I/O; nvme0n1 78% busy, 13 ms per I/O" on three. Both cells 159 of 159 px, nothing cut off, the busiest disk and the averaging label readable. Cycle 1: both cut off. | Yes (handoff-F, round 3) | MATCH (cycle 1 REWORK resolved) |
| same, eight disks | 1280 | "Disk I/O" wraps to 12 lines, every disk readable. | Yes | MATCH |
| same | 768 | Both rows on one line each (632 of 632 px). With eight disks "Disk I/O" wraps to three lines and all eight read (cycle 1: three shown, then cut off). | Yes | MATCH (cycle 1 DELTA resolved) |
| same | 360 | Both rows wrap to two lines (224 of 224 px); eight disks: eight lines, all readable. Same as cycle 1. | Yes | MATCH |
| same, older agent (`null` / `[]`) | 360, 768, 1280 | One new row "I/O pressure: Unknown", no "Disk I/O" row, no `title`, like the other "Unknown" rows. | Yes | MATCH |
| Hover text | all | Both I/O rows carry their full text as `title` (cycle 1: none). The repo's phone check (a `title` that says something the screen does not show) still passes, because the text is on screen. | Yes | MATCH |
| Fleet health, Now line and concern card | 360, 768, 1280 | Unchanged since cycle 1 (cycle 1 images reused): MATCH. | Yes | MATCH |
| Everything else on the Machines page | 360, 768, 1280 | Nothing, apart from the control noise above. | n/a | MATCH |

Console errors during the renders: none. Horizontal page overflow: 0 px in every capture (reference, live, eight disks). Axe (WCAG 2.0/2.1/2.2 A and AA plus best practice) on the reference and the live page at all three widths: the same findings on both (`region` moderate at each width, plus `landmark-unique` moderate at 1280), so no new violation. I did not re-run the whole `npm run test:a11y` suite; T ran it (244 of 244 with the Chromium 1248 swap), and I ran the new spec myself, below.

## Preview / spec sanity check
The brief is the issue copy and I found no source-of-truth defect: its thresholds, protocol rule and "Done when" agree with each other and with the project's conventions. The one open reading, "the host view", A settled by ruling (both screens that show the latest root sample) and F followed it. No ADVISORY-HOLD.

## Spec compliance

| Requirement (brief) | What I checked | Compliant |
|---|---|---|
| Add `/proc/pressure/io` (some/full, avg10/60/300) to the agent's host samples | Unchanged since cycle 1 (no Rust diff): `probe::parse_io_pressure` (exact two-decimal parse, `None` when the file is missing), `Measurement.io_pressure` read in `measure()` on Linux, `ObservedSample.io_pressure` in hundredths of a percent; run for real by `fleet_http io_pressure::the_agent_reports_...` per T. | YES |
| Add per-disk await and util for the disk(s) backing Docker and the runner workspaces | Unchanged: `DiskIoReader` from two `/proc/diskstats` readings, `workspace_disks`/`backing_disk` through `st_dev` and `/sys/dev/block`; limitations documented in `docs/fleet-agent.md` and allowed by A. | YES |
| Show them in the host view | Machines page "Latest measurement": **rendered and legible at 360, 768 and 1280 px, with two and with eight disks, and for an older agent**. Fleet health machine detail: rendered and legible at all three widths (cycle 1, unchanged). | YES (cycle 1: NO at 1280) |
| Raise a fleet-health concern when I/O pressure stays high (e.g. full avg300 >= 5 % for 15 min), naming the host and disk | Unchanged: `io-pressure:<host>` in `collect_live`'s loop, one aggregate read, 2 root samples covering the window, non-NULL and at least 500 basis points, warning, computed afresh so it clears; title names the host and the detail names the busiest disk. | YES |
| Choose thresholds from measured data and document them | Unchanged: `docs/design/fleet-health.md` row (loaded host 6 to 7 %, this pipeline host 0.13 % over 19 days). | YES |
| Done when: a loaded host shows its I/O pressure in fleet health | Fleet health Now line and concern card read in full at all widths (cycle 1); the Machines rows now do as well; `fleet_http io_pressure`, `the_page_matches_the_oracle_on_the_seeded_fleet`, `tests/fleet-health-363-io-pressure.test.ts`. | YES |
| Done when: a test raises and clears the concern | `io_pressure_held_high_for_fifteen_minutes_raises_a_concern_and_a_calm_sample_clears_it` (5.00 % high, 4.99 % clears; mutation-checked by T) and `io_pressure_raises_no_concern_from_an_unknown_sample_or_a_short_window`. | YES |
| Done when: the protocol change follows the server-first deploy order | Both new `ObservedSample` fields are `#[serde(default, skip_serializing_if)]`, protocol version unchanged, an older agent's heartbeat re-serializes byte for byte (`fleet_io_pressure`), CHANGELOG "Upgrading" and `docs/fleet-agent.md` carry "Upgrade GridOps before its agents: an older GridOps refuses a sample from a newer agent." The PR body must carry the same sentence (O's step; A asked for it). | YES |
| Scope | `pressure_from`, `pressure_state`, admission, the headroom score, `fleet_host_hourly` and retention are not in the diff. Names are `io_*` and "I/O pressure". This cycle's rework touched one component and one test file, nothing else (`git diff e01bc44..HEAD`). | YES, no over- or under-delivery |

### The rework itself (F)
`MeasurementGroup` now builds each I/O value once (`ioPressure`, `diskIo`), renders it in a `whitespace-normal` span inside the existing `PropertyRow` cell and passes the same text as the row's `title`; "I/O pressure" gets a `title` only when known. It reuses `PropertyRow` unchanged and follows the local pattern in `src/routes/_app/runner-pools.$poolId.index.tsx:123` (A-dup agreed). Its evidence entries (`src/components/page.tsx:256` and `:272`, the runner-pools line) match the source, which I re-read. F kept the agent's disk order rather than putting the busiest disk first (my cycle 1 option): with wrapping no disk is lost, so I accept that.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | Unchanged since cycle 1: `MeasurementReadV1` and `SampleReadV1` gain the same two always-present fields; the OpenAPI example equals `fixture.json`. |
| Error handling | PASS | Unchanged: out-of-range basis points, more than 8 disks, a repeated device and a negative await are refused; a counter that went backwards gives no rate (unknown, never 0). |
| UI/UX match to spec | PASS | Machines page rows read in full at all three widths (above); cycle 1 FAIL resolved. |
| Accessibility | PASS | Axe: no new violation at any width; the rows are real text; the full text is also the `title`. |
| Architecture gate | PASS | A and A-dup PASS; nothing below conflicts with them. |
| Code organization | PASS | The rework is 8 changed lines in one component; no TODO, commented-out code or new dependency. The comment above `ioPressure` names the reason. |
| Security | PASS | Unchanged; rendering only this cycle. |
| Performance | PASS | Unchanged; the rework adds two string builds per render of a small group. |
| Visual regression | PASS | No Playwright VR baselines exist in the repo; the before/after render against b1972f3 stands in (above). |
| Naming consistency | PASS | `io_*` in code, "I/O pressure" in the UI. |
| Test quality (`testing/test-quality.md` §7) | **FAIL (one finding)** | One duplicate-signal case in the new spec; see below. |

### Test quality: `tests/a11y/machine-io-rows.spec.ts`
T wrote three cases (a loop over `CASES`), all with the same assertions: every "Latest measurement" row has `scrollWidth <= clientWidth`, the text names "6.5% full" and "nvme0n1 78% busy, 13 ms per I/O", one entry per disk, and the two I/O rows carry their text as `title`. The cases are (a) 1280 px with two disks, (b) 1280 px with eight disks, (c) 768 px with eight disks.

What I checked, myself, against builds in scratch:
- **Passes on the head:** 3 of 3.
- **Fails on the pre-fix component (6c1608c) for the right reason:** 3 of 3 fail on the clip assertion ("I/O pressure: needs 248px of 159px", "Disk I/O: needs 390px of 159px" for (a); "needs 1723px of 159px" for (b)). Same numbers as S's cycle 1 finding and F's and T's scratch runs. So the file does what item 2 asked.
- **Tier and style:** a browser test is the cheapest tier that can see a clipped line (jsdom cannot; `mobile.spec.ts` renders only phone widths, where the cell already wraps). It asserts rendered width, text and the `title` attribute, not class names. It uses the suite's `open` and `edit` helpers and the README entry is accurate.

**Finding (delete or merge): case (b), "a desktop with eight disks" (1280 px, eight disks), is a duplicate-signal sibling.** Mentally breaking the targeted code in each way I can think of:

| Regression | (a) 1280 / 2 | (b) 1280 / 8 | (c) 768 / 8 |
|---|---|---|---|
| wrapping span removed | fails | fails | fails |
| wrapping only from `lg` up | passes | passes | **fails** |
| wrapping only below `lg` | fails | fails | passes |
| `title` dropped | fails | fails | fails |
| disk list cut to a few (`slice`) | passes | fails | fails |
| a row left unwrapped at 1280 | fails | fails | passes |

(b) is never the only test to fail in any row: whenever it fails, (a) or (c) fails too. It runs the same branch at the same width as (a) with a larger data value, and it asserts the same things (§3: "inputs that flow through the same branch are ONE test", §6 "duplicate-signal sibling"). The two that remain, (a) the reported defect and (c) the tablet width plus the eight-disk limit I raised as an advisory, trip on every regression in the table. T's handoff reasons "two disks, eight, and a width other than the panel" as three cases, but the width variation is what (c) already gives, and S's cycle 1 item 2 asked for one 1280 px check. The rubric gives this the same weight as a missing test, so it is a gate finding. It is cheap and test-only.

No other test in the diff has a finding: the Rust, vitest and browser tests of the earlier rounds were reviewed in cycle 1 (tier and behavior per test, raise-and-clear with its boundary, replay-digest pin, no tautology, no snapshot-everything), and no test other than this new spec changed since.

## Scope check
F delivered the brief's four Fix bullets and three Done-when items, plus the `SampleReadV1` widening A recommended and the lockstep items. This cycle: F's rework is exactly cycle 1 item 1; T's spec is cycle 1 item 2, with one case more than needed. No production over-delivery. Under-delivery: none.

## Verdict

REWORK (test only) — the screens and the production code pass; one test case is a duplicate. Required change:

1. In `tests/a11y/machine-io-rows.spec.ts`, delete the `CASES` entry `{ name: "a desktop with eight disks", width: 1280, disks: EIGHT_DISKS }`. Keep the other two. The file's header comment already describes the desktop and tablet widths; if it mentions the "eight disks a sample may carry" in a way that now reads wrong at 1280, adjust it, and leave `tests/a11y/README.md` as it is (it says "1280 and 768 px", still true). After the change, run the spec: it must still pass on the head (2 of 2) and still fail on the pre-fix component.

TEST-ONLY: no `src/` change is required, and nothing on the screens changes, so this cycle's renders and report stand.

## Advisory notes
- The concern's text writes "5.00%", "78.00%" and "13.0 ms" (`percent_text` and a `{:.1}` format in `crates/gridops-api/src/fleet/health_live.rs`), where the two screens write "5%", "78%" and "13 ms" (`formatBasisPoints`, `formatDiskIo`). One format would read better, when that file is next touched. Not addressed, non-blocking (as in cycle 1).
- With eight disks the "Disk I/O" row at 1280 px is 12 lines (a 284 px taller side panel). That is legible and a real host has one or two disks; if it ever matters, listing the busiest disk first would help. Not required.
- The concern names a disk only when the newest sample has one (A ruled this; `docs/fleet-agent.md` documents it).
- `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` is timing-sensitive (T's advisory); out of scope here.
- Rendered-check limits: the loaded state is injected into the recorded fixtures, not read from a live agent. The real-agent path is covered by `fleet_http io_pressure` (T), the rendering by this audit.
