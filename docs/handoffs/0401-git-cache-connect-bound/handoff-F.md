# Handoff-F: Phase 6 - git-cache: bound connection setup to GitHub and retry on a new connection (#401)

**Date:** 2026-12-22
**Branch:** issue-401-git-cache-connect-bound
**Issue:** #401

## What was done

- `crates/gridops-host-agent/src/git_cache/connect.rs` (new): the connect-only retry for the cache's own requests
  (`retried`), and the reader that follows a `git fetch`'s connection through git's HTTP trace (`SetUp`).
- `crates/gridops-host-agent/src/git_cache/mod.rs`: `DEFAULT_CONNECT_BOUND` (10 s), `Config::with_connect_bound`, and
  the wiring.
- `crates/gridops-host-agent/src/git_cache/store.rs`: the refresh's and warm-up's `git fetch` is given up at the bound,
  with its helpers, and started again at once; the log says how many connection attempts a refresh took.
- `crates/gridops-host-agent/src/git_cache/proxy.rs`: the bound replaces 30 s, and every request (authorization check,
  listing, both pass-through paths) is asked again when it got no connection.
- `crates/gridops-host-agent/src/git_cache/app.rs`: the same for the App token's mint.
- `docs/fleet-agent.md`, `CHANGELOG.md`: the behaviour and the log lines.

## Design decisions

- **A probe on git's progress, not a relay.** The brief allowed either. git writes its HTTP trace to its stderr
  (`GIT_TRACE_CURL=2`); the connection counts as set up when the trace shows a request line that is not a `CONNECT`.
  git still makes the connection, so the host's proxy variables, `NO_PROXY` and the upstream CA work unchanged, TLS stays
  end to end, and nothing new listens. A relay would have had to do its own proxy handling and listen on loopback.
- **The trace and credentials.** The trace carries headers, no data (`GIT_TRACE_CURL_NO_DATA`), and git redacts
  `Authorization`. It is read line by line in memory; trace lines are dropped, so they reach no log or error text.
- **A git that traces nothing is never cut.** The clock starts at the first trace line, so an unexpected git falls back
  to today's behaviour.
- **A later connection is bounded too.** If GitHub closes the connection and git opens another, the clock starts again. A
  hang there restarts the `git fetch`, which repeats its small `info/refs`, as the existing retries do.
- **The process group is killed, not only `git`.** Killing `git` alone left `git-remote-https` running on the hung
  connection (seen by hand). `native.rs` already kills groups with `kill`, so there is no new dependency.
- **Hung connections do not use up the retry waits.** One attempt keeps trying new connections for up to 300 s, what
  libcurl gave a single one, then counts as failed. So with every connection hanging, the job goes to GitHub at the limit.
- **Three connections per request of the proxy and the App:** 3 x 10 s is the 30 s one connection had before, and fits
  the existing 60 s limits.
- **The retry is around the request, not in reqwest's connector.** Its connector layer takes a request type that cannot be
  cloned. `reqwest::Error::is_connect` is true only for a failure to connect. A streamed body (a push) is shared between
  the attempts, so it can be sent on the next connection: an attempt that got none has read nothing of it.

## Reuse / extend-vs-new

Extended: `Store::fetch` and its retry loop, `command()`, `Proxy`, `Token` and `Config`. `git()` and the new `git_fetch`
share `feed`. `connect.rs` is new because `store.rs`, `proxy.rs` and `app.rs` all use it. The brief has no Reuse map.

## Architecture notes for A

One new private module, one new public constant and one new public `Config` method. No new dependency, schema or
protocol change, and no new listener. The change is 5 source files and 2 documents, slightly over the scope cap's 6; I did
not propose a split because the operator's comment sets this scope and asks for one PR.

## Deviations from spec / wireframe

None. No UI.

## Tier 1 self-check (incl. tests now GREEN)

With `CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2`, under the run's build environment and process guard:

- `cargo test -p gridops-host-agent --test git_cache`:
  `test result: ok. 65 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 116.01s` (one run; T's nine and
  the 56 from before).
- `cargo test -p gridops-host-agent --lib git_cache`: `test result: ok. 13 passed; 0 failed`.
- `cargo fmt --all --check`: clean.
- `cargo clippy -p gridops-host-agent --all-targets`: five `unused async` warnings, in `src/helper.rs`, `src/native.rs` and
  `tests/dispatch.rs`, none of them files this change touches.
- Not run: the rest of the crate's tests, the workspace's, and the agent itself.

The machine was GREEN when the integration tests started. It had gone back to YELLOW when the format, clippy and unit
test command started; that command printed the state but did not stop on it, so it ran against the pause rule.

## Evidence appendix

`docs/handoffs/0401-git-cache-connect-bound/evidence.md`

## Tests that look wrong (for T)

None. The `ConnectBound` trait in the test file can go now that `Config::with_connect_bound` exists.

For the tests T left to this phase: there is no relay, so its isolation tests do not apply, and `NO_PROXY` is handled by
git and reqwest as before. Not covered by a test: a streamed body (a push) whose first connection hangs, a second
connection that hangs in the middle of a `git fetch`, no `git-remote-https` left after one is given up, and the 300 s end
of an attempt.

## Known issues

- The high-loss host's criterion (no refresh near 300 s, far fewer fetches passed on) needs a deployment to measure. When
  every connection hangs, a refresh still runs for minutes in the background before it fails, as today.
- The probe depends on the text of git's trace (`=> Send header: `) and, for a later connection only, libcurl's
  `Trying `. It was run here with git 2.53.0 and libcurl 8.18.0, not with the 2.43 the brief names.
- The attempts logged count `git fetch` starts. A second connection opened inside one `git fetch` is not counted.

## Files changed

- `crates/gridops-host-agent/src/git_cache/connect.rs` (new)
- `crates/gridops-host-agent/src/git_cache/mod.rs`
- `crates/gridops-host-agent/src/git_cache/store.rs`
- `crates/gridops-host-agent/src/git_cache/proxy.rs`
- `crates/gridops-host-agent/src/git_cache/app.rs`
- `docs/fleet-agent.md`
- `CHANGELOG.md`
