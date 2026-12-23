# Handoff-T-red: Phase 4 - git-cache: bound connection setup to GitHub and retry on a new connection (#401)

**Date:** 2026-12-22
**Branch:** issue-401-git-cache-connect-bound
**Brief / wireframe reviewed:** `docs/handoffs/0401-git-cache-connect-bound/brief.md` (issue and the operator's comment). No wireframe: no UI surface.

## A precondition

There is no `handoff-A.md` or plan in the run's directory (rigor single-review). These tests are written from the brief
alone. They do not choose between the designs the issue names (relay, or a probe on git's progress).

## The one name the tests need

`git_cache::Config::with_connect_bound(self, Duration) -> Self`, **public**: the bound on setting up a connection (TCP
connect plus the whole TLS handshake) for the refresh's `git fetch`, the proxy's client and the App token's client.

The test file has a small trait, `ConnectBound`, with the same method doing nothing, so the file compiles today and the
tests fail on what they assert. Once `Config` has the inherent method, Rust calls that one. T removes the trait at Phase
6; F leaves it.

The default is not read from a constant: one test measures it on a real hung connection.

## Tests authored

All in `crates/gridops-host-agent/tests/git_cache.rs`. All are integration tests with real `git` and real sockets, as the
operator asked: no mocked clock, no mocked git. The stand-in GitHub gained a `Door`, which leaves chosen connections
hanging and records every connection.

| # | Test | Pins |
|---|---|---|
| 1 | `a_refresh_whose_tls_handshake_hangs_is_served_on_a_new_connection_after_the_default_bound` | Operator test 1, the production default (new connection 10 to 15 s after the hung one), the log's attempt count, no token in the log. Exactly 2 connections; served from the mirror; GitHub asked for the commit once. |
| 2 | `a_refresh_whose_tls_handshake_stops_halfway_is_served_on_a_new_connection` | The bound covers the whole handshake, not only GitHub's first byte. |
| 3 | `a_refresh_whose_connect_never_completes_is_served_on_a_new_connection` (Linux) | Operator test 2. The accept queue is full, so the kernel drops the SYN. Elapsed time, connection count and the log line. |
| 4 | `a_slow_transfer_past_the_connection_bound_is_neither_cut_nor_retried` | Operator test 3. After one hung connection, a 4 s transfer under a 1.5 s bound. |
| 5 | `when_every_connection_hangs_the_job_goes_to_github_at_the_request_limit` | Operator test 4. The job is passed at the limit, not sooner; at least 3 connections tried, each given the whole bound. |
| 6 | `an_authorization_check_and_an_info_refs_whose_connection_hangs_are_asked_on_a_new_one` | Change 2, for the authorization check and a passed-through `info/refs`. |
| 7 | `a_request_github_got_is_not_sent_again_by_the_connection_retry` | Operator test 5, and change 2 for a fetch passed through. A request whose connection closes unanswered gives a 502 and is sent once; one GitHub takes 2 s over is sent once. |
| 8 | `a_warm_up_whose_connections_hang_gets_its_token_listing_and_commit_on_new_ones` | Change 2 for the App token and the listing, change 1 for a warm-up's `git fetch`. The warm-up does not count as failed. |
| 9 | `a_hosts_proxy_variable_still_applies_and_a_hung_connection_through_it_is_replaced` | A host's `HTTPS_PROXY` still carries every connection, the retried one included. |

## RED confirmation

`CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 cargo test -p gridops-host-agent --test git_cache` (under the run's build
environment and process guard): `test result: FAILED. 56 passed; 9 failed`. The 56 are every test that was there before.
After two small edits (`serve` no longer `async`, timing slack on test 1's lower bound) the nine were run again on a
clean build: `0 passed; 9 failed`, with the messages below. The 56 were not all run again after those edits.

Each failure is the missing behaviour: the one connection hangs and no other is made (`Instant` values trimmed).

1. `the refresh's TLS handshake hung and it was not served on a new connection; the connections GitHub was opened: [Connection { .., hung: true }]`, caused by `a job's depth-1 fetch of <sha> through the cache got no answer within 25s`
2. `a TLS handshake that stopped halfway was not given up for a new connection; the connections GitHub was opened: [Connection { .., hung: true }]`
3. `a connect that never completes was not given up for a new one within 9s of the bound 3s; connects tried: 1`
4. `the slow transfer never reached the job; the connections GitHub was opened: [Connection { .., hung: true }]`
5. `within the 6s limit the refresh did not try several connections, each hung: [Connection { .., hung: true }]`
6. `a job's fetch got no answer within 20s; the connections GitHub was opened: [Connection { .., hung: true }]`
7. `the job's info/refs got no answer; the connections GitHub was opened: [Connection { .., hung: true }]`, caused by `operation timed out`
8. `the stand-in App's token endpoint was asked 0 time(s) and minted 0 token(s) ..; the connections GitHub was opened: [Connection { .., hung: true }]`, caused by `the warm-up did not fetch the new commit within 20s`
9. `a connection that hung behind the host's proxy was not replaced; the connections GitHub was opened: [Connection { .., hung: true }]`

**The tests can pass.** A throwaway prototype in scratch (a loopback CONNECT relay, never in the worktree, now deleted)
passed all nine, and the 56 existing tests with it. It proves the tests can be satisfied; it is not a proposed design.

Lint: `cargo fmt --all --check` is clean and clippy has no warning in the test file. With `-D warnings`, clippy stops on
two warnings in code this story does not touch (`src/helper.rs:208`, `src/native.rs:206`, unused `async`).

## What F should know

- **Do not count hung connections against the retry waits.** Test 5 sets two retry waits, so three `git fetch` failures.
  If a hung connection used one up, the refresh would fail and the job would go to GitHub before the limit. "At the
  limit, as today" is the brief's wording.
- **Log wording.** Tests 1 and 3 look for one info or warning line holding `acme/widgets`, `into its mirror` and
  `2 connection attempts`. The existing `fetched <n> wanted object(s) of ... into its mirror` line is the natural place.
- **`pass_through` streams the job's body**, so its request cannot be cloned for a retry as it stands. The tests cover
  the `GET info/refs`.
- **A git config proxy is not read today:** `store.rs` `command()` sets `GIT_CONFIG_NOSYSTEM` and
  `GIT_CONFIG_GLOBAL=/dev/null`. Only the proxy variables reach the cache's `git`, so test 9 covers those. If a relay
  sets `http.proxy`, it overrides the variable and must go through the host's proxy (and respect `NO_PROXY`) itself.

## Left for Phase 6 (no test here, on purpose)

- If F uses a relay: that it listens on loopback only and forwards only to the configured upstream. These depend on the
  design, so T adds the test once it exists. That TLS stays end to end is also checked then.
- `NO_PROXY` with a relay.
- `docs/fleet-agent.md`: checked by reading. A test that searches for words would not prove it is described.
- "On the high-loss host, over a busy day": only measurable after deployment, so no test can cover it.

## Ready for F

RED is valid. F may implement against these tests.
