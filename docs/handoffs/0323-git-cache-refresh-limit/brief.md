# [#323](https://github.com/Performant-Labs/gridops/issues/323) Bounded Git cache refresh on the request path

- Title (Conventional Commit): fix(host-agent): bound the Git cache refresh a checkout waits on, and keep busy mirrors warm
- Closes (PR body): #323
- Rigor: in-session
- Urgency: TOP. The lossy host runs this cache; a checkout waited 30 minutes on an unbounded refresh today. Keep the change focused; land items 1, 2 and 6 of the design with their tests first in the plan, then 3, 4 and 5.

The issue body follows, verbatim; it is the spec.

## Problem

A job's checkout through the host agent's Git cache waits on the cache's refresh of the mirror, and that wait is effectively unbounded. On a lossy link, one stalled fetch costs a whole job.

**What happened on the lossy host (2026-12-10, times MST; agent 4b0dd31, cache on):**
- aftersight's queue job 149480899780 started a checkout at 1:48 PM.
- The checkout waited while the cache refreshed the aftersight mirror, until the job was cancelled at its 30-minute limit.
- At 2:18:44 PM (21:18:44 UTC) the refresh failed with `RPC failed; curl 56 Recv failure: Connection reset by peer`, and the agent logged that it was passing the fetch to GitHub. By then the job was gone.
- The next refresh fetched a single commit in 245.4 s.
- The lossy host is on a lossy uplink: about 16 Mbit/s with 20–30% packet loss past its LAN.

**Cause in the code:**
- `crates/gridops-host-agent/src/git_cache/store.rs`: `REFRESH_TIMEOUT` is 60 minutes, applied to the refresh on the request path. A request whose wants the mirror lacks waits for the whole refresh.
- Requests that arrive meanwhile wait on the same per-repository `refresh` mutex with no limit.
- So a job waits as long as the slowest fetch from GitHub, up to an hour, longer than any job's own limit. Only after the refresh fails does the fetch pass through.

## Design

1. **Bounded refresh on the request path:**
   - A request waits for a refresh at most `request_refresh_limit`: default 60 s, configurable in the agent's git-cache config.
   - When the limit passes, or the refresh fails sooner, the request is answered at once: passed through to GitHub, as for a miss today. Where the protocol allows it, serve the existing mirror's objects so the client fetches only the missing tip from GitHub; if it doesn't, pass through, which is today's correct fallback.
   - The refresh is not cancelled at the limit: it carries on in the background, still under its own overall limit, so the next request finds the mirror current.
2. **No request waits on another's refresh past the limit.** A request that finds a refresh in flight for its repository waits on it for at most the same limit, then is answered as in item 1. That includes the history fetches that make a mirror whole (`--unshallow`).
3. **Why a one-commit refresh takes 245 s.** Measure the refresh fetch against the lossy host's mirrors (or a local reproduction over a lossy link: `tc netem` loss and delay) and fix what is in our control:
   - protocol v2 (`-c protocol.version=2`) for the refresh;
   - fetching only the requested wants and refs, no `+refs/*` or tag sweep;
   - the negotiation tips sent (`--negotiation-tip` limited to the mirror's want refs and default branch, or `fetch.negotiationAlgorithm=skipping`), since a mirror with many want refs sends many `have` lines;
   - the cost of `pack.useBitmaps=false` / `repack.writeBitmaps=false` (#315) on the server side of a refresh, which should be none: bitmaps affect serving, not fetching;
   - GitHub's side and the link's loss, if that is what it is, recorded with numbers in the PR.
4. **Keep busy mirrors warm:**
   - A background task refreshes each mirror that served a job recently (within a configurable window, default 1 hour), every `warm_interval`: default 3 minutes, configurable, plus jitter.
   - It refreshes the default branch and the refs jobs fetched recently (incremental, no depth), so request-path refreshes are near-empty.
   - On failure, it backs off exponentially up to a cap (e.g. 30 minutes) and resets after a success.
   - It runs under the same per-mirror locks, never blocks a request past item 1's limit, and has no token of its own: it uses the agent's GitHub App installation token if the cache has one, otherwise the most recent job's credential is NOT kept. If there is no usable credential, warm-up is skipped for that mirror and logged once.
5. **Sweep the host agent's blocking network steps** for the same missing or too-long limit: every `git` fetch, `docker pull` (prepare's unconditional pull; #318 also covers it, so coordinate and don't duplicate), HTTP calls to GitHub, Harbor and the GridOps API, the runner download, and the Playwright and package caches. Each one gets a limit sized to what it does and a fallback, or a recorded reason in the PR why it needs none.
6. **Visible:** log and count each request-path refresh that hit the limit, the warm-up runs and their failures, per repository, with durations.

## Acceptance criteria

Each test must fail without the change.
1. **Bounded wait:** with GitHub's side of a refresh held (the test stand-in holds the fetch), a checkout fetch through the cache is answered within the limit plus a small margin, with the same result as a direct fetch from GitHub. The held refresh then completes in the background, and the next fetch is served from the mirror.
2. **Waiting on another request's refresh:** two concurrent fetches of the same missing commit with the refresh held. Both are answered within the limit, and only one refresh ran.
3. **Failure is immediate:** a refresh that fails (connection reset) answers the waiting request at once, not after the limit.
4. **Warm-up:**
   - a mirror used recently is refreshed on the timer;
   - a mirror unused past the window is not;
   - failures back off and a success resets the backoff;
   - no request waits on a warm-up past the limit.
5. **Config:** `request_refresh_limit` and `warm_interval` are read from config, with defaults; documented in `docs/fleet-agent.md`.
6. **Refresh cost:** the PR states what item 3 of the design found, with timings before and after, and the changes it made to the refresh fetch, each with a test of the arguments used.
7. **Sweep:** the PR lists every blocking network step, its limit and fallback, or why it needs none. Each one added has a test.
8. **Checks:** `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` and the workspace tests pass. The git_cache e2e suite passes on git 2.43 (`pl-runner`) and 2.53.

## Notes for the implementor

- Code: `crates/gridops-host-agent/src/git_cache/store.rs` (`REFRESH_TIMEOUT`, the per-repository `refresh` mutex around line 399, `refresh()` around 707, the fetch arguments around 776-800), `proxy.rs` (request handling, pass-through), `maintenance.rs` (the background loop the warm-up can share). Tests: `crates/gridops-host-agent/tests/git_cache.rs`, which already has a GitHub stand-in that can hold fetches (`slow` commits) and `hold_pack_making`.
- #315 (bitmaps off, background verify) is on master as 1e860a3: keep its behaviour, including the verify running off the request path.
- #321 fixes a race in `no_token_reaches_a_log_line_a_childs_arguments_or_a_file` (master is red only because of it). If master still has that red check when you start, expect that test to flake; do not change it here.
- A refresh credential is the job's token; never store it, log it, or keep it for warm-up.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on. CI runs clippy 1.98.1 with `-A clippy::unused_async_trait_impl`. Git 2.43 tests: `~/tmp/git243-test.sh` on the dev host runs them in ubuntu:24.04.
