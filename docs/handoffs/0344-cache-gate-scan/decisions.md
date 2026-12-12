## Phase 3 (Architecture plan review) - A — 2026-12-12
- **Decided:** BLOCK, with two block findings and five warnings (details in handoff-A.md).
  1. The brief's credential plan (the host agent's git-cache App, plus new App id / installation / key-file settings in the server) is a parallel path. The reconciler already holds the GridOps App, whose manifest asks for `contents: write`, and already mints per-installation and repository-scoped tokens (`maybe_sync_github`, `agent::repository_token` via `GitHubClient::scoped_installation_token`). The git-cache App's single installation id can't reach other installations.
  2. The brief has no seam between the reconciler's scan and the concerns. Concerns are derived on every read in the API (`collect_live`, `window::assemble`), never stored, and the brief names no table, no read, no keys and no design-doc row.

  Warnings: use `ConcernSubject::Fleet` (a new kind breaks the strict zod parse); `link: None`; the checker in core with an order-preserving YAML crate from `[workspace.dependencies]`; the scan as its own spawned worker with `settings` schedule state and a status-aware `GitHubClient` GET; extend `docs/fleet-agent.md` § Package cache instead of adding a new section.
- **Assumed:** The production GridOps App installation(s) accepted the Contents permission the manifest asks for. I can't see production; where one has not, that repository is "could not scan" until the operator accepts it. Fewer installations than repositories is the normal case, so one token per installation (or per repository) is cheap.
- **Hedged:** I did not check the RustSec advisory list for a specific YAML crate. I named only `serde_yaml` (published as deprecated) and left the choice to F, with the rule that mapping order must be preserved. The table and column names in finding 2 are suggestions; O's amended brief settles them.
- **Evidence:** Read the brief, `testdata/cache-gate/{rules.md,FIXTURES.md,expected.json}`, `crates/gridops-core/src/{config.rs,github.rs}`, `crates/gridops-core/src/fleet_health/{mod.rs,concerns.rs,speed.rs}`, `crates/gridops-api/src/fleet/{health.rs,health_source.rs,health_live.rs}`, `crates/gridops-api/src/github_app.rs:294`, `crates/gridops-reconciler/src/{main.rs,agent.rs,gitlab_poll.rs,fleet_health_passes.rs,fleet_health_snapshot.rs,lib.rs}`, `crates/gridops-host-agent/src/git_cache/{mod.rs,app.rs}`, `src/features/fleet-health/{types.ts,api.ts,areas-of-concern.tsx}`, `docs/design/fleet-health.md`, `docs/fleet-agent.md` (Settings, Package cache), README "GitHub App setup", and `migrations/0001_initial.sql` (workflow_jobs, workflow_runs, repositories).

## Phase 3 (Architecture plan review, round 2) - A — 2026-12-12
- **Decided:** PASS. The amendment (a8103bd) resolves both round-1 blocks: the credential reuses the GridOps App through `scoped_installation_token` with `{"contents":"read"}`, and the concern seam is named (migration 0060's latest-scan table, a pure core mapping, `collect_live`, keys / severity / `ConcernSubject::Fleet` / `link: None` / Live-table rows). It also adopts all five round-1 warnings.

  Six warnings remain (details in handoff-A.md):
  1. Store the checker's rendered message in each findings row, because CG1's `<cache>` can't be rebuilt from (file, job, step, rule).
  2. Carry `first_seen_at` across the per-repository replacement so `since` survives.
  3. Give a per-file parse error a row and key.
  4. One shared credential-resolution helper instead of a third copy. A rate-limited mint is indistinguishable from a refusal through `post`.
  5. Warning-severity findings with an old `since` sort ahead of today's operational warnings on the page.
  6. Stale rows when the scan is off.
- **Assumed:** The driver could not read the round-1 findings, so I labelled them B-1 / B-2 from round 1's handoff-A.md (commit 3587689).
- **Hedged:** The `<cache>` value in CG1's message is not defined in `rules.md` (the step's `cache` input, or a literal placeholder). Storing the rendered message sidesteps that question at the seam. If the rule itself is unclear, that goes to playbook, not here.
- **Evidence:** Read the amended brief, `testdata/cache-gate/{rules.md,expected.json,FIXTURES.md}` and three bad fixtures, `crates/gridops-core/src/github.rs` (scoped_installation_token, try_post_empty, try_delete), `crates/gridops-reconciler/src/{main.rs (maybe_sync_github, installation_token, runtime_secret, spawns), agent.rs (repository_token), gitlab_poll.rs, lib.rs}`, `crates/gridops-core/src/fleet_health/{mod.rs,speed.rs}`, `crates/gridops-api/src/fleet/{health_live.rs,health.rs}`, `src/features/fleet-health/{types.ts,areas-of-concern.tsx}`, `docs/design/fleet-health.md` (Areas of concern, Retention), `docs/fleet-agent.md` § Package cache, `migrations/` (last is 0059; no remote branch uses 0060).

