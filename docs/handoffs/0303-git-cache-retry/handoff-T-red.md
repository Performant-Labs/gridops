# Handoff-T-red: Phase 4 - Git cache: retry a failed bind, refuse 0.0.0.0, bound the maintenance lock, test gzip requests (#303)

**Date:** 2026-12-09
**Branch:** fix/303-git-cache-retry (head 90a569e, A's PASS; no production code yet)
**Brief / wireframe reviewed:** `docs/handoffs/0303-git-cache-retry/brief.md`, `docs/handoffs/0303-git-cache-retry/handoff-A.md`. Wireframe: N/A (no UI).

## A precondition
Confirmed. A returned **PASS** on the plan (90a569e, `chore(#303): a -- verdict: PASS`), with 0 block and 9 warn findings. The tests follow A's seams:
- warn 1: the first bind stays inline in `start`. When it fails, `start` still returns `Ok(Handle)` with `is_up() == false` and retries in the background.
- warn 3: a private pure `backoff`, unit-tested in an in-module `mod tests`.
- warn 4: the backoff is injected through a `Config::with_*` builder. The lock bound is injected through a one-pass maintenance function that `run` delegates each tick to.
- warn 5: the refusal of an unspecified address is in `git_cache::start`, before the root and the CA.
- warn 6: the log lines are matched on their content (`cannot listen on <addr>`, `retrying`, `listening on <addr>`), not on the `Git cache:` prefix or its casing.
- warn 9: `Fixture::upload_pack` gains a body-encoding option. There is no second request builder.

## Contract the tests fix (F must provide these names)
In Rust, a RED over new items starts as a compile RED, as in #126, #140, #146 and #297. Until the three items below exist, the host-agent lib tests and `tests/docker_runtime.rs` do not compile.

- `git_cache::backoff(attempt: u32, first: Duration, cap: Duration) -> Duration` is private, in `src/git_cache/mod.rs`. `attempt` counts from 0, the wait after the first failed bind. The result is `first * 2^attempt`, capped at `cap`, and it must not overflow for any `u32`, `u32::MAX` included.
- `git_cache::Config::with_backoff(self, first: Duration, cap: Duration) -> Config` is `#[must_use]`, in the style of the `with_*` builders. The defaults are 1 s and 60 s.
- `maintenance::pass(store, max_bytes: u64, lock_timeout: Duration)` is private, in `src/git_cache/maintenance.rs`, and returns `()`. It is one maintenance pass: tidy every mirror, then evict. The test calls `pass(&store, …)` with `store: Arc<Store>`, so a `&Store` or `&Arc<Store>` parameter compiles. `run` calls it each tick with the 30 s `LOCK_TIMEOUT` A names.
- **Behaviour the tests rely on (no new name):**
  - `git_cache::start` returns `Err` for an unspecified IP (`0.0.0.0`, `::`) before it creates the root.
  - When the first bind fails, `start` returns `Ok`, without waiting for the address.
  - `listen_addr()` is the configured address (a fixed port in the test).

## Tests authored

| # | Test | File | AC / behaviour it pins | Tier, and why |
|---|---|---|---|---|
| 1 | `a_failed_bind_is_retried_after_1_2_4_8_16_32_then_60_seconds_for_ever` (new) | `src/git_cache/mod.rs`, in-module `mod tests` | **AC2.** Attempts 0 to 9 give exactly `[1, 2, 4, 8, 16, 32, 60, 60, 60, 60]` s. Attempts 31, 32, 64, 1000 and `u32::MAX` give 60 s (for ever, no overflow). With injected values (10 ms, 50 ms), the waits are `[10, 20, 40, 50, 50]` ms, so the function follows its arguments and the injection in test 2 is real. | Unit, on a pure function, as the AC says. |
| 2 | `a_cache_that_cannot_listen_at_start_keeps_trying_and_runners_get_it_once_it_listens` (new) | `tests/docker_runtime.rs` | **AC1, and Solution items 1 and 2.** A `std` listener holds `127.0.0.1:<port>`. The cache starts there with `with_backoff(10 ms, 40 ms)`. The test then checks, in order:<br>- `start` returns `Ok` within 10 s;<br>- `listen_addr()` is the held address and `is_up()` is false;<br>- a runner created now (through `DockerRuntime::with_git_cache` and the recording stand-in `docker`) gets no `GIT_CONFIG_*`;<br>- after 1.5 s of failed attempts, `is_up()` is still false;<br>- the holder is dropped, and `is_up()` turns true within 10 s;<br>- the next runner gets `GIT_CONFIG_COUNT=2` and a `GIT_CONFIG_VALUE_*=http://<addr>`;<br>- a `CONNECT example.com:443` to the address gets the cache's own `HTTP/1.1 403`, so the cache is what accepts there.<br>**Log:** 5 or 6 WARN lines contain `cannot listen on <addr>` and `retrying`. That is each of the first five failed attempts, then at most one a minute, over dozens of attempts. An INFO line `listening on <addr>` comes after the last of them. | Integration. It reuses the existing stand-in `docker`, `github_start()` and `created()`, which is why it sits in `docker_runtime.rs` rather than in `tests/git_cache.rs`: AC1 is about what a runner gets. |
| 3 | `an_unspecified_listen_address_is_refused_before_anything_is_created` (new) | `tests/git_cache.rs` | **AC3.** For `0.0.0.0:7878` and `[::]:7878`, `git_cache::start` returns `Err`, so no handle exists, and the cache root does not exist afterwards (no root, no CA). | Integration on the public API, with no fixture: a refusal needs no GitHub stand-in. |
| 4 | `a_pass_skips_a_mirror_a_reader_holds_and_evicts_the_next_least_recently_used` (new) | `src/git_cache/maintenance.rs`, in-module `mod tests` | **AC4.** It sets up two real bare mirrors of 64 KiB each. `held` was used 2 h ago and is the least recently used; `next` was used 1 h ago. `max_bytes` is their sum minus 1, so removing either is enough. A reader holds `held`'s shared lock. Then:<br>- `pass(&store, max_bytes, 200 ms)` must finish within 20 s, so both tidy and evict gave up on `held` within the bound;<br>- `held` is still there, so a timeout never goes on without the lock;<br>- `next` was evicted in its place.<br>With the reader gone, `pass(&store, 0, 200 ms)` evicts `held`, so the skip lasts one pass only. | Unit, in-module: the pass, the lock and the bound are private, and A rules out a public maintenance trigger. Real `git init --bare` (local, fast), so tidy runs its real commands. |
| 5 | `a_gzipped_fetch_is_served_from_the_mirror_and_a_corrupt_one_goes_to_github_as_sent` (new) | `tests/git_cache.rs` | **AC5.** The mirror is filled with a real depth-1 fetch. A direct v2 upload-pack POST, uncompressed (the control) and then gzipped with `Content-Encoding: gzip`, each gets 200 with a `packfile`, and GitHub is not asked again. The stand-in counts *every* gzipped upload-pack call as a fetch, so a pass-through shows. A `CORRUPT_GZIP` body (a gzip header, then a reserved deflate block type) reaches GitHub byte for byte, with its `gzip` header. | End to end, like the existing AC3 tests (the AC says so), on the existing fixture. |

**Test-side changes to existing code:**
- `Fixture::upload_pack` takes an `Encoding` (`Identity`, `Gzip`, `CorruptGzip`), and the three existing calls pass `Encoding::Identity`. There is no behaviour change for them.
- In `tests/docker_runtime.rs`, the existing #297 test's rerun-with-the-stand-in block moved into `with_creates_recording_stand_in(test, variable)`, which tests 2 and #297 now share. Its behaviour is unchanged, and it passes.

**Guard, green before the fix by design: test 5 (AC5).** The brief's gap 4 is "The gzip request path has no test", not a defect: `decoded` already gunzips. AC5 adds coverage, so this test passes on today's code. It is shown to bite by mutation (below): a `decoded` that doesn't gunzip fails it, and so does a cache that answers a corrupt body itself.

**Deliberately not tested** (left for S and the diff gate):
- The `main.rs` error line naming `GRIDOPS_AGENT_GIT_CACHE_LISTEN` (main.rs has no tests; the refusal itself is test 3).
- The debug line for a skipped mirror.
- The docs sentence (AC6).
- The real 60 s cadence of the rate limit beyond the first minute: test 2 pins the first five lines and the at-most-one-more limit inside a minute, not the next minute's line.

## RED confirmation
All runs went through the run's build env and process guard, on rustc 1.98.1 (CI's).

