# Handoff-F: Phase 6 - #344 (a) GridOps daily cache-gate scan and its docs

**Date:** 2026-12-12
**Branch:** feat/344-cache-gate-scan (on 7d2c812, T's RED)
**Issue:** #344 (part (a); the PR says "Part of #344", not "Closes")

## Round after S REWORK (REFUSED-TEST-ONLY, #2830): no production change

S labelled its REWORK test-only. The run sent it to F because the evidence names `crates/gridops-reconciler/src/cache_gate_scan_tests.rs`, a test module that happens to sit under `src/`. I checked each finding against production code. None needs a production change, so I changed nothing and am reporting `done: false, testOnly: true` so the run hands the findings to T.

- **Finding 1 (core parse guards untested).** Both guards are in production and work:
  - the file-size limit: `crates/gridops-core/src/cache_gate.rs:27` (`MAX_FILE_BYTES = 1024 * 1024`), enforced at `:215`;
  - the alias-expansion limit: `:32` (`MAX_ALIAS_NODES = 100_000`), enforced at `:277`, with its message at `:226`.

  Only tests are missing, and those are T's to write: (a) `MAX_FILE_BYTES + 1` gives one `ParseError` and a sibling file is still checked; (b) a nested-alias bomb gives one `ParseError` while a small anchor and alias workflow is still checked.
- **Finding 2 (could-not-scan keeps findings and `first_seen_at`).** This behaviour is in production. `record_unscanned` (`crates/gridops-reconciler/src/cache_gate_scan.rs:330-351`) only upserts the `cache_gate_scans` row and never touches the findings table. The finding rows and their `first_seen_at` therefore survive an unreadable scan, and the next readable scan keeps `first_seen_at`. Only the three-scan test is missing; it is T's to write. I am keeping the behaviour as decided, because it backs the amendment's rule that `since` persists while a finding persists. If O wants an unreadable day to clear findings, that is a product change, and the behaviour and the test should change together.
- **S's advisories** (oldest-`scanned_at` ordering after a rate-limit stop, A's warnings 5 and 6, the two reads in `collect_live`, the `repository_token` copy, the local percent-encoder, the PR-body wording, the open `<cache>` slot) do not block, and none is in this round's findings. I left them as they are for O.
- **Tier 1:** no production file changed this round, so the previous round's self-check below still holds. S re-ran it and reproduced it: core 9, reconciler 7, api `health_live` 25, migration count, fmt, clippy.


**Architecture changed:** yes. There is a new core module (`gridops_core::cache_gate`), a new reconciler worker (`cache_gate_scan`), new public `GitHubClient` methods and a public `GitHubAnswer` type, and migration 0060's two tables. A planned all of these in round 2; they are new boundaries, so A should look at them again.

## What was done
- `crates/gridops-core/src/cache_gate.rs` (new): the pure checker and the concern mapping.
  - `check(&[(path, bytes)]) -> Report { findings, parse_errors }`;
  - `Finding`, `Rule` (`CG1`/`CG2`/`CG3`), `ParseError`;
  - `concerns(&[StoredFinding], &[Unscanned]) -> Vec<Concern>`;
  - `is_scanned`, `too_large`, `MAX_FILE_BYTES`, `PARSE_ERROR_RULE`.

  It parses YAML with `yaml-rust2`, with no regex over raw text. It implements `rules.md` CG1-CG3, and the messages are `rules.md`'s templates.
- `crates/gridops-core/src/lib.rs`: `pub mod cache_gate;`.
- `crates/gridops-core/src/github.rs`:
  - `GitHubClient::try_get` (status-aware GET);
  - `try_scoped_installation_token` (status-aware mint), which `scoped_installation_token` now delegates to, with the same error text;
  - `GitHubAnswer { status, rate_limited, body }`, whose `Debug` leaves the body out.
- `crates/gridops-reconciler/src/cache_gate_scan.rs` (new):
  - `scan_once(&Reconciler, now) -> Result<ScanPass>` (`Off` / `Finished` / `RateLimited`);
  - the daily jittered `worker`, with its schedule in `settings.cacheGateScanNextAt`;
  - the 30-day repository set, the per-repository contents-API read, and the per-repository transaction that carries `first_seen_at` / `unscanned_since`.
