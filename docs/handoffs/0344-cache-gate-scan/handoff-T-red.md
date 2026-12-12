# Handoff-T-red: Phase 4 - #344 (a) GridOps daily cache-gate scan and its docs

**Date:** 2026-12-12
**Branch:** feat/344-cache-gate-scan (HEAD 0d1267f, A's round-2 PASS)
**Brief / wireframe reviewed:**
- `docs/handoffs/0344-cache-gate-scan/brief.md`, including the "Amendment after A's plan review" section, which overrides Required 2 to 4 and the Settings and Scan tests.
- `docs/handoffs/0344-cache-gate-scan/handoff-A.md` (round 2: PASS, with 6 warnings).
- `testdata/cache-gate/{rules.md,expected.json,FIXTURES.md,FIXTURES.sha256}` and all 17 fixture trees.
- No wireframe. The only UI surface is the existing Areas of concern list, which gets new rows through the existing `Concern` wire shape (`ConcernSubject::Fleet`, `link: null`).

## A precondition

Confirmed: A returned PASS on the plan in round 2, with 0 block findings and 6 warnings. O added no amendment after round 2, so the tests settle A's warnings 1 to 3 as A recommended (see "Readings" 4 and 5):
- warning 1: a `message` column;
- warning 2: a `first_seen_at` kept across scans, and `unscanned_since`;
- warning 3: parse-error rows and their own key.

The tests take the brief as written on warning 5 (findings are warning severity) and do not pin warning 6 (stale rows when the scan is off). Both are O's product choices. Warning 4 (one shared credential helper; a rate-limited mint) is structural, for F and A-dup.

## Readings F must implement against

These are the contract, and a test pins each one. F may not rename them without routing the change back to T.

1. **Core checker** (`gridops_core::cache_gate`, pure, with no I/O):
   - The call is `check(&files) -> Report`, with `files: Vec<(String, Vec<u8>)>` of (repository path such as `.github/workflows/ci.yml`, bytes). A signature taking `&[(String, Vec<u8>)]` satisfies it.
   - `Report { findings: Vec<Finding>, parse_errors: Vec<ParseError> }`.
   - `Finding { file: String, job: String, step, rule, message: String }`:
     - `step` is an integer type that `u64::try_from` accepts;
     - `rule` prints `CG1` / `CG2` / `CG3` through `Display` or `to_string()`;
     - findings come sorted as `rules.md` says.
   - `ParseError { file: String, message: String }`: one per unparsable file (invalid YAML, or bytes that are not UTF-8), with a non-empty message. The other files are still checked.
   - The checker gets the whole tree: it decides which files are scanned (composite actions only, and so on).
2. **Messages:** each finding's `message` is its rule's template, copied from the `rules.md` row at test time, with `<file>`, `<job>` and `<n>` filled in. **CG1's `<cache>` is the step's own `cache` input** where it has one (`npm` in `bad-ungated-cache` and `bad-composite-action`, `pnpm` in `bad-yaml-extension`). `rules.md` does not say what goes in that slot when the step has no `cache` input (`actions/cache`, setup-go's default). For those, only the text before and after the slot is pinned (see "For O").
3. **Core mapping:** `concerns(&[StoredFinding], &[Unscanned]) -> Vec<Concern>`, pure.
   - `StoredFinding { repository: String /* owner/repo */, file: String, job: Option<String>, step: Option<i64>, rule: String, message: String, first_seen_at: i64 }`, with `Debug`, `Clone` and `PartialEq` (the scan test compares it with `assert_eq!`).
   - `Unscanned { repository: String, reason: String, since: i64 }`.
   - Output, one concern per row, all with `subject: ConcernSubject::Fleet` and `link: None`:

     | Row | Key | Severity | `since` | Title | Detail |
     |---|---|---|---|---|---|
     | CG finding | `cache-gate:<owner>/<repo>:<file>:<job>:<step>:<rule>` | `Warning` | `first_seen_at` | contains the repository and the rule id | equals `message` |
     | parse error (`rule = "parse-error"`, job and step `None`) | `cache-gate-parse-error:<owner>/<repo>:<file>` | `Warning` | `first_seen_at` | contains the repository | contains the parser's message |
     | unscanned | `cache-gate-unscanned:<owner>/<repo>` | `Info` | `since` | contains the repository | contains `reason` |
4. **Migration 0060.** The tests read and write only these columns. F may add more columns, indexes and constraints.
   - `cache_gate_scans(repository_id → repositories(id) ON DELETE CASCADE, scanned_at, outcome, reason, unscanned_since)`, one row per repository:
     - `outcome` is `'scanned'` or `'unscanned'`;
     - `reason` and `unscanned_since` are NULL when the repository was scanned;
     - `unscanned_since` is kept across consecutive unscanned scans;
     - `scanned_at` is the time of the latest scan.
   - `cache_gate_findings(repository_id → repositories(id) ON DELETE CASCADE, file, job, step, rule, message, first_seen_at)`:
     - `first_seen_at` is kept while the finding (same file, job, step and rule) persists;
     - a parse error is a row with `rule = 'parse-error'` and `job` and `step` NULL.
5. **Reconciler scan:** `crate::cache_gate_scan::scan_once(&app: &Reconciler, now: i64) -> anyhow::Result<ScanPass>`. `ScanPass` derives `Debug` and has three unit variants:
   - `Off`: no GridOps App credential (no runtime secret and no `Config`). It logs exactly **one** line at INFO or above from `gridops_*`, naming the cache-gate scan ("cache-gate" or "cache gate"), sends no request and writes no row.
   - `RateLimited`: the pass stopped on a rate limit. That is a 403 with `x-ratelimit-remaining: 0`, or a 429. A 403 with remaining above 0 is **not** a rate limit.
   - `Finished` otherwise, including when some repositories could not be scanned.

   `now` (epoch ms) is the time recorded as `scanned_at`, `first_seen_at` and `unscanned_since`, and the end of the 30-day window.
6. **Which repositories:** those with a job on a GridOps runner in the 30 days before `now`.
   - The tests seed the whole chain: `workflow_jobs.runner_id` → `runners.github_runner_id` → `workload_placements.runner_id` on a seeded, approved machine. The job's `created_at`, `started_at` and `completed_at` are all the same moment (2 days or 40 days back), so any of the joins A named passes.
   - A job on a GitHub-hosted runner (no `runners` row), the seeded `acme/app` (no jobs) and a repository whose last job was 40 days ago are never requested.
   - The pass deletes the rows of repositories outside the set.
7. **GitHub, as the stand-in serves it (the faithful subset):**
   - **Token:** `POST /app/installations/{installation_id}/access_tokens`, Bearer the App JWT with `iss` = the App id, body exactly `{"repositories":[<repo name>],"permissions":{"contents":"read"}}`. The answer is `201 {token, expires_at, ...}`. That is `GitHubClient::scoped_installation_token(..., json!({"contents":"read"}))`. Any other body is refused, and the test reports it.
   - **Reads, with that repository's token:**
     - `GET /repos/{owner}/{repo}` (`default_branch: "main"`);
     - `GET /repos/{owner}/{repo}/contents/{path}`, with an optional `?ref=` that must be `main`:
       - a directory lists `{type, name, path, size, sha, download_url}`;
       - a file is `{type: "file", encoding: "base64", content}`, the content wrapped every 60 characters as GitHub wraps it, or raw bytes if `Accept` contains `vnd.github.raw`;
       - a missing path is 404.
   - **Not served:** the git trees API and `download_url` targets. Those are 404s, which the test reports as "not an endpoint the stand-in serves".
   - **Rate-limit headers:** every answer carries `x-ratelimit-*`, with remaining 4999 on normal answers.
   - **No `.github`:** a repository with no `.github/actions` directory, or no `.github` at all, answers 404 for those paths. It must still count as **scanned and clean**.
8. **Could not scan.** Each of these is a could-not-scan row with a non-empty reason, and the pass goes on:
   - the repository answers 404 everywhere (it is gone);
   - the mint is refused (422 "The permissions requested are not granted to this installation.");
   - the installation is one the App is not on (404 on the mint);
   - a plain 403 "Resource not accessible by integration".

   A rate-limited repository is also could-not-scan, and its reason contains "rate limit" (case-insensitive). After the first rate-limited answer, no repository not already started is asked about: no new mint and no new read.
9. **API** (`collect_live`, `crates/gridops-api/src/fleet/health_live.rs`):
   - its `cache-gate*` concerns equal exactly `concerns()` applied to the two tables' rows, joined to `repositories.full_name`;
   - deleting a repository removes its concerns (the cascade).
10. **Docs:**
    - `docs/fleet-agent.md`'s existing "### Skipping a workflow's own dependency cache" section, up to the next `## `, mentions `CG1`, `CG2`, `CG3`, `package-manager-cache`, `workflow/cache-gate/rules.md` (the playbook link) and `Contents` (the operator's permission check);
    - `docs/design/fleet-health.md`'s Live table has rows starting `` | `cache-gate:<owner>/<repo>:<file>:<job>:<step>:<rule>` | ``, `` | `cache-gate-unscanned:<owner>/<repo>` | `` and `` | `cache-gate-parse-error:<owner>/<repo>:<file>` | ``.

## Tests authored

| Test | Pins | Tier |
|---|---|---|
| `crates/gridops-core/tests/cache_gate.rs` | | |
| `every_fixture_case_gives_exactly_its_expected_findings` | Brief "Fixture conformance": every case in `fixtures/` gives exactly its `expected.json` findings (rule, file, job, step, order) and no parse error. The fixture directories must equal `expected.json`'s keys, so a missing case fails. All mismatches are reported together. | unit (pure public API) |
| `each_finding_renders_its_rules_message` | Brief "Message format", reading 2. The template comes from `rules.md` at test time, so a re-vendored message is followed automatically. | unit |
| `the_vendored_rule_set_matches_its_pin` | Brief "Pin": recomputes `find fixtures expected.json rules.md -type f \| LC_ALL=C sort \| xargs sha256sum \| sha256sum` in Rust and compares it with `FIXTURES.sha256`. | unit |
| `an_unparsable_file_is_a_parse_error_and_the_other_files_are_still_checked` | Brief "Parse error", Required 1: an invalid YAML workflow and a non-UTF-8 `action.yml` each give one `ParseError`; the valid file's CG1 is still found. | unit |
| `a_stored_finding_is_a_warning_keyed_by_repository_file_job_step_and_rule` | (d), A's warnings 1 and 2: reading 3's finding row | unit |
| `a_repository_that_could_not_be_scanned_is_one_info_concern` | Required 3, (d): the unscanned row | unit |
| `a_parse_error_row_is_a_concern_of_its_own` | A's warning 3: the parse-error row | unit |
| `the_cache_gate_and_its_concerns_are_documented` | Required 5, (d) Live-table rows: reading 10, via `include_str!` as #323 and #327 did | unit |
| `crates/gridops-reconciler/src/cache_gate_scan_tests.rs` | | |
| `a_scan_stores_a_finding_that_maps_to_a_concern_and_a_clean_repository_has_none` | Amended "Scan" test 1:<br>- A (`bad-ungated-cache`) stores exactly one row (CG1, build, step 1, the checker's own message, `first_seen_at` = now) and maps to exactly one concern, with A's key;<br>- B (`good-gated-setup-node`) and a README-only repository are scanned with no rows;<br>- only the 30-day GridOps set is requested (reading 6);<br>- no minted token, JWT or PEM line of the key is in any stored row or the TRACE log. | integration (real SQLite, stand-in GitHub over HTTP) |
| `a_finding_keeps_its_first_sighting_and_clears_once_fixed` | Required 3 "clears", (d) `since`: a second scan a day later keeps `first_seen_at` and moves `scanned_at`; after A is fixed, the row and the concern are gone. | integration |
| `a_repository_that_left_the_30_day_set_loses_its_rows` | (a) "deletes repositories that have left the 30-day set": a repository whose last job was 40 days ago loses its seeded rows and is never requested. | integration |
| `an_unparsable_workflow_is_a_parse_error_row_and_the_rest_is_still_checked` | Required 1 / A's warning 3 at the table: a `parse-error` row (NULL job and step, a message) beside the CG1 row; the outcome is still `scanned`; both keys map. | integration |
| `an_unreadable_repository_is_could_not_scan_never_a_pass` | Amended "Scan" test 3 (404, refused mint) plus "App not installed" and a plain 403, reading 8. Each is unscanned with a reason and no findings, and maps to one `cache-gate-unscanned:` concern. The pass is `Finished`, and B is still scanned. On a second scan, `unscanned_since` is kept. Once the repository is readable, its row is `scanned` and the concern is gone. | integration |
| `a_rate_limit_stops_the_pass_and_is_could_not_scan` | Required 2 "stop on a rate-limit response", amended "Scan" test 3. Run for the primary limit (403, remaining 0) and a secondary one (429 + `retry-after`). Each run checks:<br>- the pass is `RateLimited`;<br>- no repository is started after the first limited answer;<br>- every repository that was limited is unscanned, with a reason that mentions "rate limit". | integration |
| `with_no_github_app_credential_the_scan_is_off_with_one_log_line` | The amended Settings test, reading 5 `Off`. It first checks that `GITHUB_APP_ID` and `GITHUB_APP_PRIVATE_KEY` are unset in the test environment. | integration |
| `crates/gridops-api/src/fleet/health_live_cache_gate_tests.rs` | | |
| `the_live_concerns_are_the_latest_cache_gate_scan_mapped` | (c), reading 9. It seeds one scanned repository with a CG2 row and a parse-error row, and one unscanned repository. `collect_live`'s `cache-gate*` concerns must equal `concerns()` of the same rows. After the repository is deleted, its concern is gone. | integration (`collect_live` on a seeded DB, as `health_live_contract_tests` does) |

**Why these tiers.**
- The checker, the messages, the pin and the mapping are pure functions, so they are unit tests.
- The scan's behaviour lives in how the reconciler, the database and GitHub's answers interleave (tokens, status codes, rate-limit headers, the transaction that carries `first_seen_at`). That needs one integration tier with a real SQLite and an HTTP stand-in, on the pattern of `start_tests` and `jit_conflict_tests`.
- `collect_live` is tested where its other contract tests are.
- No test repeats another's assertion at a costlier tier. The scan tests compare the stored message with `check()`'s, rather than with the template again. The API test compares with `concerns()`, rather than re-asserting keys and severities.

**Test wiring (test-only lines in two production files):**
- `crates/gridops-reconciler/src/main.rs` gains `#[cfg(test)] mod cache_gate_scan_tests;`.
- `crates/gridops-api/src/fleet/mod.rs` gains `#[cfg(test)] mod health_live_cache_gate_tests;`.

There are no new dependencies. The reconciler tests use its existing dev-deps (`axum`, `rsa`) and deps (`base64`, `chrono`, `tracing-subscriber`). The API test needs only existing deps.

**Harness notes.**
- The stand-in GitHub (`StandIn` in the reconciler test) records every request in order, with the repository it concerns and the status it got. It also records any request it turned down as the scan's mistake: a wrong body, a token minted for another repository, a ref other than `main`, an endpoint it doesn't serve. `assert_no_problems` prints that list, so a failing test shows F what was asked.
- Each harness generates a 2048-bit RSA key (about 1 to 3 s in a debug build). The 7 scan tests take about 9 to 13 s together.
- The log capture follows `tart_outage_tests::logged_pass`: a scoped subscriber, plus a process-wide sink subscriber at INFO so that callsite interest stays live while tests run in parallel.

## RED confirmation

**On the tree as committed** (0d1267f plus these files), the three test targets do not compile. Every error is a #344 API that does not exist yet, and nothing else. This was run after touching the worktree's sources, so the scratch builds below (same target dir) could not pass as fresh:

```
$ cargo test -p gridops-core --test cache_gate --locked --no-run
error[E0432]: unresolved import `gridops_core::cache_gate`
error: could not compile `gridops-core` (test "cache_gate") due to 1 previous error
$ cargo test -p gridops-reconciler --bin gridops-reconciler --locked --no-run
error[E0432]: unresolved import `gridops_core::cache_gate`
error[E0432]: unresolved import `crate::cache_gate_scan`
error: could not compile `gridops-reconciler` (bin "gridops-reconciler" test) due to 2 previous errors
$ cargo test -p gridops-api --bin gridops-api --locked --no-run
error[E0432]: unresolved import `gridops_core::cache_gate`
error: could not compile `gridops-api` (bin "gridops-api" test) due to 1 previous error
```

`cargo test -p gridops-core --lib --no-run` still builds. The non-test builds are unaffected: both mod lines are `#[cfg(test)]`. Until F adds the modules, the reconciler's and the API binary's existing unit tests are blocked by the same compile errors. That is expected for test-first Rust.

`rustfmt --edition 2024 --check` is clean on the three new files. `cargo clippy --all-targets` reports nothing in them. That was checked on the stub copy below; the only warnings were toolchain `unused async` lints in pre-existing files.

**Behavioural RED.** A compile error alone proves only that the API is missing. To show that each test fails on its behaviour, I ran the suites on a scratch copy of the tree under `/tmp` (since removed). It differs only in having the API as no-op stubs, plus migration 0060 with the reading-4 schema:
- `check` returns an empty `Report`;
- `concerns` returns nothing;
- `scan_once` returns `Ok(ScanPass::Finished)` and does nothing;
- `collect_live` is unchanged.

| Test | Failing output (verbatim) | Why it is the right reason |
|---|---|---|
| fixture conformance | `10 of 17 cases differ from expected.json:` … `bad-ungated-cache: expected [Expected { file: ".github/workflows/ci.yml", job: "build", step: 1, rule: "CG1" }] got []` | No checker. The 7 good cases already pass (no findings), so only the bad ones differ. |
| messages | `Error: only 0 findings were rendered` | No findings to render. A wrong message fails separately (see mutations). |
| parse error | `assertion left == right failed: the parsable file's finding is still reported  left: []  right: [Expected { … "CG1" }]` | No checker. |
| mapping ×3 | `one concern per finding: [] left: 0 right: 2` / `left: 0 right: 1` (twice) | The mapping is empty. |
| docs | `the section does not mention "CG1"` | Not documented yet. |
| pin | **passes** | Correct: it guards the vendored copy that is already in the branch. Its RED is shown by mutation: one byte added to a fixture gives `the vendored cache-gate rule set drifted from FIXTURES.sha256; re-vendor it …`. |
| scan: finding and clean | `only the repositories with a job on a GridOps runner in the last 30 days are scanned: left: {} right: {"acme/a", "acme/b", "acme/plain"}` | Nothing was read. |
| first sighting / clears | `assertion left == right failed: [] left: 0 right: 1` (A's row after two scans) | Nothing stored. |
| left the 30-day set | `left: Some(("scanned", 1795320666678, None, None)) right: None` | The stale repository's row is still there. |
| parse error at the table | `left: None right: Some("scanned")` | No row. |
| unreadable | `Error: acme/forbidden has no scan row` | No could-not-scan row: silence. |
| rate limit | `Primary: Finished` | The pass did not stop or report the limit. |
| off | `Finished` | Not off without a credential. |
| API `collect_live` | `assertion left == right failed: [] left: 0 right: 3` with the stub mapping; with a real mapping and `collect_live` unchanged: `assertion left == right failed` (live has no cache-gate concerns) | The table is not read. |

Totals on the stub tree: core 1 passed (the pin) and 7 failed; reconciler 183 passed (every existing test) and 7 failed; API 196 passed (every existing test, 4 ignored as before) and 1 failed.

## The GREEN path, checked (so the RED is achievable)

A RED that no correct implementation can pass is not a contract. On the scratch copy I put in a throwaway prototype:
- a real `concerns()`;
- an *oracle* `check()` that looks the input up among the fixture trees and renders the `rules.md` messages (there is no YAML crate offline, so this proves the harness, not a checker);
- a sequential `scan_once` (credential as `installation_token` resolves it, `scoped_installation_token`, a status-aware GET with the rate-limit test, the contents API, one transaction per repository that carries `first_seen_at` and `unscanned_since`, stale-row deletion);
- the `collect_live` read.

All 17 new tests passed. The 7 scan tests passed **3 times in a row** (8.6 to 13.5 s). The core tests passed once the docs were written as reading 10 says.

The run found one bug, in my stand-in, which I fixed: it treated the uninstalled installation as installed because a repository was registered under it. It now keeps an explicit set of installations the App is on.

Each mutation of that prototype is caught by its own test:

| Mutation | Test | Failure |
|---|---|---|
| `first_seen_at` reset each scan | first sighting | `the first sighting is kept` |
| rate limit does not stop the pass | rate limit | `Primary: Finished` |
| every 403 is a rate limit | unreadable | `a 404 or 403 is not a rate limit: RateLimited` |
| a 404 repository reads as empty (scanned) | unreadable | `acme/gone: ("scanned", …)` |
| `unscanned_since` not kept | unreadable | `unscanned_since is kept while it still can't be read` |
| a rate-limited repository gets no row | rate limit | `acme/r1 is could-not-scan for the rate limit: None` |
| the token asks for `contents` and `metadata` | finding and clean | `the stand-in GitHub turned requests down:` |
| no 30-day bound | left the set | `assertion left == right failed` (row kept) |
| any job's repository counts, not only GridOps runners | finding and clean | `only the repositories with a job on a GridOps runner …` |
| token logged at debug | finding and clean | `a token, JWT or key line was logged` (re-checked after the sink was set to INFO) |
| off logs nothing / logs two lines | off | `one log line: []` / `one log line: [ …` |
| parse errors not stored | parse error at the table | `assertion left == right failed` |
| `collect_live` without the read / ignores unscanned rows | API | `assertion left == right failed` |
| CG1 `<cache>` left literal | messages | `bad-composite-action CG1:` … |
| unscanned is a warning | unscanned mapping | `assertion left == right failed` |
| finding key without the step | finding mapping | `expected one concern keyed cache-gate:acme/widgets:.github/workflows/ci.yml:build:1:CG1, got 0` |
| detail is not the stored message | finding mapping | `assertion left == right failed` |
| findings in reverse order | conformance | `1 of 17 cases differ from expected.json` (`bad-yaml-extension`) |
| a fixture byte changed | pin | `drifted from FIXTURES.sha256` |

## Not pinned here, and why

- **The daily schedule and its jitter**, with the state in `settings` (A's warning 3, the worker spawned in `main()`). No test drives the worker loop; it is structural, so A-dup and S check it. The behaviour the worker depends on is pinned: `RateLimited` means stop and resume, `Off` means log and do nothing.
- **The per-repository timeout.** A hung stand-in would need a timeout value to test against, and the brief gives none. A-dup checks that one exists.
- **"Small concurrency".** The stop rule is checked with concurrency in mind: no repository is *started* after the first limited answer. A pass that launched all 4 repositories at once would still pass it.
- **A's warning 4** (one shared credential helper; a rate-limited *mint*). This is structural. With `post` as it is, a rate-limited mint is a could-not-scan; the tests limit reads only.
- **A's warnings 5 and 6** (concern order; stale rows when the scan is off): product choices for O.
- **The YAML crate** (an order-preserving crate in `[workspace.dependencies]`, no regex over raw text): structural. The fixtures make a regex matcher fail anyway (`bad-yaml-extension`'s flow mapping and quoted `uses`).
- **"Production settings: none new"** and the PR body: O's PR step.
- **The 2 s compute budget** of `collect_live`: the read is one bounded query over a table of one row per repository. No timing test was added; the existing `the_live_read_over_a_week_of_jobs…` tests still cover the slow-statement rule for the rest of `collect_live`.
- **Evidence appendix:** a Phase 6 duty. These tests rely on unchanged code in a few places:
  - `testdata::seed_fleet` (installation `acme`, repository `acme/app` with no jobs);
  - `connect_database_path` turning `foreign_keys` on (the cascade);
  - `api_request`'s `bearer_auth`.

  These get `evidence.md` entries at Phase 6 if they are still outside the diff.

## For O

- **CG1's `<cache>` slot is unspecified in `rules.md`** for steps with no `cache` input (`actions/cache`, setup-go's default). The test pins the step's own `cache` value where there is one, and leaves the slot open otherwise. If playbook means something else (for example, the literal `<cache>`), the rule should say so in playbook and then be re-vendored. Part (b) will meet the same question.
- The tests adopt A's warnings 1 to 3 as A recommended. If O wants them otherwise, the core mapping and scan tests change with them.

## Ready for F

Confirmed: the RED is valid. Every test fails, or fails to compile, only for the missing #344 behaviour. The pin is the one exception: it passes as a guard and catches drift. The GREEN path was shown to be reachable on a prototype. F may implement against these tests.