**1. Compile RED in the worktree (the real state): only the contract items are missing.**
```
cargo test -p gridops-host-agent --locked --no-fail-fast
error[E0432]: unresolved import `super::pass`      --> crates/gridops-host-agent/src/git_cache/maintenance.rs:227:30
error[E0432]: unresolved import `super::backoff`   --> crates/gridops-host-agent/src/git_cache/mod.rs:316:9
error[E0599]: no method named `with_backoff` found for struct `gridops_host_agent::git_cache::Config` in the current scope
                                                   --> crates/gridops-host-agent/tests/docker_runtime.rs:624:10
error: could not compile `gridops-host-agent` (test "docker_runtime") due to 1 previous error
error: could not compile `gridops-host-agent` (lib test) due to 2 previous errors
```
`tests/git_cache.rs` compiles today and runs:
```
cargo test -p gridops-host-agent --locked --no-fail-fast --bins --test dispatch --test version --test docker_gitlab --test git_cache
test an_unspecified_listen_address_is_refused_before_anything_is_created ... FAILED
Error: the cache started on 0.0.0.0:7878, an address no runner can reach
git_cache: 8 passed; 1 failed   (the 6 #297 tests, the mirror_path test and the AC5 guard pass)
dispatch 8 passed; docker_gitlab 11 passed; version 1 passed; main 0
cargo build -p gridops-host-agent --locked     -> ok;   cargo fmt -p gridops-host-agent --check -> clean
```

