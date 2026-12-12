# Handoff-S: Phase 8 - #344 (a) GridOps daily cache-gate scan and its docs

**Date:** 2026-12-12
**Branch:** feat/344-cache-gate-scan (head 95dd298)
**Issue:** #344 (part (a); the PR says "Part of #344", not "Closes")
**Brief:** docs/handoffs/0344-cache-gate-scan/brief.md (with the "Amendment after A's plan review")
**Handoff-T reviewed:** handoff-T-red.md, handoff-T-green.md
**Handoff-A reviewed:** handoff-A.md (round 2, PASS), handoff-A-dup.md (PASS)
**Handoff-F reviewed:** handoff-F.md
**Operator-facing report:** N/A (no visual surface)

## A precondition
Confirmed: A returned PASS on the plan (round 2) and PASS on the anti-duplication gate. No BLOCK.

## T precondition
Confirmed: T-green reports "Blocking issues: None". I reproduced the GREEN run (below).

## Visual preconditions and visual diff
N/A. This change has no rendered surface: a Rust checker, a reconciler worker, a migration, an API read and docs. The concerns appear in the existing Areas of concern list through the existing `Concern` wire shape (`ConcernSubject::Fleet`, `link: null`). The browser and visual-diff preconditions do not apply, so no HTML report was written.

## Preview / spec sanity check
No defect found in the source of truth. `testdata/cache-gate/` is untouched since the vendoring commit (`git diff a8103bd..HEAD -- testdata` is empty) and its pin test passes. One open question stays with O and playbook, not with this change: `rules.md` leaves CG1's `<cache>` slot open for steps with no `cache` input. F's reading (the step's own value, setup-go's default `true`, the literal `<cache>` for `actions/cache`) is documented in `decisions.md`. Part (b) must render it the same way. Not an ADVISORY-HOLD: F's choice is reasonable, and the conformance tests pin only what `rules.md` fixes.

## What I ran myself
All under the run's build-env prefix; the worktree was clean before and after.

| Check | Result |
|---|---|
| `cargo test -p gridops-core --test cache_gate --locked` | 9 passed |
| `cargo test -p gridops-reconciler --bin gridops-reconciler --locked cache_gate` | 7 passed |
| `cargo test -p gridops-api --bin gridops-api --locked health_live` | 25 passed, 1 ignored (as before) |
| `cargo test -p gridops-core --lib fresh_database_applies_every_migration` | passed (83 tables, both new ones asserted) |
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | clean |
| Mutation, core: size guard removed and alias-expansion guard disabled | **all 9 core tests still pass** (see finding 1) |
| Mutation, reconciler: `record_unscanned` also deletes the repository's findings | **all 7 scan tests still pass** (see finding 2) |

Both mutations were reverted with `git checkout`; `git status` is clean.

## Spec compliance

