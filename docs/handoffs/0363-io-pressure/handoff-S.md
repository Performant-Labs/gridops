# Handoff-S: Phase 10 - Host I/O pressure and disk latency in host samples and fleet health (#363, copy of gridops#352)

**Date:** 2026-12-12
**Branch:** ab/352-in-session
**Issue:** #363 (the PR closes #363 and #352)
**Handoff-T reviewed:** docs/handoffs/0363-io-pressure/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0363-io-pressure/handoff-A.md (plan) and handoff-A-dup.md (diff)
**Handoff-F reviewed:** docs/handoffs/0363-io-pressure/handoff-F.md
**Operator-facing report:** [`phase-10-io-pressure-report.html`](phase-10-io-pressure-report.html) (wipe sliders, diff PNGs, composites and the per-section table; images in [`screenshots/cycle-1/`](screenshots/cycle-1/))

## A precondition
Confirmed. `handoff-A.md` is PASS (plan, 0 block, 7 warn, 5 of them rulings) and `handoff-A-dup.md` is PASS on the diff (2 warn, both "none needed"). I found no quality finding that conflicts with an A verdict.

## T precondition
Confirmed. `handoff-T-green.md` reports "Blocking issues: None" (round 2, after the sentinel-stopped round 1). Its one workspace-run failure, `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading`, is a timing test in a file this diff does not touch (`git diff` shows no change to `health.rs`), which T re-ran alone (5 of 5) and in groups.

## Visual-diff-tool precondition (visual / web projects only)
This is a web project and the diff changes two screens, so the browser and visual-diff preconditions apply. **Neither is met literally, and I did not return CANNOT-AUDIT.** The two deviations are mine; the operator may overrule them.

- **Browser tool.** The `mcp__Claude_in_Chrome__*` tools are not in my tool list in this run, and this run's verdict schema has no CANNOT-AUDIT value (as in the earlier UI audits #141, #145, #159, #169, #172 and #241). I did not fall back to cascade reasoning or prose: every claim below is from a rendered page in headless Chromium driven by Playwright 1.65.1, which is the path the role names as the only reliable one for 360/768/1280. Playwright wants Chromium revision 1255, which is not installed; I used the cached revision 1248.
- **ImageMagick.** `compare`, `convert` and `magick` are not on PATH on this host. I counted differing pixels myself (any channel different, zero fuzz: the same count as `compare -metric AE`) with Playwright's bundled PNG decoder, and wrote the diff and composite PNGs the same way. Where the new line pushes the content below it down, I also aligned the two pages by rows (below). Playwright itself and an equivalent exact pixel count were present, which is what the precondition protects.
- **Reference.** There is no wireframe or preview for this story (A: "Wireframe N/A, no new screen"). The reference is the same pages built from the base commit b1972f3. Both builds are the same Vite build of `src/` with the same build number and commit label, served with `vite preview`, with every `/api/v1` call answered from the repo's recorded fixtures (`tests/a11y/api-fixtures.json`) for an administrator, and the page clock fixed at the recording time, exactly as `tests/a11y/api.ts` does. The recording predates this change, so its I/O fields are `null` and `[]`; for the loaded state I injected a loaded reading (full avg300 6.5 %, some avg300 8.01 %, disks `sda` 30 % / 2 ms and `nvme0n1` 78 % / 13 ms, the brief's loaded figures) into host-i's live stats, its machine record and (for one capture) a concern.
- **Viewports.** 360, 768 and 1280 px wide. The app scrolls inside its own panel, so I used tall viewports sized to the content (360x5300, 768x3700, 1280x3500 for Fleet health; 360x3100, 768x2500, 1280x1700 for the Machines page), the same approach as #141 and #241.
- **No U handoff.** T-green asks U to walk the Machines page rows and the machine-detail line. This run has no `handoff-U.md`, so this render is the only look anyone has taken at these two screens.

## Visual diff results (visual / web projects only)

