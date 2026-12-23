# [fix(git-cache): give up a hung connection to GitHub after about 10 s and retry on a new one](https://github.com/Performant-Labs/gridops/issues/401)

Part of #346.

## Problem
On the high-loss host some connections to GitHub hang while they are being set up, and a fresh connection usually works at once. The git cache waits for the hung one for libcurl's default 300 s, because `http.lowSpeedLimit`/`http.lowSpeedTime` did not end these attempts. Meanwhile every job that needs that refresh reaches the request limit (60 s) and is passed to GitHub for its whole fetch, up to about 480 MB on a 16 Mbit/s link.

Measured on the host, 2026-12-22:

- 200 refreshes of the busiest mirrors since 2026-12-21 02:55 MST: p50 1.0 s, p90 5.1 s, but 10 took over 60 s, and 8 of those took 303-311 s. Where the log shows the retry, it finished within seconds (`Connection timed out after 300003 milliseconds`, then fetched 2.8 s later).
- 36 fetches reached the request limit in that time and 30 were logged as passed to GitHub.
- 400 test requests to github.com, 10 s limit per step: 38 hung (30 in the TLS handshake, 8 in connect). An immediate second try worked for 30 of the 38, within about 6 s; 8 hung again. registry.npmjs.org: 12 of 200 hung, 11 worked on the second try.
- 20 of 657 sampled checkouts on the host took over 5 minutes, about 6.3 runner-hours over the other hosts' median.

## Change wanted
Bound connection setup (TCP connect plus TLS handshake) for what the git cache asks of GitHub, and try again on a new connection:

1. A refresh's or warm-up's `git fetch` whose connection is not set up within about 10 s is given up and tried again on a new connection, several times, within the existing overall limit. A transfer that is already moving is never cut by this: `http.lowSpeed*` stays the guard for it.
2. The proxy's own requests (`info/refs`, the authorization check, a fetch passed through, the App token, the warm-up's listing) use the same bound instead of 30 s, and retry a failure to connect. Only failures before a request was sent are retried this way, so nothing is sent twice.
3. The log says how many connection attempts a refresh needed.

git has no setting for the connect timeout, so the implementation has to choose how to bound it (for example, a small in-process CONNECT relay used only by the cache's own `git fetch`, or a probe on its progress). TLS verification must stay end to end, and credentials must stay out of arguments, files and logs, as now.

## Done when
- A test with a stand-in GitHub that accepts a connection and never answers the handshake: the refresh succeeds on the next connection, and the waiting job is served from the mirror, well inside the request limit.
- The same for a connect that never completes.
- A slow transfer that keeps moving for longer than the bound is not cut.
- When every attempt hangs, the behaviour is today's: the job goes to GitHub at the limit.
- `docs/fleet-agent.md` describes it.
- On the high-loss host, over a busy day: no refresh near 300 s, and the count of fetches passed to GitHub for the request limit falls well below the 30 above.

## Comments from the issue thread

### Comment 1, 2026-12-22 17:47:20 MST (Baja)

## Operator's points for the plan and the tests (2026-12-22)

These are part of the acceptance criteria for this issue.

### Points to settle in the plan
- git 2.43 has no connect-timeout setting, and libcurl's default of 300 s covers TCP connect **and** the TLS handshake. In the field most hangs were in the handshake, after TCP had connected. A bound on TCP connect alone does not fix this.
- A host's existing `http.proxy` or proxy environment variable, and the test stand-in's own upstream and CA, must keep working.
- If a relay is used, it is for the cache's own `git fetch` only: bound to loopback, not reachable from job containers, forwarding only to the configured upstream, and it never sees plaintext (TLS stays end to end).

### Tests must use the real path
Real `git` and real sockets against a stand-in GitHub; no mocked clock and no mocked git:
1. The stand-in accepts TCP and never answers the TLS handshake on the first connection, then behaves: the refresh succeeds on a new connection after the bound, and the waiting job is served from the mirror. Assert the elapsed time and the number of connections.
2. The same when the connection itself is never completed.
3. A slow transfer that keeps moving for longer than the bound is not cut and is not retried.
4. Every attempt hangs: the job is passed to GitHub at the request limit, as today.
5. A request that was already sent is not sent twice because of this change.

Tests may shorten the bound through configuration; also assert the production default (10-15 s).

### Scope and load
- Code: `crates/gridops-host-agent/src/git_cache/` (`store.rs` runs the refresh's `git fetch` with `stall_config` and the retry loop; `proxy.rs`, `app.rs` and `warm.rs` hold the reqwest clients). Tests: `crates/gridops-host-agent/tests/git_cache.rs`. Docs: `docs/fleet-agent.md`. Touch only what this issue needs.
- The build machine is shared with CI runners: build with `CARGO_BUILD_JOBS=2` and `RUST_TEST_THREADS=2`, never set `CARGO_TARGET_DIR`, no stress or load loops and no repeated full-suite runs to look for flakes. While working, run only the host-agent crate's git cache tests; run the full configured suite only where the pipeline requires it.

### Comment 2, 2026-12-22 17:47:24 MST (Baja)

RUN STARTED 2026-12-22 17:47 MST (Baja). Aftersight claude-pipeline, rigor single-review, uiSurface false, branch `issue-401-git-cache-connect-bound`. One run, one PR.

### Comment 3, 2026-12-22 17:49:45 MST (Baja)

BLOCKED 2026-12-22 17:49 MST (Baja). The pipeline stopped in Preflight:

```
{"stopped":"deps-install-failed","reason":"the deps-ensure step did not run the release program","phase":"Preflight","command":null,"hint":"Read the log (none) and the tail. Fix what the reason names. Then re-invoke the pipeline with the same arguments as this run (repoPath, issueNumber, briefPath, uiSurface, rigor) and no resume argument: the run repeats the step. Never resumeAtPhase, never resumeFromRunId."}
```

Cause, from the step's own answer: `Not run: ~/.machine-state reads YELLOW (fresh, stood_down=1); the global CLAUDE.md rule forbids starting new local builds/installs until GREEN.` The machine's load monitor went YELLOW at 17:48 MST, about a minute after the run started. It was GREEN at 17:46.

Nothing was built and no code changed. The worktree and branch `issue-401-git-cache-connect-bound` are still at origin/master. The run's row is still open on the server, so the same arguments resume it.

Before a re-run:
- Pre-flight also reported `git hooks wired: fail` (no `core.hooksPath`, and the repo has no hooks directory). The project sets `gitHooks.required: false`, so this row is not what stopped the run.
- The run's build-env step names its own cargo target dir (`~/.cache/cargo-target-wt-0401-…`). Your brief said never to set `CARGO_TARGET_DIR`; the pipeline sets it itself. Please confirm that's acceptable.

Waiting for the operator.

## Source material read

- crates/gridops-host-agent/src/git_cache/mod.rs
- crates/gridops-host-agent/src/git_cache/store.rs
- crates/gridops-host-agent/src/git_cache/proxy.rs
- crates/gridops-host-agent/src/git_cache/app.rs
- crates/gridops-host-agent/src/git_cache/warm.rs
- crates/gridops-host-agent/src/git_cache/tls.rs
- crates/gridops-host-agent/src/git_cache/protocol.rs
- crates/gridops-host-agent/src/git_cache/maintenance.rs
- crates/gridops-host-agent/tests/git_cache.rs
- docs/fleet-agent.md
