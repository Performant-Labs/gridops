# Handoff-A: Phase 3 - #344 (a) GridOps daily cache-gate scan and its docs  (up-front plan review, round 2)

**Date:** 2026-12-12
**Branch:** feat/344-cache-gate-scan (head a8103bd)
**Brief reviewed:** docs/handoffs/0344-cache-gate-scan/brief.md (with the "Amendment after A's plan review" section)   **Reuse map:** none (no `survey.md`; the Reuse baseline at the end stands in for it, and Phase 7 checks against it)   **Wireframe:** N/A (the only UI surface is the existing Areas of concern list)
**Verdict:** PASS

## Summary

PASS. The amendment resolves both round-1 blocks:

- **Credential.** The scan now reuses the reconciler's GridOps App. It mints a token per repository, scoped to `{"contents":"read"}`, through `GitHubClient::scoped_installation_token`. There is no second App loader and there are no new settings.
- **Concern seam.** The scan follows the snapshot/rollup seam: the reconciler writes a latest-scan table, core holds a pure rows-to-`Concern` mapping, and `collect_live` adds the concerns. Keys, severity, `ConcernSubject::Fleet`, `link: None`, `since` and the design-doc rows are all named.

The amendment also adopts the five round-1 warnings. I checked each claim against the code and they hold:

- `scoped_installation_token(installation_id, app_id, key, repository, permissions)` at `crates/gridops-core/src/github.rs:254` takes the repository's name. `maybe_sync_github` selects `repo.installation_id` and `repo.name`.
- Credential resolution follows `installation_token` (`main.rs:4058`): runtime secret first, then `Config`, and `None` when either part is missing.
- The next free migration number is 0060. No remote branch uses 0060.
- `Severity::{Warning, Info}` exist. The zod `concernSchema` accepts `link: null` and `{kind: "fleet"}`.
- The Live table is in `docs/design/fleet-health.md` at line 414.
- `docs/fleet-agent.md` "Skipping a workflow's own dependency cache" is at line 969.

Six warnings remain. They are gaps at the new seam that T and F should settle the same way, so I list them below.

### Resolved findings

- **[R-1]** **[B-1]** "The reconciler already holds an App that can read contents." The amendment's Credential section reuses the GridOps App. Each repository gets a token from `scoped_installation_token(repo.installation_id, app_id, key, repo.name, json!({"contents":"read"}))`. The id and key resolve as `installation_token` / `repository_token` resolve them. The new-settings branch of Required 4 is dropped. The Settings test is rewritten for "no GridOps App credential". "Production settings" becomes "none new", plus the operator's Contents-permission check.
- **[R-2]** **[B-2]** "Concerns are derived on every read, never stored." The amendment's Concern seam section covers each part:
  - (a) a migration holding each repository's latest scan and its findings, replaced in one short transaction, with an FK cascade and 30-day pruning;
  - (b) a pure core mapping;
  - (c) one bounded read in `collect_live` within the 2 s budget;
  - (d) the keys, `ConcernSubject::Fleet`, `link: None`, the severity, title, detail and `since`, plus the Live-table rows.

  The Scan tests now observe the table and the mapping.

