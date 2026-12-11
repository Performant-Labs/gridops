# [#303](https://github.com/Performant-Labs/gridops/issues/303) Git cache: retry a failed bind, refuse 0.0.0.0, bound the maintenance lock, test gzip requests

- Title (Conventional Commit): fix(host-agent): keep retrying the Git cache bind and refuse an unspecified listen address
- Closes (PR body): #303
- Rigor: in-session

The issue body follows, verbatim; it is the spec.

## Problem

The per-machine Git cache (#297, merged in #302) has four gaps found after merge:

1. **A failed bind leaves the cache off until the agent restarts.** If `TcpListener::bind` fails when the agent starts (for example, `docker0` is not up yet after a reboot), `start_git_cache` logs an error and the agent runs without the cache. The lossy host reboots often, and a silently-off cache puts it straight back at 30–45 minutes of job setup.
2. **An unspecified listen address is accepted.** `GRIDOPS_AGENT_GIT_CACHE_LISTEN=0.0.0.0:7878` (which the docs forbid) starts the cache, and every GitHub runner gets `http://0.0.0.0:7878` as its git proxy. Inside a container that address reaches nothing, git does not fall back from an unreachable proxy, and every checkout on the machine fails while the agent logs the cache as up.
3. **Maintenance can stall on one mirror.** `tidy` and `evict` in `git_cache/maintenance.rs` wait for a mirror's exclusive `access` lock with no bound. A runner that stops reading a pack keeps the shared side held, and because `run` goes through mirrors one after another, one such client stalls gc and size-limit eviction for every mirror.
4. **The gzip request path has no test.** `decoded` in `git_cache/proxy.rs` gunzips upload-pack request bodies. Git compresses requests over 1 KiB of `have` lines, so every runner with a long history takes this path. A decode bug would quietly turn the cache off for exactly those runners, because a failed decode passes the request through to GitHub.

## Solution

1. **Retry the bind for as long as the agent runs:** backoff from 1 s, doubling, capped at 60 s, forever, in a background task. Runners created meanwhile get no cache settings, as now: `Handle::is_up()` stays false until the listener is bound. The CA and root setup that must succeed first keep their current behaviour (an error there still means no cache).
2. **Make the state visible in the agent log**, which reaches GridOps through the `LOGS` layer:
   - info when listening: `git cache: listening on <addr>`;
   - warn on a failed attempt: `git cache: cannot listen on <addr> (<error>); retrying in <n> s`. After the first five attempts, log at most once a minute so the log isn't flooded;
   - info when it recovers after failures.

   Leave the heartbeat and host status alone: changing them would change the fleet protocol and the API.
3. **Refuse an unspecified IP** (`0.0.0.0` or `::`) at startup, like the malformed-address case beside it: log an error naming the setting and run without the cache. This is not retried.
4. **Bounded maintenance lock:** `tidy` and `evict` try the exclusive lock with a bound (for example, `tokio::time::timeout` of 30 s). On timeout they skip that mirror for this pass, log at debug, and go on to the next. Eviction picks the next least recently used mirror if it still needs space.
5. **Docs:** in `docs/fleet-agent.md`, one sentence on the retry and its log lines, and one on the refused unspecified address.

## Acceptance criteria

1. A bind that fails first (the address is held by another listener) succeeds once the holder releases it. `is_up()` is false before and true after, and a runner created after recovery gets the `GIT_CONFIG_*` settings (test; use short backoff values injected by the test, not real 60 s waits).
2. The backoff sequence is 1, 2, 4, 8, 16, 32, 60, 60… seconds (unit test on a pure function).
3. `0.0.0.0:7878` and `[::]:7878` are refused, and no cache handle is created (test).
4. While a reader holds a mirror's shared lock, a maintenance pass skips that mirror within the bound and still tidies or evicts another mirror (test with a short injected bound).
5. A gzip-compressed upload-pack `fetch` request is served from the mirror, as the uncompressed one is (end-to-end test, like the existing AC3 tests). A corrupt gzip body passes through to upstream (test).
6. `cargo clippy --workspace --all-targets -- -D warnings` and the workspace tests pass. The docs are updated.

## Scope

Only `crates/gridops-host-agent` (`src/git_cache/`, `src/main.rs`, `tests/git_cache.rs`) and `docs/fleet-agent.md`. Nothing changes in the fleet protocol, the server or `gridops-core`.

## Notes for the implementor

- #302 (the Git cache) is merged on master. `start_git_cache` is in `crates/gridops-host-agent/src/main.rs`; `git_cache::start` and `Handle::is_up()` are in `src/git_cache/mod.rs`; the proxy (with `decoded`) is in `src/git_cache/proxy.rs`; maintenance is in `src/git_cache/maintenance.rs`. The existing end-to-end tests in `tests/git_cache.rs` already run real git, real TLS and `git http-backend`; reuse their fixtures.
- Keep the change small and inside the git_cache module and its `main.rs` wiring: #299 (runner cache) is being implemented in parallel and touches `docker.rs` and `main.rs`.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on.