- `crates/gridops-reconciler/src/main.rs`:
  - `mod cache_gate_scan;`, and the worker spawned in `main()`;
  - a new `app_credentials` helper (runtime secret, then `Config`). `installation_token` now uses it.
- `crates/gridops-api/src/fleet/health_live.rs`: `collect_live` adds `cache_gate_concerns(db)`, which reads the two tables (joined to `repositories.full_name`) and maps them with `cache_gate::concerns`.
- `migrations/0060_cache_gate_scans.sql` (new):
  - `cache_gate_scans`: PK `repository_id` → `repositories` ON DELETE CASCADE, with a CHECK tying `reason` and `unscanned_since` to `outcome`;
  - `cache_gate_findings`: FK cascade, with a unique identity index on `(repository_id, file, COALESCE(job,''), COALESCE(step,-1), rule)`.
- `docs/fleet-agent.md`: the existing "Skipping a workflow's own dependency cache" section is extended in place. It covers:
  - why the cache is gated;
  - the one-step gate (`cache:`, `package-manager-cache:`, `if:`);
  - the CG1-CG3 table, with a link to playbook's `workflow/cache-gate/rules.md`;
  - how the daily scan reports;
  - how to turn the scan on: no new settings, and the Contents permission check.
- `docs/design/fleet-health.md`: three rows in the Live concerns table.
- `Cargo.toml`, `crates/gridops-core/Cargo.toml`, `Cargo.lock`: `yaml-rust2 = { version = "0.13.2", default-features = false }` in `[workspace.dependencies]`. It brings `arraydeque` and `hashlink` 0.12.
- `crates/gridops-reconciler/Cargo.toml`: `rand.workspace = true` (already in the workspace and the lockfile), for the jitter.

## Design decisions
- **YAML crate: `yaml-rust2`.** It is YAML 1.2, pure Rust and maintained, and its mappings are a `LinkedHashMap`, so jobs come in document order as `rules.md`'s sort needs.
  - Not `serde_yaml`: it is published as deprecated.
  - Not `serde_yml` or `serde_norway`: they are unsafe-libyaml ports, and the checker has no use for serde.
  - Default features are off, which drops `encoding_rs`.
- **Bounding untrusted input.** The scan parses files from any repository that runs on GridOps.
  - A file over 1 MiB is a parse error.
  - Before loading, a pass over the parser's events counts what aliases expand to, and over 100,000 nodes is a parse error. yaml-rust2 copies an alias's node, so 12 lines of nested aliases ("billion laughs") would otherwise exhaust memory. A probe refused one in 0.3 ms.
  - Flow nesting is capped by the scanner (255).
