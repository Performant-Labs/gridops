# Brief: #344 (a): GridOps daily cache-gate scan and its docs

Title (Conventional Commit): feat(reconciler): daily cache-gate scan of the workflows of repositories running on GridOps

Issue: #344 (epic #346), part (a). Part (b), the playbook checker, runs as a separate pipeline in the playbook repo against the **same** rule set and fixtures. Rigor: in-session (operator). The PR says "Part of #344"; it does **not** close #344 (`--closing` refs).

## Why
On GridOps hosts with the host package cache on (`GRIDOPS_HOST_CACHE=on`), a GitHub Actions cache save costs 13–26 minutes on a high-loss link, against seconds elsewhere. setup-node v5+ also turns its npm cache on by itself when `package-manager-cache` is left out. The 2026-12-11 sweep fixed every repository by hand. This scan catches a repository that regresses, or a new one.

## The shared rule set (already in this branch; do not edit it here)
`testdata/cache-gate/` is a byte-identical vendored copy of playbook's canonical `workflow/cache-gate/`:
- `rules.md`: the rule list CG1–CG3, the terms, and the exact messages;
- `fixtures/<case>/`: repository trees, 7 good and 10 bad;
- `expected.json`: each case's exact findings `{file, job, step, rule}`;
- `FIXTURES.sha256` + `FIXTURES.md`: the pin and how it's computed.

**Do not change the rules or fixtures in this repo.** If a fixture or rule looks wrong, stop and report it to O; it changes in playbook first and is then re-vendored.

## Required behaviour
1. **Checker module.** A pure Rust module (no I/O, no Docker, no network) implementing `rules.md` exactly.
   - Input: a set of `(path, bytes)` workflow and action files. Output: the sorted findings with the rule id and the exact message format from `rules.md`.
   - Files are parsed as YAML with a real YAML parser (add one; prefer a maintained crate) and never matched with regexes over raw text.
   - An unparsable file yields a distinct `parse error` result for that file, not a crash and not silence.
   - Place it where the reconciler (or wherever the scan runs) can use it. Record the choice in `decisions.md`.
2. **Daily scan.** Once a day (jittered; not on every reconcile pass), production lists every repository that had a job on a GridOps runner in the last 30 days. Use the existing tables that record runs, jobs and placements; find the right one.
   - For each repository, it reads `.github/workflows/*.yml|yaml` and `.github/actions/**/action.yml|yaml` from the default branch through the GitHub contents API, using the git-cache GitHub App (contents read-only), as the host agent's git cache does.
   - It runs the checker.
   - Rate-limit friendly: sequential or small concurrency, stop on a rate-limit response and resume next day, with a per-repository timeout.
3. **Fleet-health concern.** Each finding raises (or keeps) a fleet-health concern naming the repository, file, job, step and rule, with the rule's message as the fix. Use the existing `fleet_health` `Concern` / `ConcernSubject` machinery in `crates/gridops-core/src/fleet_health/`, adding a subject or kind if needed.
   - A concern clears when a later scan no longer finds it.
   - A repository that can't be read (404, App not installed, rate limit) raises one "could not scan" concern for that repository, not a false pass.
4. **The App key in production.** If the API or reconciler doesn't already hold an App credential with contents read, add settings for it: the App id, the installation id, and the private key as a **file path** (never the key in an env var or the DB), mirroring the host agent's `GRIDOPS_AGENT_GIT_CACHE_APP_*` settings.
   - With the settings absent, the scan is off and logs one line saying so. It is not an error.
   - **List the exact setting names in the PR body under "Production settings"**; the coordinator installs the key. Never log, print or store the key's content.
5. **Docs.** A "Package caches on GridOps hosts" section in `docs/` (the fleet or operations doc; find the right one). It covers why the cache is gated, the one-step gate (the detect step plus the gated `cache:` / `package-manager-cache:` / `if:`), the rules CG1–CG3 with a link to playbook's `workflow/cache-gate/rules.md`, how the daily scan reports, and how to turn it on (the settings).
6. Everything else unchanged.

## Tests (T writes them first; RED before F)
- **Fixture conformance:** for every case in `testdata/cache-gate/fixtures/`, the checker's findings equal `expected.json` exactly (rule, file, job, step, order). Run every case; a missing case fails.
- **Message format:** each finding renders the exact message template from `rules.md`.
- **Pin:** a test recomputes `FIXTURES.sha256` as `FIXTURES.md` describes and fails if the vendored copy drifted.
- **Parse error:** an unparsable workflow yields the parse-error result.
- **Scan:** with a stand-in GitHub contents API serving `bad-ungated-cache`'s tree for repository A and `good-gated-setup-node`'s for B:
  - A raises a concern naming the file and rule, and B raises none;
  - a later scan where A is fixed clears the concern;
  - a 404 or rate limit yields "could not scan", not a pass.
- **Settings:** the scan is off, with one log line, when the App settings are absent.
- Existing tests unchanged and green.

## Done when (after deploy, verified by the orchestrator)
A planted bad workflow in a test repository raises the concern in production, and the docs are published. The playbook side's CI failing on the same planted workflow is part (b)'s done-when.

## Public repo
gridops is public. Don't name hosts, tailnets, runners or links in code, commits or docs. Say "a high-loss host" or "production".