| # | Requirement | Compliant | Notes |
|---|---|---|---|
| R1 | Pure core checker, `rules.md` exactly, real YAML parser, distinct parse-error result | YES | `gridops_core::cache_gate::check`, `yaml-rust2` 0.13.2 (default features off) in `[workspace.dependencies]`. I read the code against CG1-CG3 and the Terms (scanned files, detect step, gate normalization, step index, action match and `vN` / unknown-ref rule). All 17 fixture cases give exactly `expected.json`; messages are `rules.md`'s templates. A parse error is one `ParseError` per file and the other files are still checked. Decision recorded in `decisions.md`. |
| R2 | Daily jittered scan; 30-day set from the existing runner/placement tables; contents API; rate-limit friendly | YES | Own spawned worker, `settings.cacheGateScanNextAt`, now + 24 h + 0-2 h, next time written before the scan starts. Set = jobs completed in 30 days whose runner has a `runners` row with a `workload_placements` row (speed.rs's join), under the sync's filter. Sequential, 120 s per repository, 200 listings / 300 files caps (past them: could not scan), stops on 429 or 403 with remaining 0 / `retry-after`. The schedule, jitter, timeout and caps are not driven by a test (structural; T-red said so). |
| R3 | Concern per finding, clears when fixed, "could not scan" for an unreadable repository | YES | Keys, severities, `ConcernSubject::Fleet`, `link: None`, title and detail as the amendment (d) says; `since` = `first_seen_at`. A fixed finding's row is gone; 404, refused mint, plain 403, rate limit and timeout each give a could-not-scan row, never a pass. |
| R4 (amended) | Reuse the GridOps App; no new settings; off with one log line when no credential; mint refused = could not scan | YES | `app_credentials` extracted from `installation_token` (runtime secret, then `Config`) and shared with the scan. `try_scoped_installation_token` mints with `{"contents":"read"}`; `scoped_installation_token` delegates and keeps its answer and error text (I compared with `send`'s). No token, key or JWT is logged or stored (T's test checks the stored rows and the TRACE log; `GitHubAnswer`'s `Debug` omits the body). No new settings. |
| R5 | Docs: extend the existing section | YES | `docs/fleet-agent.md` "Skipping a workflow's own dependency cache" extended in place: why, the one-step gate, CG1-CG3 with the playbook `rules.md` link, how the scan reports, how to turn it on (no settings; the Contents permission check). `docs/design/fleet-health.md` Live table has the three new rows. |
| R6 | Everything else unchanged | YES | Shared-code edits are the planned refactor-to-extend: `installation_token`, `scoped_installation_token`, `collect_live` (one added call), plus `db.rs`'s table count (T's test repair for 0060). No other behaviour changed. |
| Amend (a) | Migration 0060: latest scan per repository, findings, replaced in one transaction, 30-day prune, FK cascade | YES | Matches A's warnings 1-3 (`message`, `first_seen_at`, `unscanned_since`, parse-error rows), plus a CHECK tying `reason` / `unscanned_since` to the outcome and a unique identity index. Next free number (0060). |
| Amend (b)-(d) | Pure core mapping; `collect_live` reads the table; keys, severity, `since`; design-doc rows | YES | The API reads both tables in two small statements (the brief said "one bounded read"; see advisory 3). |
| Public repo | No host, tailnet, runner or link names | YES | Grepped the non-handoff diff: only the playbook `rules.md` link the brief asked for. |
| Tests | Fixture conformance, message format, pin, parse error, scan, settings, existing tests green | YES, with findings 1 and 2 | All named tests exist and pass. |

## Quality audit

| Area | Result | Notes |
|---|---|---|
| API consistency | N/A | No new endpoint; no wire change. |
| Error handling | PASS | 404, 403, refused mint, rate limit (primary and secondary), timeout, invalid listing / file and `encoding: none` are each a stored reason, not a crash and not a pass. |
| UI/UX match to spec | N/A | Existing list only. |
| Accessibility | N/A | |
| Architecture gate | PASS | A round 2 and A-dup both PASS. No quality finding conflicts with A. |
| Code organization | PASS | Checker and mapping are pure in core; worker and writes in the reconciler; the API only reads. No dead code, TODOs or commented-out code seen in the new files. |
| Security | PASS | Untrusted YAML from any repository on GridOps is bounded (1 MiB, 100,000 alias-expanded nodes; flow nesting by the scanner). Tokens are per repository, contents read only, and never logged or stored. The guards themselves are **untested** (finding 1). |
| Performance | PASS | The API read is over tables of one row per recent repository plus its findings. The 30-day read is on `workflow_jobs_completed_idx`. Per-repository and per-pass bounds exist. |
| Visual regression | N/A | |
| Naming consistency | PASS | `cache-gate` / `CG1-3` match `rules.md`; keys match the amendment. |
| Test quality (`testing/test-quality.md` §7) | **FAIL (2 missing tests)** | See below. |

### Test-quality audit (rubric §7)

- **Per test.** The 18 new tests each name one behaviour, fail for the right reason (T's RED evidence and 20 prototype mutations; I added two spot-checks), sit at the cheapest sufficient tier (pure functions as unit tests, the scan at one integration tier with a stand-in GitHub and a real SQLite, `collect_live` where its contract tests are), and assert effects (rows, concerns, requests recorded) not call counts. No test to delete or merge. `the_cache_gate_and_its_concerns_are_documented` is a string-presence check; it follows the #323 / #327 precedent and pins a brief requirement, so I keep it.
- **Suite proportionality.** 18 tests for a new checker, worker, migration and mapping on a feature story is proportionate.
- **Smells.** None of §6 present.
- **Gap.** Two behaviours that F added or decided are not pinned by any test; a regression in either passes the suite (mutation-verified above). Findings 1 and 2.

## Findings

| # | Severity | Where | Finding | Required change |
|---|---|---|---|---|
| 1 | **rework (test-only)** | `crates/gridops-core/src/cache_gate.rs` `parse` (size guard at line 215, alias guard at line 224) vs `crates/gridops-core/tests/cache_gate.rs` | **The untrusted-input guards have no test.** The scan parses files from any repository running on GridOps inside the reconciler. F added two guards for that (a file over `MAX_FILE_BYTES` is a parse error; aliases expanding past 100,000 nodes are a parse error, against a "billion laughs" file), and T-green accepted them on the strength of F's scratch probe, which was deleted. With both guards removed, all 9 core tests pass. | Add two core tests, no production change. (a) A workflow of `MAX_FILE_BYTES + 1` bytes gives one `ParseError` for that file, and a legitimate sibling file is still checked. (b) A nested-alias file (say nine levels of anchors, each a list of the previous one's alias ten times) gives one `ParseError` for that file and returns without expanding it; a workflow that uses a small anchor and alias legitimately is still checked and not refused. Keep them as two tests, one behaviour each. |
| 2 | **rework (test-only)** | `crates/gridops-reconciler/src/cache_gate_scan.rs` `record_unscanned` (doc comment at line 326) vs `cache_gate_scan_tests.rs` | **"Could not scan keeps the last findings, and their first sightings" is untested.** F recorded it as a design decision (a rate-limited or unreadable day is not a fix, and wiping the rows would reset `since`; it follows the amendment's "`since`: the first sighting, kept across scans while the finding persists"). Making `record_unscanned` also delete the findings passes all 7 scan tests. | Add one scan test, no production change: scan a repository with a finding (`first_seen_at` = t1); make it unreadable and scan again; assert the finding row survives with `first_seen_at` = t1 and both the `cache-gate:` and the `cache-gate-unscanned:` concerns are present; make it readable and still bad and scan a third time; assert `first_seen_at` is still t1. If O would rather an unreadable day clear the findings, say so in the PR and change the behaviour and this test together instead. |

No production change is required by either finding. The production code met the spec on every point above.

## Scope check
F delivered the amended brief's scope and nothing more: core module and mapping, the two `GitHubClient` status-aware methods, the reconciler worker and `app_credentials`, migration 0060, the one `collect_live` call, and the docs. The new `rand` dependency in the reconciler (already in the workspace) is for the jitter. The scope cap was exceeded as written (several crates); A passed it as one vertical slice and T's suite pins every layer, so I do not call it over-delivery.

## Verdict

REWORK (test-only; no production change is required):

1. Add the two untrusted-input guard tests (finding 1) to `crates/gridops-core/tests/cache_gate.rs`.
2. Add the unreadable-keeps-findings test (finding 2) to `crates/gridops-reconciler/src/cache_gate_scan_tests.rs`.

After T adds them and shows each fails when its guard is removed (the two mutations in "What I ran myself"), the change is ready for O.

## Advisory notes (non-blocking)

1. **A rate-limit stop leaves the repositories not yet started without a row**, and the next day starts again at the first repository (`ORDER BY repo.id`). If a limit hit at the same point each day, the tail would never be scanned and would show no "could not scan" either. It is what the brief and T's contract say ("stop on a rate-limit response and resume next day"), and unlikely at this scale. A cheap follow-up: order the pass by oldest `scanned_at` first (repositories with no row first), so each day continues where the last stopped.
2. **A's warnings 5 and 6 stay product choices for O.** Warning-severity findings with an old `since` sort above today's operational warnings on the page. Old findings stay live while the scan is off (the off line is logged daily; a pass prunes repositories that left the 30-day set).
3. `collect_live` reads the two tables in two statements, not one, and neither has a `LIMIT`. Both tables hold only the latest scan of recently active repositories, so the 2 s budget is not at risk, but the brief's "one bounded read" is met by design rather than by a bound.
4. `agent::repository_token` keeps a pre-existing third copy of the credential resolution, and `cache_gate_scan::encode` is a local percent-encoder where the workspace has `url` (A-dup warns 1 and 2). Optional follow-ups.
5. **For the PR body (O):**
   - "Part of #344", not "Closes".
   - **Production settings: none new.** The operator check: each production GridOps App installation must have accepted the **Contents** permission, or its repositories show as "could not scan".
   - For O and playbook (part (b)): CG1's `<cache>` slot, as in the sanity check above.
   - The done-when (a planted bad workflow raises the concern in production, docs published) is verified after deploy by the orchestrator.