(The driver could not read the round-1 BLOCK findings, so the labels B-1 and B-2 are findings 1 and 2 of round 1's `handoff-A.md`, commit 3587689.)

## Findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 1 | warn | (a) findings columns "(file, job, step, rule)" and (d) "Detail: the rule's message from `rules.md`" | contract shape (across processes) | **The row can't rebuild every message.** CG1's message has a `<cache>` slot (`testdata/cache-gate/rules.md`, CG1) whose value comes from the step (`npm` in `bad-ungated-cache`), not from the four listed columns. The checker renders the message (the Message format test), but the core mapping only sees the rows. | **Store the checker's rendered message in each findings row** (a `message` column). The core mapping uses it as `detail`, and never re-renders it from the rule id. T's mapping test builds rows with the message. |
| 2 | warn | (a) "A scan replaces a repository's rows" and (d) "`since`: the first sighting, kept across scans" | contract shape | **The listed columns can't keep `since`.** Deleting and reinserting a repository's findings each scan loses the first sighting. Could-not-scan has the same gap: `scanned_at` moves every day, so its `since` would too. | **Give each findings row a `first_seen_at`, and give the repository row a could-not-scan start time.** In the same short transaction, carry them over for findings that are still present: either upsert on `(repository_id, file, job, step, rule)` and delete the rows not in the new set, or read and then reinsert. A fixed finding's row is still gone, as (a) requires. |
| 3 | warn | Required 1 "a distinct `parse error` result for that file, not … silence" against (a)'s outcome "scanned, or could not scan" | contract shape (completeness at the seam) | **A per-file parse error has no slot.** It is neither a CG finding nor an unreadable repository. The table, the key scheme and the Live-table rows have nowhere to put it, so F would drop it (silence) or settle the contract by default. | **Recommendation:** the repository's outcome stays "scanned", so the other files' findings still show. Each unparsable file is a findings row with `rule = 'parse-error'`, `job` / `step` NULL and the parser's message. It maps to `cache-gate-parse-error:<owner>/<repo>:<file>` (warning, or info if O prefers) and gets its own Live-table row. Record the choice in `decisions.md`. |
| 4 | warn | Credential: "resolved exactly as `installation_token` / `repository_token` resolve them" | abstraction level / pattern consistency | **A third copy of the resolution, and a mint that hides rate limits.**<br>- The "runtime secret, then `Config`" resolution is already copied twice: `main.rs:4058-4071` and `agent.rs:521-538`. The scan would make a third copy.<br>- `scoped_installation_token` goes through `self.post`, which turns every non-2xx into a string error (`github.rs:254-269`). A rate-limited mint therefore looks like "mint refused" and becomes a could-not-scan row instead of stopping the pass. | **Credentials:** take the resolution out of `installation_token` into one reconciler helper, e.g. `app_credentials(&Reconciler) -> Result<Option<(String, String)>>`. Use it in `installation_token` and the scan; `repository_token` may use it too. This is a refactor-to-extend inside the reconciler crate, not a drive-by edit.<br><br>**Mint:** if the pass must also stop on a rate-limited *mint*, mint through the new status-aware path. Otherwise state that a rate-limited mint counts as could-not-scan. |
| 5 | warn | (d) "Severity: warning for a finding" with `since` = first sighting | cross-cutting (the shared concern list) | **Old cache-gate findings would crowd out urgent warnings.** `merge_concerns` (`fleet_health/mod.rs:533`) sorts by severity, then dated before undated, then oldest `since` first. The page shows the first five (`docs/design/fleet-health.md` § The page). A few cache-gate findings dated days back would sit above today's `start-failures` / `oldest-queued` / `uncertain` warnings and push them below "Show all N". | **O to decide; no block.** Options:<br>- keep warning, and accept the order;<br>- use info for findings too;<br>- raise one concern per repository ("3 cache-gate findings"), with the file/job/step/rule list in `detail`. This also bounds the number of concerns.<br><br>Record the choice. |
| 6 | warn | Scan off / stopped versus rows already written | cross-cutting (stale derived data) | **Old rows would keep showing.** The API shows whatever the table holds. If the credential is later removed (scan off), or the worker stops, the last findings stay live concerns indefinitely, dated as if still current. | **Pick one, and record it:**<br>- the scan clears the table when it finds the credential absent;<br>- `collect_live` ignores rows whose `scanned_at` is older than a stated age (longer than a rate-limit carry-over, e.g. 3 days);<br>- the "off" state is stated as leaving old rows on purpose. |

## Notes for O

No amendment is required before T. Findings 1-3 settle the columns of the new migration and the input of the pure mapping. T writes RED tests against both, so the most useful thing is a one-line note under the amendment adopting 1 (`message` column), 2 (`first_seen_at` carried over) and 3 (parse-error rows and key). If O leaves them out, F should record the choices in `decisions.md`, and Phase 7 checks them against this table. Findings 5 and 6 are product choices. Finding 4 is for F.

## Patterns referenced

- `crates/gridops-reconciler/src/main.rs`: `maybe_sync_github` (1781), `installation_token` (4058), `runtime_secret` (4107), worker spawns (504-514); `crates/gridops-reconciler/src/agent.rs:521` (`repository_token`).
- `crates/gridops-core/src/github.rs` (`scoped_installation_token` 254, `try_post_empty` 169, `try_delete` 188).
- `crates/gridops-api/src/fleet/health_live.rs` (`collect_live` 62, `oldest-queued` 502-532, the VM-step speed check 838-910) and `crates/gridops-api/src/fleet/health.rs:72` (`COMPUTE_TIMEOUT`).
- `crates/gridops-core/src/fleet_health/mod.rs` (`Severity`, `ConcernSubject`, `Concern`, `merge_concerns`) and `src/features/fleet-health/types.ts` (`concernSchema`).
- `docs/design/fleet-health.md` § Areas of concern (Live table), `docs/fleet-agent.md` § Package cache, and `testdata/cache-gate/{rules.md,expected.json}`.

## Reuse baseline (stands in for the missing Reuse map; Phase 7 checks against it)

| Plan element | Extend / reuse | Not this |
|---|---|---|
| GitHub App credential and token | Reconciler's GridOps App: one shared resolution (runtime secret, then `Config`) and `GitHubClient::scoped_installation_token` with `{"contents":"read"}` | A second App loader (a copy of `git_cache::app_settings`); new App settings; a third pasted copy of the resolution |
| GitHub contents reads | `app.github` (`GitHubClient`), plus one status-aware GET on it like `try_post_empty` / `try_delete` | A separate reqwest client; matching on an error's text |
| Schedule | Its own worker spawned in `main()`, with the jittered next-scan time in a `settings` row | `reconcile()` or `fleet_health_passes::run` |
| Rate-limit stop | `gitlab_poll`'s `Interrupted::RateLimited` shape | Ad hoc retries |
| Repository list | `speed.rs`'s runner-to-placement join plus `maybe_sync_github`'s repository/installation filter, last 30 days | A new notion of "GridOps runner" |
| Scan results | Migration `0060_…`: each repository's latest scan and its findings (with `message` and `first_seen_at`), written by the reconciler in one short transaction per repository | Serialized `Concern`s stored by the reconciler |
| Concerns | Pure mapping in core; added in `collect_live` in one bounded read; `ConcernSubject::Fleet`; `link: None`; Live-table rows in the design doc | A new subject kind; an external URL in `link`; concern rules written inline in the API |
| Checker | Pure module in `gridops-core`, with an order-preserving YAML crate in `[workspace.dependencies]` | Regexes over raw text; a crate outside the workspace table |
| Docs | `docs/fleet-agent.md` § Package cache, "Skipping a workflow's own dependency cache", extended in place; `docs/design/fleet-health.md` Live table | A new parallel section |

## Round 1

Round 1 (commit 3587689) returned BLOCK, on findings 1 (credential parallel path) and 2 (no concern seam), plus five warnings. The amendment resolves both blocks and adopts all five warnings (see Resolved findings above).