## Phase 4 (Tests, RED) - T — 2026-12-12
- **Decided:** RED is valid. I authored 17 tests:
  - 8 in `crates/gridops-core/tests/cache_gate.rs`: fixture conformance, messages, pin, parse error, three mapping tests, docs;
  - 7 in `crates/gridops-reconciler/src/cache_gate_scan_tests.rs`, against a stand-in GitHub over HTTP and a real SQLite;
  - 1 in `crates/gridops-api/src/fleet/health_live_cache_gate_tests.rs` (`collect_live`).

  The contract is in handoff-T-red.md "Readings":
  - `gridops_core::cache_gate::{check, Report, Finding, ParseError, concerns, StoredFinding, Unscanned}`;
  - `crate::cache_gate_scan::{scan_once, ScanPass::{Off, Finished, RateLimited}}`;
  - migration 0060's `cache_gate_scans(repository_id, scanned_at, outcome, reason, unscanned_since)` and `cache_gate_findings(repository_id, file, job, step, rule, message, first_seen_at)`;
  - the keys `cache-gate:`, `cache-gate-unscanned:` and `cache-gate-parse-error:`.

  I adopted A's round-2 warnings 1 to 3 as A recommended (a message column, `first_seen_at` and `unscanned_since` carried over, parse-error rows and their key), because O added no amendment after round 2 and the tests need one shape.
