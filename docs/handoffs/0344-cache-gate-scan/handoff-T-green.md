# Handoff-T-green: Phase 7 (test-only rework after S) - #344 (a) GridOps daily cache-gate scan and its docs

**Date:** 2026-12-12
**Branch:** feat/344-cache-gate-scan
**Issue:** #344 (part (a); the PR says "Part of #344")
**Handoff-F reviewed:** docs/handoffs/0344-cache-gate-scan/handoff-F.md
**Handoff-T-red:** docs/handoffs/0344-cache-gate-scan/handoff-T-red.md
**Handoff-S reviewed:** docs/handoffs/0344-cache-gate-scan/handoff-S.md (verdict REWORK, test-only)

## What S asked for, and what I changed
S found no `src/` change was required and that two behaviours F added or decided had no test: a mutation of each passed every test. This round adds three tests. No production code is touched.

1. `crates/gridops-core/tests/cache_gate.rs`, `a_file_over_the_size_limit_is_a_parse_error_and_the_other_files_are_still_checked` (S item 1a).
   - A workflow with a CG1 finding is padded with a trailing comment to exactly `MAX_FILE_BYTES`, then to `MAX_FILE_BYTES + 1`.
   - At the limit the file is read: one finding, no parse error.
   - One byte over, it gives one `ParseError` for that file, no finding from it, and the sibling `ci.yml` still gives its finding.
2. `crates/gridops-core/tests/cache_gate.rs`, `an_alias_bomb_is_a_parse_error_and_a_legitimate_alias_is_still_checked` (S item 1b).
   - A workflow under 2 KB whose nested aliases (nine per level, five levels) expand to about 600,000 nodes, and which has a CG1 step, gives one `ParseError`. It is not expanded, so it gives no finding.
   - A second file shares `with:` through `&node` / `*node` across two `setup-node` steps. It is still checked through the alias: two CG1 findings, steps 0 and 1.
3. `crates/gridops-reconciler/src/cache_gate_scan_tests.rs`, `a_could_not_scan_day_keeps_the_last_findings_and_their_first_sighting` (S item 2).
   - Scan a repository with a finding at t1.
   - Make it unreadable (`Mode::Gone`) and scan at t2. The row is `unscanned` with `unscanned_since` = t2. The finding row survives with `first_seen_at` = t1. Both the `cache-gate:` and `cache-gate-unscanned:` concerns are live.
   - Make it readable and still bad, and scan at t3. The row is `scanned`, `first_seen_at` is still t1, and only the finding's concern remains, with `since` = t1.

Also in the test file: `MAX_FILE_BYTES` is now imported (it is `pub` in `gridops_core::cache_gate`). Clippy's `format_push_string` rejected my first draft of the bomb builder; it now uses `writeln!`.

## GREEN confirmation
- `cargo test --locked -p gridops-core --test cache_gate`: 11 passed (9 existing, 2 new).
- `cargo test --locked -p gridops-reconciler cache_gate`: 8 passed (7 existing, 1 new).
- `cargo test --workspace --locked --no-fail-fast` (run before the clippy-only rewrite of the bomb builder): 1623 passed, 0 failed across every target. After that rewrite I re-ran core `cache_gate`, reconciler `cache_gate` and `fresh_database_applies_every_migration`: all pass.

### Mutation checks (each reverted with `git checkout --` on the production file; `git status` shows only the two test files changed)
| Mutation (production) | Result |
| --- | --- |
| `if bytes.len() > MAX_FILE_BYTES` made `if false && ...` | `a_file_over_the_size_limit_...` FAILED (the only failure) |
| `if expansion.over` made `if false && ...` | `an_alias_bomb_...` FAILED (the only failure) |
| `record_unscanned` also runs `DELETE FROM cache_gate_findings WHERE repository_id=?` | `a_could_not_scan_day_keeps_...` FAILED: "the finding survives a day it could not be read, with its first sighting: []" (the only failure) |

## Tier 1 results
- `cargo fmt --all -- --check`: PASS.
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`: PASS (after the `writeln!` fix).
- Workspace build and every existing test: PASS (1623 passed, 0 failed).
- Server start / API smoke: the api bin and `fleet_http` suites cover it in-process; no separate server (unchanged from the last round).

## Tier 2 results
- **Coverage per criterion:** PASS, and the two untrusted-input guards and the keep-findings rule now have a test each.
- **Test quality:** PASS. Each new test names one behavior, fails in isolation for the right reason (shown above), sits at the cheapest tier (core unit for the guards; the scan integration for the keep-findings rule), and does not duplicate another. The suite stays proportionate: 20 new tests for the checker, worker and mapping.
- **Error handling / security:** PASS. The untrusted-input bounds (file size, alias expansion) are now pinned.
- **Data integrity:** PASS. The keep-findings, `first_seen_at` and `unscanned_since` rules are pinned across an unreadable day.
- **Type safety, migration safety, Playwright:** unchanged from the last round (clean, clean, N/A).
- **Evidence appendix:** the new tests rely on no unchanged-code fact beyond those in `evidence.md`; the guard constants are in the diff.

## Acceptance criteria status
Unchanged and PASS, as in the previous T-green: checker, daily scan, concern seam, credential reuse, docs, pin. The new tests back the "parse error" and "since is kept while the finding persists" parts.

## Blocking issues
None. No production change is needed.

## Advisory notes
- If O would rather an unreadable day clear the findings, change `record_unscanned` and `a_could_not_scan_day_keeps_the_last_findings_and_their_first_sighting` together and say so in the PR.
- S's non-blocking advisories (rate-limit ordering by oldest `scanned_at`, the two reads in `collect_live`, the third copy of the credential resolution, the local percent-encoder) stay for O. The PR body should say "Part of #344", "Production settings: none new", and the Contents-permission operator check. Part (b) must match F's reading of CG1's open `<cache>` slot.
- U is N/A: backend only.
