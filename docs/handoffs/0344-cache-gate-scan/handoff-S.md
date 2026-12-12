# Handoff-S: Phase 8 - #344 (a) GridOps daily cache-gate scan and its docs (round 2, after the test-only REWORK)

**Date:** 2026-12-12
**Branch:** feat/344-cache-gate-scan (head e832db4)
**Issue:** #344 (part (a); the PR says "Part of #344", not "Closes")
**Brief:** docs/handoffs/0344-cache-gate-scan/brief.md (with the "Amendment after A's plan review")
**Handoff-T reviewed:** handoff-T-red.md, handoff-T-green.md (the test-only rework round)
**Handoff-A reviewed:** handoff-A.md (round 2, PASS), handoff-A-dup.md (PASS, re-issued after the rework round)
**Handoff-F reviewed:** handoff-F.md (including "Round after S REWORK (REFUSED-TEST-ONLY)": no production change)
**Operator-facing report:** N/A (no visual surface)

## What changed since my last round (REWORK at d1bcd62)
My REWORK asked for two core tests and one scan test and no production change. The diff `d1bcd62..HEAD`, outside `docs/handoffs`, is exactly two test files and nothing else:

- `crates/gridops-core/tests/cache_gate.rs`: `a_file_over_the_size_limit_is_a_parse_error_and_the_other_files_are_still_checked` and `an_alias_bomb_is_a_parse_error_and_a_legitimate_alias_is_still_checked` (finding 1).
- `crates/gridops-reconciler/src/cache_gate_scan_tests.rs`: `a_could_not_scan_day_keeps_the_last_findings_and_their_first_sighting` (finding 2).

No production file, no `testdata/`, no migration and no doc changed. `git diff a8103bd..HEAD -- testdata` is empty, so the vendored rule set is still byte-identical to the vendoring commit. Since production code is unchanged, my spec-compliance table from round 1 stands; I re-verify it by reproducing every check below, not by trusting it.