- **Assumed:**
  - CG1's `<cache>` slot is the step's own `cache` input value (`npm`, `pnpm`). Where the step has none (`actions/cache`, setup-go's default), `rules.md` doesn't say, so only the rest of that message is pinned.
  - "Could not scan" covers: a repository that answers 404, a refused mint (422), an installation the App is not on (404 on the mint), and a plain 403 with rate limit left.
  - A rate limit is a 403 with `x-ratelimit-remaining: 0`, or a 429.
  - The parse-error concern is a warning.
- **Hedged:**
  - The schedule, jitter and per-repository timeout are not pinned (structural; A-dup and S check them).
  - The stop rule checks that no *new* repository is started after the first rate-limited answer, so it tolerates small concurrency. A pass that starts every repository at once passes it vacuously.
  - The checker GREEN path was shown with an oracle, not a real YAML checker, because no YAML crate is available offline. The conformance test compares against the canonical `expected.json`.
  - Severity choices beyond the brief (A's warning 5) and stale rows when the scan is off (A's warning 6) are left to O.
- **Evidence:**
  - Compile RED on the worktree: only the unresolved `gridops_core::cache_gate` and `crate::cache_gate_scan`.
  - Behavioural RED on a scratch copy with no-op stubs and the reading-4 schema. Every new test failed on its own assertion. The exception is the pin, which passes as a guard and fails on a one-byte fixture change.
  - The existing tests still passed on the stub tree: reconciler 183, API 196.
  - On a throwaway prototype, all 17 passed, and the scan tests passed 3 of 3 runs. Each of 20 prototype mutations was caught by its own test.
  - rustfmt is clean and clippy is clean on the new files.
  - The scratch copy (under /tmp) has been removed.

## Phase 6 (Implement) - F — 2026-12-12
- **Decided:**
  - **Scope cap.** The cap is exceeded as written (core, migration, reconciler, API, docs). I did not split: this is one vertical slice that A passed as a unit, and T's RED suite pins every layer, so a split would leave part of a committed contract red.
  - **Checker:** `gridops_core::cache_gate` (core, pure), with `yaml-rust2` 0.13.2 (default features off) added to `[workspace.dependencies]`. It is YAML 1.2, pure Rust and maintained, and its mappings are a `LinkedHashMap`, so jobs come in document order. I passed over `serde_yaml`, which is published as deprecated. Untrusted input is bounded:
    - a file over 1 MiB is a parse error;
    - aliases that expand past 100,000 nodes are a parse error (yaml-rust2 copies an alias's node, so nested aliases are a "billion laughs").
  - **CG1's `<cache>`:** the step's own `cache` value. For setup-go with no `cache` input, the default `true`. For `actions/cache`, the slot stays as `rules.md` writes it, because the message's own `if:` fix applies there.
  - **Credential:** one `app_credentials` helper in the reconciler (runtime secret, then `Config`), used by `installation_token` and the scan (A's warning 4). `agent::repository_token` is left as it is: A said it "may", and its error text differs.
  - **Status-aware GitHub calls:**
    - `GitHubClient::try_get` and `try_scoped_installation_token` answer a `GitHubAnswer` (status, `rate_limited`, body). Its `Debug` leaves the body out, because a mint's body is the token.
    - `scoped_installation_token` now delegates to the `try_` form and keeps its error text. So a rate-limited *mint* also stops the pass (A's warning 4).
    - A rate limit is a 429, or a 403 with `x-ratelimit-remaining: 0` or a `retry-after`.
  - **Storage:**
    - Migration 0060 (`cache_gate_scans`, `cache_gate_findings`) adds a CHECK that ties `reason` and `unscanned_since` to the outcome, and a unique identity index.
    - A scanned repository's rows are replaced in one transaction whose first statement is the scan-row upsert, so it holds the write lock before it reads the `first_seen_at` it carries over.
  - **Could not scan keeps the last findings:** an unscanned repository's earlier findings, and their first sightings, stay until a scan reads it again. A day GitHub would not answer (a rate limit) is not a fix, and wiping the findings would reset `since`. A's warning 6 (stale rows when the scan is off) is left as is: the "off" line is logged daily, and the rows of a repository that leaves the 30-day set are deleted by any pass that runs.
  - **Schedule:**
    - The `cacheGateScanNextAt` settings row is checked every 10 minutes.
    - The next scan is set before a scan starts, to now + 24 h + 0-2 h jitter, so a restart mid-scan does not rescan at once.
    - The first scan on a fresh install is 10 min + 0-2 h after start. A failed pass retries in 1 h.
    - Repositories are read one at a time, each within 120 s, and at most 200 listings and 300 files each (past that: could not scan).
  - **30-day set:** jobs completed in the window (`workflow_jobs_completed_idx`) whose runner is a `runners` row with a placement (the speed check's join), under the GitHub sync's filter (not archived, installation not suspended).
- **Assumed:**
  - GitHub's contents API is read with the JSON media type (base64 content). `encoding: none` (a file over GitHub's JSON limit) is reported as too large, not as empty.
  - Workflow extensions are matched as written (`.yml` / `.yaml`), as `rules.md` lists them.
- **Hedged:**
  - A's warning 5 (cache-gate warnings with an old `since` sorting above today's operational warnings) is not changed. Findings are warnings, as the brief and T's tests say; that is O's product call.
  - The `<cache>` slot for steps with no cache input is open in `rules.md` (T's "For O"). Part (b) should render it the same way, or the rule should say.
- **Evidence:**
  - All 16 of T's tests pass: core 8, reconciler 7, API 1.
  - `cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo fmt --all -- --check` are clean.
  - A scratch probe (removed) showed an alias bomb refused in 0.3 ms, a 1 MiB + 1 file refused, a non-composite action skipped, setup-go v3 clean, and anchors resolved.
  - The full workspace run (`--no-fail-fast`) is green except two tests:
    - `db::tests::fresh_database_applies_every_migration` pins 81 tables and now sees 83 because of 0060. It is flagged for T to bump, as 07a25a8 and 36dbc1a did.
    - A `fleet_http` release-preflight test that passed in the first full run and 3 of 3 alone: a load flake.
  - Facts outside the diff are in evidence.md.

## T (Phase 7, GREEN + Tier 2)
- **Decided:**
  - Bumped `db::tests::fresh_database_applies_every_migration` to 83 tables and asserted both new tables exist (F's flag; the test is mine to repair, production is unchanged).
  - Added one core test, `a_gate_in_a_steps_if_needs_a_detect_step_before_it`: no vendored fixture reaches CG3 through a step's `if`, and a mutation that dropped that path passed the whole suite.
- **Assumed:** the fleet_http release-preflight failure F saw is a load flake; it passed in this run's full workspace pass.
- **Hedged:** none new. A's warnings 5 and 6 and the open `<cache>` slot stay with O.
- **Evidence:**
  - Full workspace run, `--no-fail-fast`: every target ok (core lib 453, reconciler bin 190, api bin 197, core cache_gate 9).
  - clippy and `fmt --check` clean.
  - Mutations: rate-limit detection forced false fails `a_rate_limit_stops_the_pass_and_is_could_not_scan`; CG3-through-`if` disabled fails the new test. Both reverted.

## A (anti-duplication gate, Phase 7) -- 2026-12-12
- Verdict PASS: F extended `installation_token` (shared `app_credentials`), `GitHubClient` (status-aware GET and mint), `collect_live`, `Concern` / `ConcernSubject::Fleet`, and `docs/fleet-agent.md`. No parallel path.
- Warns only: `agent.rs` `repository_token` keeps a pre-existing third copy of credential resolution; a local percent-encoder where the workspace has `url`.

## F (Phase 6 rework after S, REFUSED-TEST-ONLY) -- 2026-12-12
- **Decided:** no production change. Every S finding asks only for a test. The parse guards (`cache_gate.rs:27,32,215,277`) and the could-not-scan keep-findings behaviour (`cache_gate_scan.rs:330-351`, which never deletes findings) are already in place. Reported `done: false, testOnly: true` so T adds the three tests.
- **Assumed:** O keeps "could not scan keeps the last findings and their `first_seen_at`", as F decided in round 1.
- **Hedged:** if O wants an unreadable day to clear findings instead, change the behaviour and its test together and say so in the PR.
- **Evidence:** read `cache_gate.rs` (the guard constants and where they are enforced) and `record_unscanned`, which only upserts `cache_gate_scans`.

## T (Phase 7 rework after S, TEST-ONLY) -- 2026-12-12
- **Decided:** added the three tests S named; no production code changed.
  - Size guard: `a_file_over_the_size_limit_is_a_parse_error_and_the_other_files_are_still_checked`. It pins both sides of `MAX_FILE_BYTES` (a workflow at the limit is read, one byte over is one parse error), and a sibling is checked either way.
  - Alias guard: `an_alias_bomb_is_a_parse_error_and_a_legitimate_alias_is_still_checked`. A file under 2 KB of nested aliases is one parse error, and a small anchor/alias workflow still gives its two findings.
  - Keep-findings: `a_could_not_scan_day_keeps_the_last_findings_and_their_first_sighting`, in the reconciler scan tests.
- **Assumed:** O keeps F's behaviour that an unreadable day keeps the last findings (the test pins it; if O reverses it, change both together and say so in the PR).
- **Hedged:** none.
- **Evidence:** each test was shown to fail when its behaviour is removed (see handoff-T-green.md). Production was reverted after each mutation with `git checkout --`.

## A (anti-duplication gate, Phase 7, after the S-rework test round) -- 2026-12-12
- Verdict PASS: the diff since my last PASS (95dd298..26e42d1) is test-only (three tests; no production file changed), so the earlier PASS stands. No parallel path; the new tests reuse the existing helpers.
- Warns unchanged: `agent.rs` `repository_token` third credential copy; local percent-encoder where the workspace has `url`; inline sync filter in `recent_repositories`.

## S (Phase 8, round 2, after the test-only REWORK) -- 2026-12-12
- **Decided:** PASS. The diff since my REWORK is two test files only; production, `testdata/`, migration and docs are unchanged. I re-ran core `cache_gate` (11), reconciler `cache_gate` (8), api `health_live` (25), the migration count, fmt and clippy, and re-ran the three mutations (size guard incl. off-by-one, alias guard, `record_unscanned` deleting findings). Each fails exactly its one new test and the worktree was reverted clean.
- **Assumed:** O keeps "could not scan keeps the last findings and their `first_seen_at`".
- **Hedged:** advisories (oldest-`scanned_at` ordering after a rate-limit stop, A's warnings 5-6, two reads in `collect_live`, the credential-resolution copy, the local percent-encoder) stay for O; none blocks.
- **Evidence:** handoff-S.md, "What I ran myself".