"Whole-page delta" counts every differing pixel with the two pages laid on top of each other. The new line pushes everything below it down, so for the long Fleet health page it overstates the change (the same effect #241 recorded). The last two columns are the meaningful ones: with the new line and rows **removed** from the live page it equals the reference pixel for pixel (0 px in all six pairs), and the row-aligned comparison finds only the new rows.

| Page, viewport | Pixels different (whole page, loaded) | Whole-page delta | With new rows removed | Rows added (aligned) | Diff PNG | Composite |
|---|---|---|---|---|---|---|
| Fleet health, 1280x3500 | 343,032 | 7.66% | 0 px | 52 px (32 px if unknown) | `screenshots/cycle-1/t3-health-1280-diff-20261212.png` | `screenshots/cycle-1/t3-health-1280-composite-20261212.png` |
| Fleet health, 768x3700 | 252,190 | 8.87% | 0 px | 52 px (32 px if unknown) | `screenshots/cycle-1/t3-health-768-diff-20261212.png` | `screenshots/cycle-1/t3-health-768-composite-20261212.png` |
| Fleet health, 360x5300 | 142,470 | 7.47% | 0 px | 52 px (32 px if unknown) | `screenshots/cycle-1/t3-health-360-diff-20261212.png` | `screenshots/cycle-1/t3-health-360-composite-20261212.png` |
| Machines page, 1280x1700 | 3,438 | 0.16% | 0 px | 27 px (two one-line rows; 13 px if unknown) | `screenshots/cycle-1/t3-host-1280-diff-20261212.png` | `screenshots/cycle-1/t3-host-1280-composite-20261212.png` |
| Machines page, 768x2500 | 5,284 | 0.28% | 0 px | 27 px (two one-line rows; 13 px if unknown) | `screenshots/cycle-1/t3-host-768-diff-20261212.png` | `screenshots/cycle-1/t3-host-768-composite-20261212.png` |
| Machines page, 360x3100 | 5,586 | 0.50% | 0 px | 67 px (two two-line rows; 13 px if unknown) | `screenshots/cycle-1/t3-host-360-diff-20261212.png` | `screenshots/cycle-1/t3-host-360-composite-20261212.png` |

The images in the report are windows around the changed region (1500 px or less), cut from the full pages the numbers were measured on. The row alignment ignores two things that are not changes: anti-aliasing of the usage chart below the new line (a fractional vertical position) and a one-pixel text snap. On Fleet health at 1280 and on the host page at 1280 the sidebar and the side panel are compared as their own columns, because they do not move with the main content.

### Per-section delta description

| Section | Viewport(s) | What is different | F documented it | Status |
|---|---|---|---|---|
| Fleet health, a machine's Now section: new "I/O pressure" line under "Disk free" | 360, 768, 1280 | "I/O pressure: 6.5% stalled (5-min average) · busiest disk nvme0n1 78% busy, 13 ms per I/O" (or "unknown" for an older agent). Two lines, nothing cut off, nothing overflows sideways; content below moves down 52 px (32 px unknown) and is otherwise identical. | Yes (handoff-F, UI) | MATCH |
| Fleet health, concerns: new "host-i is under I/O pressure" card | 360, 768, 1280 | Reads in full (host, 15 min, 5.00 %, busiest disk, latency). The card is the existing generic one. | Yes | MATCH |
| Machines page, Latest measurement: new "I/O pressure" and "Disk I/O" rows | 360 | Both wrap and read in full. | Yes | MATCH |
| same | 768 | Both fit on one line with two disks. With eight disks (the most a sample may carry) "Disk I/O" shows three and is cut off. A real host has one or two disks, so this is not blocking by itself. | Partly (limit is documented, the cut-off is not) | MATCH (DELTA with 8 disks) |
| same | **1280** | **Both rows are cut off at the edge of the 296 px side panel**: "6.5% full · 8.01% some (5-" (needs 242 px of 159) and "sda 30% busy, 2 ms per I/" (needs 386 px of 159). The busiest disk (nvme0n1, 78 %) and the "5-min average" label cannot be read, and the row has no `title`. | No | **REWORK** |
| Everything else on both pages | 360, 768, 1280 | Nothing. 0 px with the new rows removed, in all six pairs. | n/a | MATCH |

Console errors during the renders: none. Horizontal page overflow: 0 px in every capture. Axe (WCAG 2.0/2.1/2.2 A and AA plus best practice) on the base and on the loaded head, both pages at all three widths: the same single `region` (moderate) finding on both, so no new violation. The repo's own browser suite (`npm run test:a11y`, run on a scratch copy of the head with the cached Chromium) passed **241 of 241**. That suite renders only at 360 and 390 px, where these rows wrap, so it cannot see the defect above.

## Preview / spec sanity check
The brief is the issue copy and I found no source-of-truth defect: its thresholds, protocol rule and "Done when" agree with each other and with the project's conventions (integer units, a server-first additive field, a concern computed afresh on each read). The one open reading, "the host view", A settled by ruling (both screens that show the latest root sample), and F followed the ruling. No ADVISORY-HOLD.

## Spec compliance

| Requirement (brief) | What I checked | Compliant |
|---|---|---|
| Add `/proc/pressure/io` (some/full, avg10/60/300) to the agent's host samples | `probe::parse_io_pressure` reads the kernel's two-decimal text exactly (no floats), `None` when the file is missing; `Measurement.io_pressure` is read in `measure()` on Linux; `ObservedSample.io_pressure` carries the six values in hundredths of a percent. Run for real by `fleet_http io_pressure::the_agent_reports_...` per T. | YES |
| Add per-disk await and util for the disks backing Docker and the runner workspaces | `DiskIoReader` from two `/proc/diskstats` readings: await = (read+write ms) / completed in microseconds, util = io_ticks / elapsed clamped to 100 %; fields and field order checked against the kernel layout; `workspace_disks`/`backing_disk` find the whole disk behind `/var/lib/docker` and `SHARED_WORK_ROOT` through `st_dev` and `/sys/dev/block`. A non-default Docker `data-root` and non-block filesystems add no disk: documented in `docs/fleet-agent.md` and allowed by A. | YES |
| Show them in the host view | Fleet health machine detail: rendered, correct at all widths. Machines page "Latest measurement": **cut off at 1280 px** (above). | **NO (Machines page, desktop)** |
| Raise a fleet-health concern when I/O pressure stays high (e.g. full avg300 ≥ 5 % for 15 min), naming the host and disk | `io-pressure:<host>` in `collect_live`'s loop; one aggregate read on `host_samples_host_time_idx`; needs at least 2 root samples covering the 15 min (oldest within 2 min of the start, newest within 2 min of now), all non-NULL and at least 500 basis points; warning, `since` null, links to the machine's row; the title names the host and the detail names the busiest disk by util with its latency (and leaves the disk out when none is known, as A ruled). Computed afresh each read, so it clears. | YES |
| Choose thresholds from measured data and document them | `docs/design/fleet-health.md` row: the loaded host of the issue read 6 to 7 % (await 12 to 14 ms, util 75 to 79 %), the pipeline host averaged 0.13 % over 19 days. I re-checked the second figure from this host's `/proc/pressure/io` (`full total` 2,209,355,997 µs over 19 d 22 h of uptime is 0.128 %). | YES |
| Done when: a loaded host shows its I/O pressure in fleet health | Rendered from a loaded reading: the Now line and the concern card read correctly at 360, 768 and 1280. Also `fleet_http io_pressure::a_loaded_hosts_io_pressure_reaches_...` and `the_page_matches_the_oracle_on_the_seeded_fleet`. | YES |
| Done when: a test raises and clears the concern | `io_pressure_held_high_for_fifteen_minutes_raises_a_concern_and_a_calm_sample_clears_it` (a sample at exactly 5.00 % is high, 4.99 % clears; mutation-checked by T), and `io_pressure_raises_no_concern_from_an_unknown_sample_or_a_short_window`. | YES |
| Done when: the protocol change follows the server-first deploy order | Both new `ObservedSample` fields are `#[serde(default, skip_serializing_if)]`, the protocol version is unchanged, `fleet_io_pressure` pins that an older agent's heartbeat re-serializes byte for byte (the replay digest), and CHANGELOG "Upgrading" and `docs/fleet-agent.md` carry "Upgrade GridOps before its agents: an older GridOps refuses a sample from a newer agent." The PR body must carry the same sentence (O's step; A asked for it). | YES |
| Scope | `pressure_from`, `pressure_state`, admission, the headroom score, `fleet_host_hourly` and retention are not in the diff (checked). Names are `io_*` and "I/O pressure", never a bare "Pressure". | YES, no over- or under-delivery beyond the finding |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | `MeasurementReadV1` and `SampleReadV1` gain the same two always-present fields (`ioPressure` null or object, `ioDisks` list); the OpenAPI example equals `fixture.json`. |
| Error handling | PASS | Out-of-range basis points, more than 8 disks, a repeated device and a negative await are refused by both requests; a malformed stored disk list is a typed read error. A counter that went backwards gives no rate (unknown, never 0). |
| UI/UX match to spec | **FAIL** | Machines page rows cut off at 1280 px. The Fleet health line and the concern card are fine. |
| Accessibility | PASS | Axe: no new violation on either page at any width; the new line is real text with a testid, the label word is "I/O pressure". The cut-off text has no `title`, which is part of the finding. |
| Architecture gate | PASS | A and A-dup PASS; nothing below conflicts with them. |
| Code organization | PASS | One writer, one read path, shared read types and formatters, pure parsers with fixture tests. No TODO, no commented-out code, no new dependency. |
| Security | PASS | Agent input is bounded and typed; the read is the existing admin-gated one; no secret handled. |
| Performance | PASS | One bounded aggregate read per machine per live read; the disks are looked up once when the supervisor is built; the reader holds a short `Mutex`. T ran the live-path speed tests inside the 207-test `gridops-api` bin run. |
| Visual regression | **FAIL** (one finding) | See above. No Playwright VR baselines exist in the repo; the before/after render against the base commit and the repo's own a11y suite (241 of 241) stand in. |
| Naming consistency | PASS | `io_*` in code, `_basis_points` and `_micros` suffixes as the neighbours, "I/O pressure" in the UI. |
| Test quality (`testing/test-quality.md` §7) | PASS, one gap | See below. |