## A precondition
Confirmed: A returned PASS on the plan (round 2) and PASS on the anti-duplication gate, including the re-issue after the rework round (the diff since A's last PASS is test-only). No BLOCK.

## T precondition
Confirmed: handoff-T-green.md reports "Blocking issues: None". I reproduced the GREEN run and the mutations myself (below).

## Visual preconditions and visual diff
N/A. This change has no rendered surface: a Rust checker, a reconciler worker, a migration, an API read and docs. The concerns reach the existing Areas of concern list through the existing `Concern` wire shape (`ConcernSubject::Fleet`, `link: null`). The browser and visual-diff preconditions do not apply, so no HTML report was written.

## Preview / spec sanity check
No defect found in the source of truth. The pin test passes and `testdata/` is untouched. One open question stays with O and playbook, not with this change: `rules.md` leaves CG1's `<cache>` slot open for steps with no `cache` input. F's reading (the step's own value, setup-go's default `true`, the literal `<cache>` for `actions/cache`) is documented in `decisions.md`; part (b) must render it the same way. Not an ADVISORY-HOLD: F's choice is reasonable and the conformance tests pin only what `rules.md` fixes.

## What I ran myself
All under the run's build-env prefix and process guard. The worktree was clean before and after (`git status --short` empty).

| Check | Result |
|---|---|
| `cargo test -p gridops-core --test cache_gate --locked` | **11 passed** (9 before, 2 new) |
| `cargo test -p gridops-reconciler --bin gridops-reconciler --locked cache_gate` | **8 passed** (7 before, 1 new) |
| `cargo test -p gridops-api --bin gridops-api --locked health_live` | 25 passed, 1 ignored (as before) |
| `cargo test -p gridops-core --lib --locked fresh_database_applies_every_migration` | passed (both new tables asserted) |
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | clean |
| Mutation 1: size guard disabled (`cache_gate.rs:215`, `if false && ...`) | `a_file_over_the_size_limit_...` FAILED; the only failure |
| Mutation 1b: size guard off by one (`>` to `>=`) | `a_file_over_the_size_limit_...` FAILED; the only failure (the at-limit half pins the boundary) |
| Mutation 2: alias-expansion guard disabled (`cache_gate.rs:224`) | `an_alias_bomb_...` FAILED; the only failure (no memory blow-up: the bomb is about 600,000 nodes) |
| Mutation 3: `record_unscanned` also deletes the repository's findings | `a_could_not_scan_day_keeps_the_last_findings_...` FAILED ("the finding survives a day it could not be read, with its first sighting: []"); the only failure; the other 7 scan tests still pass |

Every mutation was reverted with `git checkout -- <file>`, and `git status` is clean. Findings 1 and 2 of round 1 are closed: each guard and the keep-findings rule now has a test that fails when the behaviour is removed, and fails alone.

## Spec compliance

| # | Requirement | Compliant | Notes |
|---|---|---|---|
| R1 | Pure core checker, `rules.md` exactly, real YAML parser, distinct parse-error result | YES | `gridops_core::cache_gate::check`, `yaml-rust2` 0.13.2 (default features off) in `[workspace.dependencies]`. All 17 fixture cases give exactly `expected.json`; messages are `rules.md`'s templates; a parse error is one `ParseError` per file and the other files are still checked. The size and alias guards for untrusted input are now pinned too. |
| R2 | Daily jittered scan; 30-day set from the existing runner/placement tables; contents API; rate-limit friendly | YES | Own spawned worker, schedule in `settings.cacheGateScanNextAt` (now + 24 h + 0-2 h, written before the scan starts). The set is jobs completed in 30 days on a runner with a `workload_placements` row, under the sync's filter. Sequential, 120 s per repository, 200 listing and 300 file caps (past them: could not scan), stops on 429 or 403 with remaining 0 or `retry-after`. The schedule, jitter, timeout and caps are not driven by a test (structural; T-red said so). |
| R3 | Concern per finding, clears when fixed, "could not scan" for an unreadable repository | YES | Keys, severities, `ConcernSubject::Fleet`, `link: None`, title and detail as amendment (d); `since` = `first_seen_at`. A fixed finding's row is gone; 404, refused mint, plain 403, rate limit and timeout each give a could-not-scan row, never a pass. A could-not-scan day keeps the last findings and their first sighting; this is now pinned. |
| R4 (amended) | Reuse the GridOps App; no new settings; off with one log line when no credential; mint refused = could not scan | YES | `app_credentials` shared by `installation_token` and the scan; `try_scoped_installation_token` mints with `{"contents":"read"}`; no token, key or JWT is logged or stored. |
| R5 | Docs: extend the existing section | YES | `docs/fleet-agent.md` "Skipping a workflow's own dependency cache" extended in place; `docs/design/fleet-health.md` Live table has the three new rows. |
| R6 | Everything else unchanged | YES | Shared-code edits are the planned refactor-to-extend (`installation_token`, `scoped_installation_token`, one `collect_live` call), plus `db.rs`'s table count (T's repair for 0060). Nothing else moved. |
| Amend (a) | Migration 0060 | YES | Latest scan per repository, findings, FK cascade, one-transaction replacement, 30-day prune, CHECK and identity index. |
| Amend (b)-(d) | Pure core mapping; `collect_live` reads the tables; keys, severity, `since`; design-doc rows | YES | Two small reads rather than the brief's "one bounded read" (advisory 3). |
| Public repo | No host, tailnet, runner or link names | YES | Only the playbook `rules.md` link the brief asked for; the new tests use `acme/a`. |
| Tests | Fixture conformance, message format, pin, parse error, scan, settings, existing tests green | YES | All named tests exist and pass; the brief's "A fixed, B none, 404 / refused mint / rate limit give could-not-scan" are each covered. |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No new endpoint; no wire change. |
| Error handling | PASS | 404, 403, refused mint, rate limit (primary and secondary), timeout, invalid listing / file and `encoding: none` are each a stored reason, not a crash and not a pass. |
| UI/UX match to spec | N/A | Existing list only. |
| Accessibility | N/A | |
| Architecture gate | PASS | A round 2 and A-dup (both rounds) PASS. No quality finding conflicts with A. |
| Code organization | PASS | Checker and mapping are pure in core; worker and writes in the reconciler; the API only reads. No dead code, TODOs or commented-out code in the new files. |
| Security | PASS | Untrusted YAML from any repository on GridOps is bounded (1 MiB; 100,000 alias-expanded nodes; flow nesting by the scanner), and both guards are now pinned. Tokens are per repository, contents read only, and never logged or stored. |
| Performance | PASS | The API read is over tables of one row per recent repository plus its findings; the 30-day read is on `workflow_jobs_completed_idx`; per-repository and per-pass bounds exist. |
| Visual regression | N/A | |
| Naming consistency | PASS | `cache-gate` / `CG1-3` match `rules.md`; keys match the amendment. |
| Test quality (`testing/test-quality.md` §7) | **PASS** | See below. |