- **CG1's `<cache>` slot:**
  - the step's own `cache` value (`npm`, `pnpm`: pinned by T);
  - setup-go with no `cache:` gets its default, `true`;
  - `actions/cache` keeps the literal `<cache>` from `rules.md`, because the message's `(for actions/cache: if: …)` is the fix there.

  `rules.md` leaves the slot open (T's "For O"). Part (b) should render it the same way.
- **Rate limits:**
  - `GitHubAnswer::rate_limited` is a 429, or a 403 with `x-ratelimit-remaining: 0` or a `retry-after`. A 403 with requests to spare is a refusal.
  - The mint is status-aware too (A's warning 4), so a rate-limited mint also stops the pass.
  - The limited repository becomes unscanned, with a reason naming the rate limit. Repositories not yet started keep their rows.
- **Could not scan keeps the last findings.** `record_unscanned` updates only the scan row, so the earlier findings and their `first_seen_at` survive a day GitHub would not answer. A rate limit is not a fix. T's tests check that an unreadable repository has no findings only on its first scan, which holds.
- **Transactions.**
  - `record_scanned` starts with the scan-row upsert (a write), so the deferred transaction holds the write lock before it reads the `first_seen_at` values it carries over, then deletes and reinserts.
  - Each write is wrapped in the existing `retry_when_busy`.
  - Pruning the repositories outside the 30-day set is one transaction of two `DELETE … NOT IN json_each(?)` statements.
- **Schedule.**
  - The `cacheGateScanNextAt` row is checked every 10 minutes.
  - When a scan is due, the next one is written first (now + 24 h + 0-2 h jitter), so a restart mid-scan does not rescan at once.
  - A fresh install scans 10 min + 0-2 h after start. A pass that errors retries in 1 h.
  - The "off" line is logged once per due scan, i.e. daily.
- **Reads.**
  - `GET /repos/{o}/{r}` gives the default branch. Its 404 tells "gone" from "no `.github`", which also answers 404 and counts as scanned and clean.
  - The scan then lists `.github/workflows` (files only) and walks `.github/actions` breadth-first, and reads each scanned file through the contents API with `?ref=<default branch>`.
  - Files come as JSON with base64 content. reqwest's `header()` appends, so a raw Accept would be sent second. `encoding: none` (GitHub's large-file answer) becomes a too-large parse error, not an empty file.
  - Path segments and the ref are percent-encoded.
  - Limits: 120 s per repository, 200 listings and 300 files. Past any of them the repository is could-not-scan, never a partial pass.
- **30-day set.** A job completed in the window (on `workflow_jobs_completed_idx`) whose `runner_id` is a `runners.github_runner_id` with a `workload_placements` row: the speed check's join, as an `EXISTS`. The GitHub sync's filter applies on top: not archived, installation not suspended. I did not require an approved machine: a job that ran on a since-retired machine still ran on GridOps.

## Reuse / extend-vs-new
These follow A's Reuse baseline (handoff-A.md); there is no `survey.md`.
- **Credential:** the reconciler's GridOps App. The resolution was extracted into `app_credentials` and is used by `installation_token` and the scan. This is A's warning 4, a refactor to extend, not a third copy. `agent::repository_token` is unchanged: A said "may", and its error text differs.
- **GitHub:** extends `GitHubClient` with `try_get` and `try_scoped_installation_token`, beside `try_post_empty` / `try_delete`. There is no separate reqwest client and no matching on error text.
- **Rate-limit stop:** `Interrupted::{RateLimited, Unreadable, Failed}` with `From<anyhow::Error>`, the shape of `gitlab_poll::Interrupted`.
- **Schedule:** its own worker spawned in `main()`, with its state in `settings`. Not in `reconcile()` or the fleet-health passes.
- **Concerns:**
  - The mapping is pure, in core, and uses the existing `Concern`, `ConcernSubject::Fleet` and `Severity`, with `link: None`.
  - `collect_live` adds them, so there is no wire change.
  - The design doc's Live table is extended.
- **Docs:** `docs/fleet-agent.md`'s existing section is extended, not paralleled.
- **New objects** (the brief called for them): the core `cache_gate` module, the reconciler `cache_gate_scan` module and migration 0060's tables.

## Architecture notes for A
- **Layers.** Core holds the pure checker and mapping, and the GitHub client's new methods. The reconciler holds the worker, the scan and the table writes. The API reads the tables. Dependencies run reconciler → core and API → core, as before.
- **New dependencies.** `yaml-rust2` 0.13.2 (MIT/Apache-2.0) in `[workspace.dependencies]`, used by core. `rand` (already in the workspace) added to the reconciler.
- **Contracts.**
  - Migration 0060, with the columns as T pinned them, plus `cache_gate_findings.id`, the CHECK and the identity index.
  - New public items: `GitHubClient::{try_get, try_scoped_installation_token}` and `github::GitHubAnswer`.
  - `scoped_installation_token`'s behaviour and error text are unchanged.
- **Shared code changed.**
  - `installation_token` in reconciler `main.rs` (extracted helper, same behaviour);
  - `scoped_installation_token` in core `github.rs` (delegates; same answer and errors);
  - `collect_live` (one added call).
- **Settings.** One new `settings` row, `cacheGateScanNextAt` (the worker's own state, not an operator setting). For the PR's "Production settings": **none new**. Operator check: each production GridOps App installation must have accepted the **Contents** permission.

## Deviations from spec / wireframe
None from the amended brief. On A's round-2 warnings:
- **Warnings 1-3** are as T's tests pin them.
- **Warning 4** is done (one helper, and a status-aware mint).
- **Warning 5** is not changed. Findings are warnings, as the brief says; that is O's product call.
- **Warning 6:** old rows stay while the scan is off. The off state logs a line daily, and any pass prunes repositories that left the 30-day set. This is recorded in decisions.md.

## Tier 1 self-check (incl. tests now GREEN)
```
$ cargo test -p gridops-core --test cache_gate --locked
test result: ok. 8 passed; 0 failed   (fixtures, messages, pin, parse error, 3 mappings, docs)
$ cargo test -p gridops-reconciler --bin gridops-reconciler --locked cache_gate
test cache_gate_scan_tests::a_scan_stores_a_finding_that_maps_to_a_concern_and_a_clean_repository_has_none ... ok
test cache_gate_scan_tests::an_unreadable_repository_is_could_not_scan_never_a_pass ... ok
test cache_gate_scan_tests::an_unparsable_workflow_is_a_parse_error_row_and_the_rest_is_still_checked ... ok
test cache_gate_scan_tests::with_no_github_app_credential_the_scan_is_off_with_one_log_line ... ok
test cache_gate_scan_tests::a_finding_keeps_its_first_sighting_and_clears_once_fixed ... ok
test cache_gate_scan_tests::a_repository_that_left_the_30_day_set_loses_its_rows ... ok
test cache_gate_scan_tests::a_rate_limit_stops_the_pass_and_is_could_not_scan ... ok
test result: ok. 7 passed; 0 failed; 183 filtered out; finished in 10.03s
$ cargo test -p gridops-api --bin gridops-api --locked health_live
test fleet::health_live_cache_gate_tests::the_live_concerns_are_the_latest_cache_gate_scan_mapped ... ok
test result: ok. 25 passed; 0 failed; 1 ignored   (the live speed-check tests included)
$ cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
(clean)
$ cargo fmt --all -- --check
(clean)
$ cargo test --workspace --locked --no-fail-fast
every target ok except:
  gridops-core --lib: db::tests::fresh_database_applies_every_migration FAILED  left: 83 right: 81   (see "Tests that look wrong")
  gridops-api --test fleet_http: release_preflight::the_release_preflight_fails_a_token_that_cannot_operate_without_operating FAILED
    (passed in the first full run (175/175); passes 3 of 3 alone; unrelated to this change: a load-dependent flake)
gridops-reconciler bin: 190 passed (183 existing + 7 new); gridops-api bin: 197 passed, 4 ignored; core lib: 452 passed + the one above
```
A scratch probe (outside the worktree, since removed) checked the checker's edges:
- an alias bomb and a 1 MiB + 1 file are parse errors;
- a non-composite action, setup-go v3 and a workflow in a subdirectory of `.github/workflows` give no findings;
- a gated `if:` with no detect step is CG3;
- legitimate anchors are resolved;
- an empty file is clean.

## Evidence appendix
`docs/handoffs/0344-cache-gate-scan/evidence.md`. It covers:
- foreign keys and WAL on every connection;
- `retry_when_busy`;
- `api_request`'s bearer and JSON Accept;
- the sync's repository filter;
- speed.rs's runner/placement join;
- the three indexes the 30-day read uses;
- the `settings` primary key.

## Tests that look wrong (for T)
- **`crates/gridops-core/src/db.rs:347`, `fresh_database_applies_every_migration`:** `assert_eq!(tables, 81)` now sees **83**, because migration 0060 adds `cache_gate_scans` and `cache_gate_findings`, which the amended brief requires. The test pins the schema's table count, and every earlier change that added tables bumped it in the same change (07a25a8 for 81, 36dbc1a for 79). The test is not wrong about the code, but the count has to move. **T:** change it to `83`, and optionally assert that both new tables exist, as it does for `placement_finish_queue`. Nothing in production code changes for this. I did not edit the test.

## Known issues
- `rules.md` leaves CG1's `<cache>` slot open for steps with no `cache` input (see Design decisions). This is for O and playbook.
- A's warning 5 (concern order on the page) and warning 6 (old rows while the scan is off) are product choices left as recorded.
- No test drives the worker's schedule, jitter, per-repository timeout or listing limits. That is structural, and T's RED said as much.

## Files changed
- `Cargo.toml`
- `Cargo.lock`
- `crates/gridops-core/Cargo.toml`
- `crates/gridops-core/src/lib.rs`
- `crates/gridops-core/src/cache_gate.rs` (new)
- `crates/gridops-core/src/github.rs`
- `crates/gridops-reconciler/Cargo.toml`
- `crates/gridops-reconciler/src/main.rs`
- `crates/gridops-reconciler/src/cache_gate_scan.rs` (new)
- `crates/gridops-api/src/fleet/health_live.rs`
- `migrations/0060_cache_gate_scans.sql` (new)
- `docs/fleet-agent.md`
- `docs/design/fleet-health.md`
