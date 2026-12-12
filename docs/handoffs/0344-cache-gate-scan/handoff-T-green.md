# Handoff-T-green: Phase 7 - #344 (a) GridOps daily cache-gate scan and its docs

**Date:** 2026-12-12
**Branch:** feat/344-cache-gate-scan
**Issue:** #344 (part (a); the PR says "Part of #344")
**Handoff-F reviewed:** docs/handoffs/0344-cache-gate-scan/handoff-F.md
**Handoff-T-red:** docs/handoffs/0344-cache-gate-scan/handoff-T-red.md

## GREEN confirmation
- `cargo test --workspace --locked --no-fail-fast`: every target ok. Core lib 453 passed, reconciler bin 190 (183 existing + 7 new), api bin 197 (the new `health_live_cache_gate_tests` included), core `cache_gate` 9, api `fleet_http` 175, and the rest.
- F's one lib failure was the table count; repaired below. F's `fleet_http` release-preflight failure did not recur (load flake).
- Spot-checks that tests fail when behavior is removed:
  - `GitHubAnswer::rate_limited` forced false: `a_rate_limit_stops_the_pass_and_is_could_not_scan` FAILED.
  - CG3 through a step's `if` disabled: the whole suite passed (a hole; see below), and after the fix `a_gate_in_a_steps_if_needs_a_detect_step_before_it` FAILED.
  - Both mutations reverted; `git status` shows only the two test files changed.

## Test repairs made in this phase (test-only; no production code touched)
- `crates/gridops-core/src/db.rs`: `fresh_database_applies_every_migration` now expects 83 tables (migration 0060 adds two, as the amended brief requires) and asserts `cache_gate_scans` and `cache_gate_findings` exist.
- `crates/gridops-core/tests/cache_gate.rs`: new `a_gate_in_a_steps_if_needs_a_detect_step_before_it`. `rules.md` CG3 says the gate counts "in any input or its `if`", but the vendored fixtures only reach CG3 through an input. The test pins the `if` path, and that an earlier detect step clears it. It passes against F's code.

## Tier 1 results
- `cargo fmt --all -- --check`: PASS.
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`: PASS (re-run on core after my test edit: PASS).
- Build/compile, existing tests: PASS (full workspace run above).
- Server start / API smoke: covered by the api bin and `fleet_http` suites; no separate server was started (headless, in-process tests).

## Tier 2 results
- **Coverage per criterion:** PASS. Fixture conformance, message format, pin, parse error, three concern mappings, docs presence (core); scan rows, clearing, `first_seen_at`, could-not-scan (404, refused mint, rate limit), parse error row, 30-day set pruning, scan off with one log line (reconciler); live concerns read and mapped (api).
- **Test quality:** PASS. Each test names one behavior and sits at unit or in-process integration with the stand-in GitHub; no duplicates found. The suite is proportionate (17 new tests for a checker, a worker and a mapping).
- **Type safety:** PASS. No `any`-style escapes; clippy clean.
- **Error handling:** PASS. Parse errors, 404, refused mint, 403 and rate limit each have a test; oversized and alias-bomb input are bounded (F's probe).
- **Data integrity:** PASS. Per-repository transaction, FK cascade, CHECK tying `reason` and `unscanned_since` to `outcome`, unique finding identity index.
- **Migration safety:** PASS. 0060 only adds two tables with cascade FKs; nothing existing is altered.
- **Security:** PASS. No new settings or key; the token is minted per repository, scoped to contents read; `GitHubAnswer`'s `Debug` omits the body. Public-repo naming rule: no host, tailnet or runner names seen in the diff.
- **Evidence appendix:** `evidence.md` lists the unchanged-code facts the tests rely on (FK and WAL, `retry_when_busy`, the sync filter, the runner/placement join, indexes). No gap found.
- **Playwright:** N/A (the project has no Playwright surface touched).
- **F's results cross-checked:** reproduced (core 8, reconciler 7, api 1, clippy, fmt); the one discrepancy is the db count F flagged, now fixed.

## Acceptance criteria status
1. Checker module (pure, real YAML parser, parse-error result): PASS (`every_fixture_case...`, `each_finding_renders...`, `an_unparsable_file...`, the new CG3 test).
2. Daily scan (30-day set, contents API, rate-limit stop): PASS (reconciler scan tests). The schedule, jitter and per-repository timeout are not driven by a test (structural; stated in T-red and F's known issues).
3. Fleet-health concern (rows, mapping, clearing, could-not-scan): PASS (core mapping tests, reconciler tests, api `the_live_concerns_are_the_latest_cache_gate_scan_mapped`).
4. Credential (amended: reuse the GridOps App, off with one log line when absent): PASS (`with_no_github_app_credential_the_scan_is_off_with_one_log_line`).
5. Docs (`docs/fleet-agent.md`, `docs/design/fleet-health.md`): PASS (`the_cache_gate_and_its_concerns_are_documented`).
6. Pin of the vendored rule set: PASS (`the_vendored_rule_set_matches_its_pin`); `testdata/cache-gate` untouched by F.

## Blocking issues
None.

## Advisory notes
- For O: the "Production settings" line in the PR body is "none new", plus the operator check that each production GridOps App installation has accepted the Contents permission.
- For O and playbook (part (b)): `rules.md` leaves CG1's `<cache>` slot open for steps with no `cache` input; F renders setup-go's default as `true` and keeps `<cache>` for `actions/cache`. Part (b) must match.
- A's warnings 5 (concern order) and 6 (old rows while the scan is off) stay product choices.
- U: no UI surface of its own; the concerns appear in the existing Areas of concern list through the existing `Concern` shape, so U is N/A unless O wants a live look at that list.
