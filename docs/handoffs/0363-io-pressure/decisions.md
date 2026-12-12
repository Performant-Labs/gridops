# Decision journal: #363 Host I/O pressure and disk latency (A/B copy of gridops#352)

## Phase 3 Architecture (A, up-front plan review) - 2026-12-12T15:04:49+00:00
- **Decided:** PASS, with no block findings and 7 warn findings, 5 of them rulings (docs/handoffs/0363-io-pressure/handoff-A.md).
  - (1) Wire shape: `ObservedSample` gains `io_pressure` and `disks` (example names). Both carry `#[serde(default, skip_serializing_if)]`, so an older agent's sample, and with it the heartbeat replay digest, re-serializes byte-identical. Units are integers: PSI and util in hundredths of a percent (a new `BoundedInteger<0, 10_000>` alias), await in microseconds. The disk list is bounded and its device names are unique, checked in one per-sample check that both `validate_shape` call. The protocol version stays the same, and the server deploys first, following the #331 `cleans_by_placement` precedent.
  - (2) Agent: the PSI values join `Measurement`, which stays `Copy` and can be injected through `with_measurements`. The per-disk rates come from a stateful reader the `Supervisor` owns, not a `static`. Only building a sample advances it, and a minimum interval guards against the back-to-back reads of an inventory followed by a heartbeat. The parsers are pure functions. The devices are found from `SHARED_WORK_ROOT` and Docker's data root by `st_dev`. No new `RuntimeHelper` method or helper-socket message.
  - (3) Storage: migration `0061_` adds six nullable PSI `INTEGER` columns and `io_disks_json` to `host_samples`. No child table, retention unchanged, one writer (`insert_samples`), and the column-order test is updated.
  - (4) Read: one read path. `latest_measurement`, `measurement_from_row` and `sample_rows` feed `MeasurementReadV1` and `SampleReadV1`, which stay alike, and `HostLiveStats` takes its values from `latest_root_measurement`. The values show in both the Machines page "Latest measurement" and the fleet-health machine detail. No new slot.
  - (5) Concern: a live concern `io-pressure:<host>` in `collect_live`'s per-machine loop, keyed by host so the key stays stable, with the busiest disk named in `detail`. One bounded window read on `host_samples_host_time_idx`, where NULL never counts as high and the window must be covered. Its constants sit at the top of `health_live.rs`.
  - (6) Scope: no change to `pressure_from`, `pressure_state`, admission, the headroom score or the hourly rollup. Names are "I/O pressure", never a bare "pressure".
  - (7) The fleet-health lockstep (fake, fixture, OpenAPI example, zod, oracle, end-to-end field list and a seeded loaded machine), the design doc rewritten in place, and the deploy-order sentence in `fleet-agent.md` and in the PR body.
- **Assumed:**
  - With no `survey.md`, the brief's Fix bullets, the #331 precedent and `docs/design/fleet-health.md` serve as the Reuse map.
  - The brief's text is gridops#352 as the brief states. It was not compared against the live issue.
  - "The host view" means both views that show the latest root sample. The "Done when" names fleet health, and the Machines page shows the same sample.
  - The agent reports only the root domain's sample, which is the only producer of samples today: no other crate builds an `ObservedSample` outside tests.
- **Hedged:**
  - The minimum interval for the disk rates (about 5 s), the bound on the disk list (about 8) and the concern's `link` form are examples. F may choose others with a reason, and Phase 7 checks the shape, not the numbers.
  - A non-default Docker `data-root` is left as a documented limitation unless it can be read without widening the helper protocol. LVM, md and dm stacking was not analysed beyond "a partition reports its whole disk".
  - The thresholds, their severity and any hysteresis are spec choices (S). The brief gives measured data only for the loaded host (`full avg300` 6–7 %), so F should record the source of the healthy-host figures in the doc.
  - Whether `SampleReadV1` gets the fields is a small scope widening. It is recommended so the two read types stay alike, and the PR should say so either way.