### Test quality
I read the two `health_live` tests and the rest through T's table (tier and behavior per test). Each test names one behavior and sits at the cheapest sufficient tier: parsing and the window rule as unit tests, the wire, schema and read shape in `gridops-core` integration tests and the shared contract fixture, the real agent and API over HTTP, the zod and component rendering in vitest. The count is proportionate to a protocol, schema, agent, API and UI feature. The raise-and-clear test pins its boundary (exactly 500 is high, 499 clears) and fails for the right reason under T's mutation. I found no tautological, assertion-free, duplicate-signal or snapshot-everything test, so there is no "delete or merge" finding. The gap is an **add**: nothing renders the Machines page rows at a layout width, and jsdom cannot see truncation. That is how the defect passed T, and it is item 2 below.

## Scope check
F delivered the brief's four Fix bullets and the three Done-when items, plus the `SampleReadV1` widening A recommended and the lockstep items (fake, fixture, OpenAPI example, zod, oracle, docs, CHANGELOG). No over-delivery. Under-delivery: only the legibility of the Machines page rows on a desktop.

## Verdict

REWORK — the following must be addressed before commit:

1. **Make the new Machines page rows readable on a desktop.** `MeasurementGroup` in `src/routes/_app/fleet.machines.$hostId.tsx` renders "I/O pressure" and "Disk I/O" through `PropertyRow`, whose value cell is `sm:truncate` (one line, clipped). At 1024 px and wider the side panel is 296 px, leaving a 159 px value column, so at 1280 px "I/O pressure" shows "6.5% full · 8.01% some (5-" (242 px needed) and "Disk I/O" shows "sda 30% busy, 2 ms per I/" (386 px needed). The busiest disk (nvme0n1, 78 %) is not visible at all, and the row has no `title`. Fix: let these two values wrap (for example wrap the text in a span that sets `whitespace-normal`, inside the existing cell, as the phone layout already does) and pass the full text as the row's `title`. Re-render at 360, 768 and 1280 to confirm that both rows read in full. Optional and not required: list the busiest disk first in "Disk I/O", as the Fleet health line does, so that a long list loses the least important disk.
2. **Add the missing desktop check (test, same round).** The browser suite (`tests/a11y`) renders only at 360 and 390 px, where these rows wrap, so it could not see item 1. Add a check at 1280 px for the host page with a loaded measurement (the suite's `edit` hook can supply the I/O values) that no row of "Latest measurement" is cut off (`scrollWidth` within `clientWidth`), in a new spec under `tests/a11y/`. It must fail on today's code and pass after item 1.

The rest of the diff needs no change.

## Advisory notes
- The concern's text writes "5.00%", "78.00%" and "13.0 ms" (`percent_text` and a `{:.1}` format in `health_live.rs`), where the two screens write "5%", "78%" and "13 ms" (`formatBasisPoints`, `formatDiskIo`). One format would read better, when these are next touched.
- With eight disks (the most a sample may carry) the "Disk I/O" row is cut off at 768 px too (three of eight shown). After item 1 it wraps instead.
- The concern names a disk only when the newest sample has one. A host whose Docker data root is not a block device, or whose agent has just started, gets a concern without a disk. A ruled this and `fleet-agent.md` documents it.
- `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` is timing-sensitive (T's advisory); out of scope here.
- Rendered-check limits: the loaded state is injected into the recorded fixtures, not read from a live agent. The real-agent path is covered by `fleet_http io_pressure` (T), and the rendering by this audit.