### Test-quality audit (rubric §7)
- **Per test.** The 3 new tests each name one behaviour, fail in isolation for the right reason (my mutations 1, 1b, 2 and 3 each fail exactly one test), sit at the cheapest sufficient tier (the guards as core unit tests on the pure `check`; the keep-findings rule as one scan test, because it is a property of a three-scan sequence that a single scan cannot show), and assert effects (findings, parse errors, stored rows, concerns), not call counts. Both sides of each guard are pinned: the size test also checks the at-limit file is read, and the alias test also checks a legitimate anchor and alias is read. Neither can pass vacuously: each carrying file has a CG1 finding, so a checker that read it anyway would report one.
- **Suite proportionality.** 20 new tests for a new checker, worker, migration and mapping on a feature story is proportionate; the three added this round close real gaps rather than fanning out.
- **Smells.** None of §6: no assertion-free or tautological test, no unreachable outcome, no duplicate signal (the new tests reuse `case_files`, `found`, `Harness`, `fixture`, `keys`, `DAY`; the only new helper is `padded_to`), no mock-shaped or snapshot test. `the_cache_gate_and_its_concerns_are_documented` is a string-presence check; it follows the #323 / #327 precedent and pins a brief requirement, so I keep it.
- **No "delete or merge" finding.**

## Scope check
F delivered the amended brief's scope and nothing more. This round added three tests and touched nothing else. The cross-crate span (core, reconciler, API, migration, docs) was exceeded as written; A passed it as one vertical slice, and T's suite pins every layer, so I do not call it over-delivery.

## Verdict

PASS: all acceptance criteria met, spec-compliant, quality acceptable. The two round-1 test gaps are closed and mutation-verified. Ready for O to commit and open the pull request.

## Advisory notes (non-blocking)

1. **A rate-limit stop leaves the repositories not yet started without a row**, and the next day starts again at the first repository (`ORDER BY repo.id`). If a limit hit at the same point each day, the tail would never be scanned and would show no "could not scan" either. It is what the brief and T's contract say ("stop on a rate-limit response and resume next day"), and is unlikely at this scale. A cheap follow-up: order the pass by oldest `scanned_at` first (repositories with no row first).
2. **A's warnings 5 and 6 stay product choices for O.** Warning-severity findings with an old `since` sort above today's operational warnings on the page. Old findings stay live while the scan is off (the off line is logged daily; a pass prunes repositories that left the 30-day set).
3. `collect_live` reads the two tables in two statements, not one, and neither has a `LIMIT`. Both tables hold only the latest scan of recently active repositories, so the 2 s budget is not at risk, but the brief's "one bounded read" is met by design rather than by a bound.
4. `agent::repository_token` keeps a pre-existing third copy of the credential resolution, and `cache_gate_scan::encode` is a local percent-encoder where the workspace has `url` (A-dup warns 1 and 2). Optional follow-ups.
5. **Product decision recorded by the new test:** a could-not-scan day keeps the last findings. If O would rather an unreadable day clear them, change `record_unscanned` and `a_could_not_scan_day_keeps_the_last_findings_and_their_first_sighting` together and say so in the PR.
6. **For the PR body (O):**
   - "Part of #344", not "Closes".
   - **Production settings: none new.** The operator check: each production GridOps App installation must have accepted the **Contents** permission, or its repositories show as "could not scan".
   - For O and playbook (part (b)): CG1's `<cache>` slot, as in the sanity check above.
   - The done-when (a planted bad workflow raises the concern in production, docs published) is verified after deploy by the orchestrator.