- **Evidence:**
  - Read, core: `fleet/protocol/inventory.rs` (`ObservedSample`, `HandshakeRequest`, both `validate_shape`), `protocol/primitives.rs`, `protocol/query.rs` (`MeasurementReadV1`, `SampleReadV1`), `fleet/registry/inventory.rs` (`insert_samples`, `pressure_from`, the heartbeat replay digest), `registry/queries.rs` (`latest_measurement`, `measurement_from_row`, `sample_rows`), `fleet_health/mod.rs` (`HostLiveStats`), `disk.rs`, `retention.rs`, `fleet/work_folder.rs`.
  - Read, other crates: `gridops-host-agent` `probe.rs` and `supervisor.rs` (where samples are built and how often), and the `docker info` call in `docker.rs`; `gridops-api` `fleet/health_live.rs` (`collect_live`, the live concerns) and `fleet/health_e2e_tests.rs` (the live field list); `scripts/fleet-health-oracle.py` (live stats, disk concern).
  - Read, UI: `src/routes/_app/fleet.machines.$hostId.tsx` (`MeasurementGroup`), `src/features/fleet-health/machine-detail.tsx`, `types.ts`, `src/features/fleet/query-contracts.ts`, `fleet-ui.tsx` (`PressureBadge`).
  - Read, docs: `docs/design/fleet-health.md` (in full), `docs/fleet-agent.md` (the #331 "Older agents" bullet), `docs/releasing.md`, `docs/release-checklist-template.md`, and the #331 `handoff-A.md` and `decisions.md`.
  - Searched for: every `ObservedSample` constructor and `host_samples` reader and writer; `pressure` across code, UI and migrations; existing `/proc/pressure`, `diskstats` and `DockerRootDir` reads (none); the `host_samples` column-order test (`crates/gridops-core/tests/fleet_inventory.rs:66`).

## Phase 4 Tester (T, RED) - 2026-12-12
- **Decided:** RED is valid. The suite has 13 items: 15 new tests, the shared query fixture, the extended oracle end-to-end test and its oracle (docs/handoffs/0363-io-pressure/handoff-T-red.md).
  - Protocol, from JSON: (1) byte identity of an older agent's heartbeat, and the round trip; (2) the bounds (10 000, 8 disks, unique devices) in both requests.
  - Schema: (3) the seven columns and their CHECKs.
  - Read shape: (4) `tests/fixtures/fleet-query-contracts.json`, in Rust and zod alike.
  - Agent pure functions: (5 to 7) the PSI parser and the diskstats reader, including the minimum interval, the first reading, backwards counters and the clamp.
  - Live concern: (8) raise and clear, on `collect_live`; (9) NULL samples and short windows raise nothing.
  - Lockstep: (10) the oracle end-to-end test, with I/O fields and one loaded machine.
  - HTTP: (11) store, read on three routes, replay and admission pressure; (12) the real agent's PSI and the disk behind Docker.
  - UI: (13) the machine detail's I/O pressure line.
  - Contract choices 1 to 7 name what the brief and A left open. Among them: the wire and column names in `_basis_points` and `_micros`; read fields always present (`null` and `[]`); the concern's window rules and its position after `disk:`; the `probe::parse_io_pressure` and `DiskIoReader::{new, read}` seam; and `data-testid="live-io-pressure"`.
- **Assumed:**
  - The oracle is test code that T owns, as the end-to-end field list is. A's finding 7 listed it with F's lockstep items, so T took the oracle and the end-to-end test and left `fake`, `fixture.json`, OpenAPI and zod to F.
  - The concern's severity (warning), its `since` (null), its 2-minute coverage slack and its 500-basis-point threshold follow the brief's example. F may choose others from the measured data through O, and T then changes the oracle and the tests.
  - The recorded a11y fixtures are what the server will send for older-agent samples (`null` and `[]`).
- **Hedged:**
  - #12 depends on the host. It needs Linux with PSI, or Docker's root on a block device, and skips with a note otherwise. On the pipeline host both hold, and it expects `sda`.
  - The Machines page's `MeasurementGroup` rows have no unit test. U walks them.
  - The a11y Playwright suite was not run in this phase.
  - The disk list bound of 8 and the reader's minimum interval follow A's examples. The tests accept any minimum interval of more than 1 s and at most 10 s.
- **Evidence:**
  - Commands: `cargo fmt --check`; `cargo clippy --workspace --all-targets --keep-going` (the only error is `io_probe`'s unresolved imports); the core lib (453 passed); the targeted `cargo test` runs and `npx vitest run`, with the failures quoted in the handoff.
  - A stub copy in the stage temp dir, since removed, with the interface and no behaviour, showed a behavioural failure for #2, #5 to #8 and #10 to #12.
  - A minimal implementation on that copy passed #1 to #11, and matched the oracle at both moments.
  - Three mutations failed #1, #6 and #9.
  - A hand check of `/var/lib/docker`: dev 8:1, `sda1`, so the disk is `sda`.

## Phase 6 Feature Implementor (F) - 2026-12-12
- **Decided:** Implemented against T's RED suite with no test edits. All 15 new tests, the shared query fixture, and the oracle end-to-end test pass (docs/handoffs/0363-io-pressure/handoff-F.md).
  - Wire (ruling 1): `ObservedSample.io_pressure: Option<ObservedIoPressure>` and `io_disks: Vec<ObservedDiskIo>`. Both use `#[serde(default, skip_serializing_if)]`, so an older agent's heartbeat keeps its digest. The new `BasisPoints = BoundedInteger<0, 10_000>` alias holds the percentages. `MAX_SAMPLE_DISKS = 8`. One `ObservedSample::validate` (at most 8 disks, no device twice) is called by both `validate_shape`, with two new `InventoryPayloadError` variants. The protocol version is unchanged.
  - Agent (ruling 2): `Measurement.io_pressure` (Copy) is read in `measure()` on Linux. `parse_io_pressure` reads the kernel's two-decimal percentages exactly, without floats. `DiskIoReader` is owned by the `Supervisor` behind a `std::sync::Mutex`, not a static. Its minimum interval is 5 s, and only `Supervisor::root_sample` advances it. It finds devices for `/var/lib/docker` and `SHARED_WORK_ROOT` through `st_dev` and `/sys/dev/block`, a partition reports its disk, and they are resolved once when the supervisor is built. `with_disk_io` is the injection builder.
  - Storage (ruling 3): migration `0061` adds six CHECKed nullable INTEGER columns and `io_disks_json` (NULL, or a `json_valid` array). `insert_samples` is the only writer.
  - Read (ruling 4): `IoPressureReadV1` and `DiskIoReadV1` sit in `protocol::query`, and `MeasurementReadV1`, `SampleReadV1` and `HostLiveStats` all reuse them. `HostLiveStats` copies them from `latest_root_measurement`. Pressure is `null` unless all six columns are known, which matches the oracle.
  - Concern (ruling 5): `io-pressure:<host>`, a warning with `since: null`, pushed after `disk:`. One aggregate read over the window. The detail names the busiest disk by util (first of equals). The constants `IO_FULL_AVG300_HIGH = 500`, `IO_WINDOW_MILLIS = 15 min` and `IO_COVER_SLACK_MILLIS = 2 min` are the oracle's.
  - UI: `data-testid="live-io-pressure"` in the Now section, and "I/O pressure" / "Disk I/O" rows in the Machines page's Latest measurement. They share the `formatBasisPoints`, `busiestDisk` and `formatDiskIo` helpers in `fleet-ui.tsx`.
  - Lockstep (finding 7): the fake gets calm I/O readings (none over 5 %, so no fake concern). `fixture.json` was regenerated, and the OpenAPI example was patched in place to equal it. zod reuses one `fleetIoPressureSchema` and `fleetDiskIoSchema`. The design doc's Live table gets a row and the live-half paragraph, and `fleet-agent.md` gets an "I/O pressure" section. CHANGELOG Unreleased gets an Upgrading entry (server first, migration 0061) and an Added entry.
- **Assumed:**
  - The scope cap does not apply. This is one vertical feature that A reviewed and T tested as one unit, not a polish batch, and a split would leave interlocked RED tests half green.
  - The healthy-host threshold figure is this pipeline host: `full avg300` 0.07 % now, and 0.13 % averaged over 19 days of uptime at a load average around 30. It is the only healthy host measured.
  - A sample with I/O pressure but no disks stores `io_disks_json` NULL, which reads as `[]`.
- **Hedged:**
  - Await counts reads and writes only (T's contract), not discards or flushes.
  - A non-default Docker `data-root`, and filesystems not on a block device (btrfs, overlay, tmpfs), report no disk. This is documented. LVM and dm devices report as `dm-N`.
  - Device lookup runs once, when the supervisor is built. A workspace folder created later is picked up only on restart.
- **Evidence:**
  - Commands, all under the build env and the process guard: `cargo fmt --check`; `cargo clippy --workspace --all-targets -D warnings` (the only error is in T's `io_probe.rs:42`, `clippy::format_collect`); the targeted `cargo test` runs (all pass); the full `cargo test --workspace`; `npm run lint`; `vite build` then `tsc --noEmit`; `npx vitest run` (767 passed).
  - Measured `/proc/pressure/io` and `/proc/diskstats` on the pipeline host.
  - The full `cargo test --workspace` run: 1633 passed and 3 failed.
    - Two failures are T's `fleet_schema` upgrade guards, which need 0061's columns listed. The fix is test-only; it is given in handoff-F and was verified 17/17 in a scratch copy, since removed.
    - The third is a "database is locked" flake under load. It passes on rerun.

## T (Phase 7, GREEN)

- **Decided:**
  - Repaired the two tests F flagged. `fleet_schema.rs` now lists migration 0061's seven `host_samples` columns in the three upgrade-guard tables. `io_probe.rs:42` uses `concat` instead of `format!` in `collect`.
  - Did not start further test runs while the machine sentinel read YELLOW.
- **Assumed:**
  - F's scratch result (17 of 17 `fleet_schema` tests) carries over to the repaired file, since the edit has the same shape. This is not verified.
- **Hedged:**
  - GREEN is not confirmed by T. The workspace run hit the 10-minute background limit twice, and the sentinel then stayed YELLOW (swap 53 to 54 %, load 0.1) for more than two hours.
- **Evidence:**
  - `cargo fmt --all -- --check` is clean. `cargo clippy --workspace --all-targets --locked -- -D warnings` finished clean after the repairs.
  - I compared every `evidence.md` excerpt with the source, and all match.

## Phase 6 Feature Implementor (F), rework round 2 - 2026-12-12
- **Decided:** No production change. T-green's only finding says that no production-code change is needed; the open item is T's GREEN re-run. F reports `done: false, testOnly: true` so that the round goes back to T, and does not report `done` on an unchanged diff.
- **Assumed:** T's six per-package commands in handoff-T-green.md "Blocking issues" are the right way to confirm GREEN, because the full workspace run takes longer than the 10-minute background limit.
- **Hedged:** F did not re-run Tier 1 this round, because the sentinel read YELLOW (19:20 UTC). The round-1 results stand only because the production diff has not changed since 6c1608c.
- **Evidence:** `git diff --stat 6c1608c..HEAD` touches only `crates/gridops-core/tests/fleet_schema.rs`, `crates/gridops-host-agent/tests/io_probe.rs`, `decisions.md` and `handoff-T-green.md`. The machine sentinel's state read `YELLOW` (since 17:00:02 UTC).

## T (Phase 7, GREEN, round 2) - 2026-12-12
- **Decided:**
  - Returned PASS. All six per-package commands pass, as do fmt, clippy, lint, tsc and vitest (767). The earlier `fleet_schema` repair is now verified (17 of 17).
  - Treated one workspace-run failure, `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading`, as a load flake and not as a blocker.
- **Assumed:** The flake is not caused by this change. It uses a fake source and a fixed 200 ms sleep, and `health.rs` is not in the diff. This is backed by 5 of 5 isolated passes, one pass in the 207-test bin run, and a 50-test `fleet::health` group pass.
- **Hedged:** I did not run the Playwright a11y suite (Tier 3). The Machines page I/O rows have no unit test, so U has to walk them.
- **Evidence:** Mutation check: `IO_FULL_AVG300_HIGH` 500 to 501 makes the raise-and-clear test fail with "one io-pressure concern, on host-i: []". The file was restored with `git checkout`, and the tree is clean.

## Phase 10 Spec Auditor (S) - 2026-12-12
- **Decided:** REWORK (production), on one finding: the new "I/O pressure" and "Disk I/O" rows of the Machines page's "Latest measurement" are cut off at 1280 px (`PropertyRow` truncates its value to one line in a 159 px column, with no `title`), so the busiest disk is not visible (docs/handoffs/0363-io-pressure/handoff-S.md). A second item asks T for a 1280 px browser check, since the repo's browser suite renders only at 360 and 390 px. Everything else passed: spec compliance for all four Fix bullets and the three Done-when items, the Fleet health line and concern card at all three widths, and 0 differing pixels with the new rows removed (six page and width pairs).
- **Assumed:**
  - The recorded a11y fixtures plus an injected loaded reading (the brief's figures) stand in for a live loaded agent. The real-agent path is T's `fleet_http io_pressure`.
  - The base commit b1972f3, built the same way, is the reference, because there is no wireframe for this story.
  - Not returning CANNOT-AUDIT for the missing Chrome MCP tools and ImageMagick is acceptable, as in the earlier UI audits (#141, #145, #159, #169, #172, #241). The operator may overrule it.
- **Hedged:**
  - The pixel counts are my own exact-difference counter and row alignment, not ImageMagick `compare`. The whole-page delta on the long Fleet health page (5.8 to 8.9 %) is driven by the inserted line pushing content down, so I judged it on the aligned result and on the new-rows-removed control (0 px).
  - Chromium revision 1248 was used, where Playwright 1.65.1 wants 1255.
  - I read two of the `health_live` tests directly and the rest through T's table.
- **Evidence:**
  - Renders at 360, 768 and 1280 px of the base and head builds, six states each, with measurements of the new elements (`scrollWidth` against `clientWidth`, `title`, overflow); axe on both builds; `npm run test:a11y` on a scratch copy of the head, 241 of 241 passed.
  - Source read: the `health_live.rs`, `probe.rs`, `supervisor.rs`, protocol and UI diffs, the migration and the docs. The host's `/proc/pressure/io` and uptime re-checked the documented healthy figure (0.128 %).
  - Report and images: docs/handoffs/0363-io-pressure/phase-10-io-pressure-report.html and docs/handoffs/0363-io-pressure/screenshots/cycle-1/.

## Phase 6 Feature Implementor (F), rework round 3 (S REWORK) - 2026-12-12
- **Decided:** The Machines page's "I/O pressure" and "Disk I/O" values are now rendered in a `whitespace-normal` span inside the existing `PropertyRow` cell, and each row passes its full text as `title`. `PropertyRow` itself (shared, `src/components/page.tsx`) is not changed. The other rows keep their one-line truncation. The disks stay in the agent's order: once they wrap, all of them read in full, so S's optional "busiest first" reorder is not needed.
- **Assumed:** Wrapping at every width (not only at `lg`) is right. At 360 px the cell already wrapped through `[overflow-wrap:anywhere]`, and at 768 px eight disks were also cut off (S advisory). One rule covers all three.
- **Hedged:** The suite's pinned Chromium (1255) is not installed on this host, so the render check and the repo's browser suite ran with the cached 1248 through a scratch config. The 1280 px test that S asks for (item 2) is T's to write; F writes no tests.
- **Evidence:** A scratch Playwright check (removed afterwards) loaded host-i with the brief's loaded figures through the suite's `edit` hook. On the old code at 1280 px it failed: "I/O pressure" had a scrollWidth of 248 against a clientWidth of 159, and "Disk I/O" had 390 against 159. With the fix it passed for every "Latest measurement" row at 360, 768 and 1280 px, with both 2 and 8 disks. The repo browser suite passed 241 of 241. Lint, build with tsc, and vitest (767) are clean.

## Phase 7 Tester (T), GREEN round 3 (S REWORK) - 2026-12-12
- **Decided:** Wrote S's item 2 as a new browser spec, `tests/a11y/machine-io-rows.spec.ts`, with three cases (1280 px two disks, 1280 px eight disks, 768 px eight disks). Each checks that every "Latest measurement" row has `scrollWidth <= clientWidth` and that the two I/O rows carry their text as `title`. Returned PASS: F's one-file production change needs no further change.
- **Assumed:** Three cases are enough: the usual host, the 8-disk limit, and a width other than the 296 px side panel. A separate dark-theme or 360 px case would duplicate `mobile.spec.ts`.
- **Hedged:** Browser runs used the cached Chromium 1248 through a scratch config in the stage temp dir (the pinned 1255 is not installed). Rust was not re-run: the diff since the last T-green touches only one TSX file.
- **Evidence:** Against the pre-fix component built into a scratch dist: 3 of 3 FAIL (`I/O pressure: needs 242px of 159px`, `Disk I/O: needs 386px of 159px`, 1707 px with eight disks). On F's code: 3 of 3 pass; full `tests/a11y` 244 of 244; vitest 767; lint and build clean.

## T (Phase 7, round 4, test-only rework)
- **Decided:** deleted the "a desktop with eight disks" case from `tests/a11y/machine-io-rows.spec.ts` (S: duplicate signal of the 1280 px two-disk case and the 768 px eight-disk case); kept the other two.
- **Assumed:** S's six-regression finding holds; I did not repeat the mutation matrix, only checked the two kept cases still fail on the pre-fix component.
- **Hedged:** none.
- **Evidence:** head 2 of 2 and full browser suite 243 of 243 pass; pre-fix `6c1608c` 2 of 2 fail with "needs 242px of 159px", "needs 386px of 159px", "needs 1707px of 632px".

## A (Phase 7, anti-duplication, round 3)
- **Decided:** PASS. The only non-handoff change since the round 2 PASS is T's removal of a duplicate case in tests/a11y/machine-io-rows.spec.ts; no production file changed.
- **Assumed:** The rulings of handoff-A.md still stand the map (no survey.md).
- **Hedged:** none.
- **Evidence:** git diff --name-only 6907c79..HEAD outside docs/handoffs lists that one spec; its diff only removes a case and edits a comment.

## Phase 10 Spec Auditor (S), cycle 3 - 2026-12-12
- **Decided:** PASS. The only change since my cycle 2 verdict is T's removal of the duplicate case "a desktop with eight disks" from `tests/a11y/machine-io-rows.spec.ts` (plus a comment); the production tree is byte-identical to the one I rendered and audited in cycle 2, so no new capture was taken and the cycle 2 and cycle 1 renders stand. The HTML report's banner and recommendations were updated to PASS.
- **Assumed:** Not returning CANNOT-AUDIT for the missing Chrome MCP tools and ImageMagick stays acceptable, as in cycles 1 and 2 and the earlier UI audits; the operator may overrule it. Re-capturing unchanged code would add no information.
- **Hedged:** The Chromium revision is the cached 1248, where Playwright 1.65.1 wants 1255. The loaded state is injected into the recorded fixtures, not read from a live agent.
- **Evidence:** `git diff 74c456c..HEAD` over `src`, `crates`, `migrations`, `docs/design`, `docs/openapi`, `docs/fleet-agent.md`, `CHANGELOG.md` is empty. Built from `git archive HEAD` in a scratch copy, the spec passes 2 of 2 on the head; with the component from 6c1608c it fails 2 of 2 ("I/O pressure: needs 248px of 159px", "Disk I/O: needs 390px of 159px" at 1280, "Disk I/O: needs 1723px of 632px" at 768). The scratch copy and script were removed.
