# Handoff-T-green: Phase 7 (round 4, after S test-only REWORK) - Host I/O pressure and disk latency (#363, copy of gridops#352)

**Date:** 2026-12-12
**Branch:** ab/352-in-session
**Issue:** #363
**Handoff-F reviewed:** docs/handoffs/0363-io-pressure/handoff-F.md (rework round 3)
**Handoff-T-red:** docs/handoffs/0363-io-pressure/handoff-T-red.md

## Round 4: test-only rework (S cycle 2 finding, test quality)

S found `tests/a11y/machine-io-rows.spec.ts` case "a desktop with eight disks" (1280 px) a duplicate-signal sibling: whenever it failed under six deliberate regressions, "a desktop with two disks" (1280) or "a tablet with eight disks" (768) failed too, and it runs the same branch at the same width as the two-disk case with a larger data value.

**Changed (test only):** deleted that one `CASES` entry and adjusted the header comment (the eight-disk limit is now named as the tablet case). `tests/a11y/README.md` is unchanged (it already says "1280 and 768 px"). No production code changed.

**Verified (build env and process guard, cached Chromium 1248):**
- Head: `machine-io-rows.spec.ts` 2 of 2 PASS. The whole browser suite 243 of 243 PASS (was 244; one fewer case).
- Pre-fix component (`6c1608c` built into a scratch copy outside the worktree): 2 of 2 FAIL for the right reason: `I/O pressure: needs 242px of 159px`, `Disk I/O: needs 386px of 159px` (1280, two disks), `Disk I/O: needs 1707px of 632px` (768, eight disks).
- eslint `--max-warnings=0` on the spec and `tsc --noEmit` clean. Rust and vitest not re-run: no file they cover changed this round.

The "three cases" count in the Tier 2 test-quality line below is now two.

---

## Status: GREEN, no blocking issue

F's one production change this round (`src/routes/_app/fleet.machines.$hostId.tsx`, `MeasurementGroup`: the two I/O values wrap in a `whitespace-normal` span and carry the full text as `title`) fixes S's item 1. S's item 2 was a test for T to write; it is written and verified in both directions. F needs to change nothing.

## Test authored (S item 2)

New: `tests/a11y/machine-io-rows.spec.ts` (and a line for it in `tests/a11y/README.md`). It renders the machine page for host-i with a loaded measurement (the brief's figures: full avg300 6.5 %, some avg300 8.01 %, disks sda 30 % / 2 ms and nvme0n1 78 % / 13 ms; made up through the suite's `edit` hook) and checks, for every row of "Latest measurement":

- the I/O rows show the values (the text names "6.5% full" and "nvme0n1 78% busy, 13 ms per I/O", one entry per disk);
- no value cell is cut off (`scrollWidth <= clientWidth`);
- the two I/O rows carry their full text as `title`.

Three cases: 1280 px with two disks, 1280 px with eight disks (the most a sample may carry), 768 px with eight disks (S advisory). It is a browser test because jsdom cannot see a clipped line and `mobile.spec.ts` renders only phone widths, where the cell already wraps.

**Fails for the right reason on the old code.** I built the pre-fix component (`6c1608c`) into a scratch dist and ran the new spec against it: 3 of 3 FAIL on the assertion, `I/O pressure: needs 242px of 159px`, `Disk I/O: needs 386px of 159px` (1280, two disks), `Disk I/O: needs 1707px of 159px` (1280, eight disks), `Disk I/O: needs 1707px of 632px` (768, eight disks). The production file was restored afterwards (`git diff` empty).
**Passes on F's code:** 3 of 3.

## Tier 1 results

All under the build env and the process guard, sentinel GREEN.

| Check | Result |
|---|---|
| `npm run lint` (`--max-warnings=0`) | PASS |
| `npm run build` (`vite build` and `tsc --noEmit`) | PASS |
| `npx vitest run` | PASS: 75 files, 767 tests (same as F) |
| Browser suite, all of `tests/a11y` through a scratch config that only swaps in the cached Chromium 1248 (the pinned 1255 is not installed here) | PASS: 244 of 244 (F's 241 plus the 3 new) |
| Rust | Not re-run. `git diff 86896e1 HEAD -- crates src tests scripts docs/design docs/openapi` shows only the one TSX file; the Rust results of the previous T-green round (all packages GREEN) still describe it. |

The F-reported commands were re-run and agree with F (lint 0, build 0, vitest 767; browser suite 241 plus my 3).

## Tier 2 results

- **Test quality:** PASS. The new spec names one behavior (the rows read in full where the column is narrow), fails alone on the old code for the right reason, sits at the cheapest tier that can see layout, and is not a duplicate of `mobile.spec.ts` (different widths and a different check). Three cases is proportionate: two disks (the usual case), eight (the limit), and a width other than the 296 px panel.
- **Behavior not implementation:** PASS. It asserts rendered width and text, not class names.
- **Type safety:** PASS (`tsc`, eslint clean on the new file; no `any`).
- **Evidence appendix:** PASS. The three entries F added (`page.tsx:256`, `page.tsx:272`, `runner-pools.$poolId.index.tsx:123`) match the source. The new test relies on nothing else outside the diff.
- **Security / data integrity / migration / API contract:** unchanged since the previous T-green (PASS); this round touches rendering only.

## Acceptance criteria status

| Criterion | Backing test | Status |
|---|---|---|
| A loaded host shows its I/O pressure in fleet health and the host view | `fleet_http io_pressure`, `tests/fleet-health-363-io-pressure.test.ts`, `tests/a11y/machine-io-rows.spec.ts` | PASS |
| A test raises and clears the concern | `health_live::tests::io_pressure_held_high_for_fifteen_minutes_raises_a_concern_and_a_calm_sample_clears_it` | PASS (previous round) |
| Server-first deploy order | `fleet_io_pressure`, CHANGELOG and `docs/fleet-agent.md` | PASS (previous round) |
| S REWORK 1: Machines page rows readable on a desktop | `machine-io-rows.spec.ts` (3 cases) | PASS |
| S REWORK 2: a desktop test that fails on the old code | `machine-io-rows.spec.ts` | PASS (RED on `6c1608c`, GREEN now) |

## Blocking issues

None.

## Advisory notes

- The pinned Chromium (1255) is not installed on this host; every browser run here and in F's and S's rounds used the cached 1248.
- S's advisory on the concern text format ("5.00%" and "13.0 ms" against "5%" and "13 ms" on screen) is still open and non-blocking.
- `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` remains timing-sensitive (previous advisory).

## Files changed by T this round

- tests/a11y/machine-io-rows.spec.ts (new)
- tests/a11y/README.md
