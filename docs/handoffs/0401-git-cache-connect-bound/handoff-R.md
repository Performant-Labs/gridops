# Handoff-R: Phase 8 - git-cache: bound connection setup to GitHub and retry on a new connection (#401)  (combined review)

**Date:** 2026-12-22
**Branch:** issue-401-git-cache-connect-bound
**Issue:** #401
**Diff base:** 872975e   **Diff head:** 830bd8a
**Reuse map:** none (`docs/handoffs/0401-git-cache-connect-bound/brief.md` has no Reuse map)
**Handoff-T reviewed:** `docs/handoffs/0401-git-cache-connect-bound/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0401-git-cache-connect-bound/handoff-F.md`
**Operator-facing report:** none (no UI surface)
**Verdict:** PASS

## Summary

F extended the existing objects (`Store::fetch` and its retry loop, `command()`, `Proxy`, `Token`, `Config`) and built no
parallel path. The one new module, `git_cache/connect.rs`, is shared by the three callers that need the bound. The work
matches the issue and the operator's points, except the host measurement, which needs a deployment. Four warnings, none
of which needs a change before the work lands.

## T precondition

Confirmed: T-green reports no blocking issues (`git_cache` 67 passed, CI's Clippy line clean). The leak-check run stopped
in `gridops-manager`, a crate this diff does not touch, on socket path length; T ran the three remaining packages without
the leak check. Tests were not rerun in this review.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | duplication | warn | `crates/gridops-host-agent/src/git_cache/store.rs:2200` | `kill_group` repeats the `kill -KILL -- -<pid>` process-group kill that `signal` has in `crates/gridops-host-agent/src/native.rs:422`. | Follow-up: one shared process-group kill that both call. |
| 2 | spec | warn | `crates/gridops-host-agent/src/git_cache/connect.rs:144` | The reader relies on git's trace text. A git whose lines do not hold `" http.c:"` (a build that names the file by a relative path, say) is never bounded, and its whole trace (`Authorization` redacted by git) goes into the failed-fetch warning, against "never logs". A git whose trace lines match but whose request line does not would have a working transfer cut after 10 s of silence. No test feeds `follow` an HTTP/2 request line (the stand-in speaks HTTP/1.1) or pins that trace lines stay out of the error text. | Follow-up: a unit test of `follow` (HTTP/2 request line, trace lines dropped, `fatal:` kept), and accept `http.c:` after a `/` as well. |
| 3 | spec | warn | `docs/fleet-agent.md:630` | "three connections in all" lists "anything else passed through". A fetch passed through also has its two earlier retries, so it can open nine. | Follow-up: say three per try. |
| 4 | spec | warn | `crates/gridops-host-agent/tests/git_cache.rs:6478` | `status != 502` accepts any other status, a stand-in 500 included, as "GitHub's answer". The assertions above it do pin that the body arrived whole and once. | Follow-up: compare with the status of the same push sent to the stand-in directly. |

Checked for finding 2 during this review: one `git ls-remote` of a public repository on github.com with the cache's trace
settings (git 2.53.0, HTTP/2). The request lines read `=> Send header: GET … HTTP/2` and `POST … HTTP/2`, which
`sends_request` accepts, and no line lacked the trace prefix. So the current behaviour holds on this git.

## Spec compliance

| Requirement | Compliant | Note |
|---|---|---|
| A refresh's or warm-up's `git fetch` not set up within about 10 s is given up and tried again, several times, within the existing limits | YES | `fetch_connected`: up to 300 s of new connections per attempt, inside the existing retry loop. A later connection of one fetch is bounded too. |
| A moving transfer is never cut | YES | The clock stops at the request line; the stall limit is unchanged. |
| The proxy's requests and the App token use the same bound and retry only a failure to connect | YES | `connect::retried` with `reqwest::Error::is_connect`. Three 10 s connections fit the 60 s check, listing and mint limits. |
| Nothing already sent is sent twice | YES | Only connect errors are retried; a streamed body is unread until a connection exists. |
| The log says how many connection attempts a refresh needed | YES | Success and failure lines. It counts `git fetch` starts, not reconnects inside one (F's known issue). |
| TLS end to end; credentials out of arguments, files and logs | YES | git makes its own connection; the trace is read in memory with `GIT_TRACE_REDACT=1` and no data. See finding 2 for the fallback. |
| A host's proxy and the stand-in's upstream and CA keep working | YES | Proxy variables are untouched and tested. A git-config `http.proxy` never reached the cache's `git` before this change either (`command()` ignores system and global config). |
| Relay restrictions | N/A | No relay, no new listener. |
| Operator tests 1 to 5, and the production default of 10 to 15 s | YES | Real `git` and sockets; the default is measured on a hung connection. |
| `docs/fleet-agent.md` describes it | YES | See finding 3. |
| Host, over a busy day: no refresh near 300 s, far fewer fetches passed on | NOT MEASURED | Needs a deployment. |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No API change. |
| Error handling | PASS | Hung, unanswered and all-hung cases are handled and tested. |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | One duplication warning (finding 1); no drift. |
| Code organization | PASS | `git()` and `git_fetch` share `feed`; the separate runner is justified by the streamed stderr and the process group. |
| Security | PASS | No new listener or dependency; finding 2 is the only log path, and git redacts `Authorization` there. |
| Performance | PASS | Trace lines are read one at a time, without data; at most three connections per request per try. |
| Visual regression | N/A | No UI. |
| Naming consistency | PASS | `with_connect_bound` and `DEFAULT_CONNECT_BOUND` follow the neighbouring `with_*` and `DEFAULT_*` names. |
| Test quality (`testing/test-quality.md` §7) | PASS | Eleven integration tests, one behaviour each, proportionate to the change; T showed by mutation that the three assertions it added can fail. Nothing to delete or merge. See finding 4. |

## Visual diff results

Not applicable: no UI surface.

## Scope check

Delivered exactly the scope: five source files under `git_cache/`, the crate's `git_cache.rs` tests,
`docs/fleet-agent.md` and `CHANGELOG.md`. `warm.rs`, named by the operator, needed no change: a warm-up goes through
`Store`, `Proxy` and `Token`.

## Advisory notes

- The pull request body should say `Refs #401`, not `Closes`, unless the operator accepts closing it before the host
  measurement.
- git 2.43 (the host's) is untried. After deployment, an info line `was not set up within 10s; trying a new one` or an
  attempt count above 1 shows the bound works there.
- `git fetch` now has its own process group. A dropped fetch (agent shutdown) still kills only `git`, as before, and a
  signal sent to the agent's process group no longer reaches the fetch.
- The 300 s end of one attempt has no test (the constant cannot be shortened by configuration).
- The proxy test picks a free port, releases it and binds it again in the rerun process; another process could take it
  in between.
- The retry's debug line (`connect.rs`) does not name the repository or the request.
- F's handoff records that its format, Clippy and unit test command ran while the machine was YELLOW, against the pause
  rule.