**2. Runtime RED behind the compile RED, from stub v1: today's behaviour under the new names.** The stubs ran in a scratch copy of the tree (`git archive HEAD` into `$TMPDIR`, plus these four files). They were never in the worktree, never staged, and the scratch copy has been removed. In stub v1, `with_backoff` is a no-op, `backoff` returns `first`, and `pass` is today's tick body: `tidy` and `evict` with the unbounded `write().await`.
```
a_failed_bind_is_retried_after_1_2_4_8_16_32_then_60_seconds_for_ever
    assertion `left == right` failed   left: [1, 1, 1, 1, 1, 1, 1, 1, 1, 1]   right: [1, 2, 4, 8, 16, 32, 60, 60, 60, 60]
a_pass_skips_a_mirror_a_reader_holds_and_evicts_the_next_least_recently_used
    Error: the pass waited for the mirror a reader holds instead of skipping it  Caused by: deadline has elapsed
a_cache_that_cannot_listen_at_start_keeps_trying_and_runners_get_it_once_it_listens
    Error: the cache gave up on an address another listener holds
```
Each one fails on the assertion the feature satisfies: the doubling, the bound, and `start`'s refusal to keep going. None fails on setup.

**3. The tests can go GREEN, and stay green.** A throwaway reference implementation of the brief was built in the same scratch copy:
- an inline first bind, then a background retry with the rate-limited WARN lines and an INFO line on recovery;
- the unspecified-address check first in `start`;
- `exclusive()` with `tokio::time::timeout` in `tidy` and `evict`.

All 5 new tests and every existing host-agent test passed on **5 consecutive runs**. Test 2 takes about 2.6 s and test 4 about 0.4 s. CI's `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` exited 0 on the four test files.

**4. Mutations against that reference: each is caught by the test meant to catch it, with its own message.**

| Mutation | Fails | Message |
|---|---|---|
| A WARN on every failed attempt (no rate limit) | 2 | `expected a warning that it is retrying for each of the first five failed attempts, then at most one a minute; got 51` |
| No WARN in the retry loop | 2 | `… got 1` |
| `is_up()` set on recovery, but nothing accepts | 2 | `the cache says it is up, but nothing accepts on 127.0.0.1:<port>` |
| `backoff` ignores its arguments (fixed 1 s/60 s) | 1 | `left: [1s, 2s, 4s, 8s, 16s]` |
| `evict` unbounded (`tidy` bounded) | 4 | `the pass waited for the mirror a reader holds instead of skipping it` |
| `tidy` unbounded (`evict` bounded) | 4 | same |
| `pass` ignores its bound (30 s hard-coded) | 4 | same (20 s limit) |
| `evict` goes on without the lock on timeout | 4 | `the pass removed the mirror a reader holds` |
| `decoded` passes a gzip body on undecoded | 5 | `the Gzip depth-1 fetch the mirror holds reached GitHub` |
| The cache answers a corrupt gzip with 400 itself | 5 | `the corrupt gzip request never reached GitHub as it was sent; the cache answered 400: bad gzip` |
| The unspecified check after `private_dir` | 3 | `refusing 0.0.0.0:7878, the cache still created …/git-cache` |

**A trap for anyone who builds a scratch copy of this tree (F, Phase 6 T):** Cargo names workspace-member artifacts by their path *relative to the workspace root*. A scratch copy built with the run's `CARGO_TARGET_DIR` therefore writes the same artifacts as the worktree, and they are newer than the worktree's sources. My first worktree run after the scratch builds reported everything GREEN, running the reference implementation. I ran `cargo clean -p gridops-host-agent -p gridops-core` and recaptured the RED above from the worktree's own sources. Use a separate `CARGO_TARGET_DIR` for any scratch copy.

## Notes for F
- AC1's log assertions match `cannot listen on <addr>`, `retrying` and `listening on <addr>` as substrings, with the level (`WARN`, `INFO`) from tracing's fmt layer. The `Git cache:` prefix and the error text in parentheses are yours, as A's warn 6 says. Log the *first* failed bind (the inline one in `start`) as one of the five.
- 5 or 6 WARN lines pass: the first five, plus at most one more inside the first minute.
- Test 4 holds the lock with `Arc::clone(&store.locks(&held).access).read_owned()`, so the bound must apply to the same `access` lock that serving holds.
- `with_backoff` affects only the bind retry. The production defaults of 1 s and 60 s are pinned by test 1 through `backoff`, not through `Config`.
- `start` must not wait for the address: test 2 gives it 10 s, with the address held throughout.
- Do not edit any test. If one looks wrong, route it back to T.

## Ready for F
RED is valid:
- in the worktree, the RED is a compile RED on exactly the three contract items, and AC3 fails on its own assertion;
- behind that, each new test fails on its own feature assertion against today's behaviour (stub v1);
- each passes against a reference implementation, and each is shown by mutation to fail without the behaviour it names.

Test 5 (AC5) is a guard: green by design, and mutation-verified. F may implement against these tests.
