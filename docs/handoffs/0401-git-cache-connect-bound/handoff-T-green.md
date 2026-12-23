# Handoff-T-green: Phase 7 - git-cache: bound connection setup to GitHub and retry on a new connection (#401)

**Date:** 2026-12-22
**Branch:** issue-401-git-cache-connect-bound
**Issue:** #401
**Handoff-F reviewed:** `docs/handoffs/0401-git-cache-connect-bound/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0401-git-cache-connect-bound/handoff-T-red.md`

## GREEN confirmation

`CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2`, under the run's build environment and process guard:

- `cargo test -p gridops-host-agent --test git_cache`: `test result: ok. 67 passed; 0 failed; 0 ignored` (the 56 from
  before, the nine from Phase 4, two added here). The same 67 passed again inside the workspace run.
- `cargo test -p gridops-host-agent --lib git_cache`: `13 passed; 0 failed` (as F reported).

### Test changes in this phase (`crates/gridops-host-agent/tests/git_cache.rs` only)

- Removed the temporary `ConnectBound` trait: `Config::with_connect_bound` exists.
- Added `a_later_connection_of_one_git_fetch_that_hangs_is_replaced_as_well`: the second connection of one `git fetch`
  hangs. F's handoff named this as untested, and it is the only cover for the `Trying ` line of git's trace.
- Added `a_push_whose_connection_hangs_reaches_github_whole_and_once`: a 1 MiB streamed body whose first connection
  hangs reaches GitHub once and complete. Pins the shared body F added for pass-through.
- Extended `a_refresh_whose_tls_handshake_stops_halfway_is_served_on_a_new_connection`: the hung connection is closed by
  the cache's side, so no `git-remote-https` is left holding it. The stand-in's `Door` counts those closes.

### Spot-check: the new assertions fail without the behaviour

Three temporary mutations in one build, sources restored afterwards (`git status` then showed only the test file):

| Mutation | Failing test and message |
|---|---|
| A later connection is not bounded (`connect.rs`) | later-connection test: `the second connection of a git fetch hung and was not replaced` |
| Only `git` is killed, not its group (`store.rs`) | half-handshake test: `the hung connection is still open after its git fetch was given up` |
| A passed-through request is not asked again (`proxy.rs`) | push test: `the push reached GitHub 0 time(s), not once; status 502` |

The nine Phase-4 tests were shown to fail without the feature in `handoff-T-red.md`.

## Tier 1 results

| Check (command) | Expected | Actual | Result |
|---|---|---|---|
| `cargo fmt --all -- --check` | clean | exit 0 | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` (CI's line, Rust 1.98.1) | exit 0 | exit 0, no warnings | PASS |
| `sh scripts/check-temp-leaks.sh cargo test --workspace --locked` | pass, nothing left | stopped at `gridops-manager`: 103 passed, 14 failed, `path must be shorter than SUN_LEN`; every binary before it passed; `the run left no entries in its temporary directory` | see below |
| `cargo test --locked -p gridops-manager -p gridops-reconciler -p gridops-tart-agent` (what the run above did not finish) | pass | 117, 195 and 54 passed, 0 failed | PASS |
| `cargo test --workspace --doc --locked` | pass | exit 0 (no doc tests) | PASS |
| Build-number check: `cargo run -p gridops-host-agent -- --version` with CI's two variables | `+build.4242 (abcdef0)` | `gridops-host-agent 0.2.0+build.4242 (abcdef0)` | PASS |

**The 14 `gridops-manager` failures are this machine's path length, not this change.** The change touches no file of
that crate. The leak check nests a directory under the run's `TMPDIR`, which puts the tests' unix socket paths over the
system limit. With the run's `TMPDIR` alone, the same tests pass (117 of 117). So the leak check did not cover
`gridops-manager`, `gridops-reconciler` or `gridops-tart-agent` here; CI runs it over all of them.

The web job (`npm`) and `scripts/test-install.sh` were not run: no file they read for behaviour changed.

**F's results, cross-checked:** 65 and 13 passed as F reported (67 now, with the two new tests). F's Clippy saw five
`unused async` warnings without CI's flags; with CI's line there are none.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| A test per acceptance criterion | table below | PASS, but for the host measurement |
| Test quality | the three new assertions each fail alone under a mutation; real `git` and sockets; no duplicate | PASS |
| Types | Clippy with `-D warnings`; no cast added | PASS |
| Error handling | all connections hanging, unanswered request (502), hung mint and listing | PASS |
| No double send | unanswered and slow requests sent once; the pushed body arrives once | PASS |
| TLS end to end, no new listener | read the diff: git makes its own connection; no listener added in `src/` | PASS |
| Credentials and the trace | `GIT_TRACE_REDACT=1`, no data, trace lines dropped; token-in-log tests pass; a refused fetch traced by hand leaves only git's `fatal:` line | PASS |
| Host proxy and test CA | proxy-variable test; every TLS test uses the stand-in CA | PASS |
| Docs | read `docs/fleet-agent.md` and `CHANGELOG.md` against the code | PASS |
| API contract, migrations, Playwright | no API, schema or UI change | N/A |

## Acceptance criteria status

| Criterion | Status | Backed by |
|---|---|---|
| Hung TLS handshake: next connection succeeds, job served from the mirror | PASS | the default-bound test, the half-handshake test |
| The same for a connect that never completes | PASS | `a_refresh_whose_connect_never_completes_...` (Linux) |
| Production default 10 to 15 s | PASS | the default-bound test, measured |
| A slow, moving transfer is not cut | PASS | `a_slow_transfer_past_the_connection_bound_is_neither_cut_nor_retried` |
| Every attempt hangs: the job goes to GitHub at the limit | PASS | `when_every_connection_hangs_...` |
| Proxy's own requests use the bound and retry a failure to connect | PASS | the authorization and `info/refs` test, the warm-up test, the push test |
| Nothing sent is sent twice | PASS | `a_request_github_got_is_not_sent_again_by_the_connection_retry` |
| The log says how many connection attempts | PASS | the default-bound and connect tests |
| A host's proxy keeps working | PASS | `a_hosts_proxy_variable_still_applies_...` |
| `docs/fleet-agent.md` describes it | PASS | read |
| On the high-loss host, over a busy day | NOT MEASURED | needs a deployment; no test can cover it |

## Blocking issues

None.

## Advisory notes

- **git 2.43 is untried.** The probe reads git's trace text. It was run with git 2.53.0 only; the brief names 2.43 for the
  host. If the text differed, the fetch would never be cut (today's behaviour). After deployment, the line
  `was not set up within 10s; trying a new one` or an attempt count above 1 shows that it works there.
- `git fetch` now has its own process group. A service manager that stops the agent by process group, not by control
  group, would leave a running fetch to end by itself. Read from the code; not tested.
- The doc's "three connections in all" is per try: a passed-through fetch also has its two earlier retries, so it can
  open up to nine when every connection hangs.
- Not tested: the 300 s end of one attempt (the constant cannot be shortened by configuration).
- No UI surface.
