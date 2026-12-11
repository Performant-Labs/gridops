## A (Phase 3, up-front plan review) — 2026-12-10
- **Decided:** PASS, with 0 block and 14 warn findings (handoff-A.md). The plan extends `Store::ready`, `Store::refresh` and `Store::fetch`, the `Store` in-memory maps, the `Config` builders and `main.rs::start_git_cache`, and the `NotReady` → `Declined` → `pass_through` path. Nothing in it needs a parallel path.
  - **Items 1 and 2:** one deadline per request (`timeout_at`) over the `refresh` mutex, the shared read after it and the task join. On expiry, drop the JoinHandle so the refresh carries on in the background, and answer with a new `NotReady` variant. Log refresh failures inside the spawned task.
  - **Item 6:** counts kept in a `Store` map and reported in `Git cache:` log lines. No metrics surface.
  - **Settings:** environment variables named with their unit, parsed with `max_gb`'s warn-and-default rule, through public `Config` builders. No config file.
  - **Item 3:** changes only in `Store::fetch`. Config goes through the `command()` environment seam, never as `-c`.
  - **Item 4:**
    - a separate warm task beside `maintenance::run`, reusing `super::backoff` and `rand` jitter;
    - two clocks: a job-only clock for the window, and `served` for tidy;
    - tips resolved by a credential-less, bounded `ls-remote` and fed through `Store::refresh` into want refs;
    - no new ref namespace and no new credential seam.
  - **Item 5:** limits set per module, beside the call. #318's docker pull and long poll are left to #318.
- **Assumed:**
  - The brief's "Notes for the implementor" stands in for the missing `survey.md`.
  - The agent has no GitHub App installation token: grep shows `installation_id` only in the externals test fixtures, and the module and doc headers say the cache holds no credential.
  - The aftersight repository is private, from the project's CLAUDE.md. I did not check the visibility of every repository the lossy host's cache serves.
  - tokio's `RwLock` is write-preferring, as documented.
- **Hedged:**
  - Item 4 can warm public repositories only, which I raised to O; the incident's repository would not be warmed.
  - The meaning of "refs jobs fetched recently" is my proposal (`HEAD` plus branches whose tips match served SHAs). The brief does not define it.
  - Whether the unbounded shared-lock read before any refresh (`store.rs:390`) is in scope is left to O.
  - Item 5's breadth is reported to O as scope, not blocked.
- **Evidence:**
  - Read `brief.md`, all of `git_cache/{mod,store,proxy,maintenance}.rs`, the head of `protocol.rs`, `main.rs` (settings and environment helpers), the timeout call sites across `src/`, the GitHub stand-in in `tests/git_cache.rs` (`slow`, `hold_pack_making`, the concurrent-refresh test), the Settings table and Git cache section of `docs/fleet-agent.md`, #315's handoff-A and decisions.md, and `gh issue view 318`.
  - Probe on scratch repositories, git 2.53 with `GIT_TRACE_PACKET`: a fetch by exact SHA sends no `ls-refs`, and a fetch by ref name sends `ls-refs` with `ref-prefix`.

## T (Phase 4, RED) — 2026-12-10
- **Decided:** the RED is valid (handoff-T-red.md). There are 11 new tests in `crates/gridops-host-agent/tests/git_cache.rs`:
  - 8 end-to-end tests for AC1, AC2, AC3, AC4's four bullets and item 4's "logged once";
  - 2 unit tests for AC5 (parsing the settings with their defaults, and the docs table);
  - 1 end-to-end guard for the part of AC6 that holds before any measurement.

  I settled A's open points the tests need:
  - **API and settings:** `Config::with_request_refresh_limit`/`with_warm_interval`/`with_warm_window`, the `DEFAULT_*` constants, `git_cache::seconds_setting(name, value, default)` and the `…_SECS` settings, with A's names.
  - **The limit line (item 6):** names the repository and contains "limit".
  - **AC3:** a request waiting on a refresh that fails starts no refresh of its own.
  - **Warm-up cadence:** each wait is in [w, 2w], doubling from the interval after each failure in a row, and reset by a success.
  - **Warm-up credential:** none. Public repositories only. A refused repository is skipped until restart and logged once, in a line containing "warm".
- **Assumed:**
  - The stand-in tells a job's request from the cache's own by User-Agent (`http.userAgent` in the job's checkout). The cache passes it on today, and its own `git` sends git's own.
  - A 400 ms warm interval and a 3 s limit are workable timer scales for the implementation.
- **Hedged:**
  - **AC6 changes and AC7 limits:** the tests for them are deferred to Phase 6, because they depend on F's measurement and sweep; F lists each one in handoff-F.
  - **AC6 guard:** it passes on base by design.
  - **The backoff test** depends on reading 5's jitter bound; with full jitter (random in [0, w]) it would flake.
  - **Not pinned:** what 0 means for each setting.
- **Evidence:**
  - On the committed tree, `cargo test --no-run` fails with 15 errors, all naming the #323 API.
  - On a scratch copy of af093b1 with no-op API stubs, the suite gave 25 passed, 10 failed: every feature test on its own assertion. Clippy `--all-targets -D warnings` was clean and `cargo fmt --check` was clean.
  - The first RED run showed that curl resends a request once when a reused connection closes before any reply. So the stand-in's "reset" cuts the answer mid-body, as the lossy host's `curl 56` was cut.
  - A throwaway probe confirmed the stand-in's public read, outage, hold and release.

## F (Phase 6, implementation) — 2026-12-10
- **Decided:**
  - **Items 1 and 2.** One deadline per job fetch, starting when `Store::ready` starts, over every wait on the mirror: both shared-lock reads (A finding 11 is in scope), the `refresh` mutex and the refresh task's join. Past it, the handle is dropped (detached, not cancelled) and the fetch is answered with `NotReady::OverLimit` or `Busy`. The limit is clamped to `REFRESH_TIMEOUT`.
  - **AC3.** A per-mirror failure counter on `Locks`, bumped before the `refresh` mutex is let go. A fetch that sees it change while it waited goes to GitHub at once and starts no refresh.
  - **Item 4.** A new sibling `git_cache/warm.rs` with no locks of its own. It warms `HEAD` plus the branches whose tip a job asked for within the window, through `Store::warm` → `refresh(…, None, By::Warm)`. Backoff is `super::backoff`; jitter is at most a quarter of the wait.
  - **Listing.** A credential-less protocol v2 `ls-refs` (`ref-prefix HEAD`, `refs/heads/`) through the proxy's upstream client, not `git ls-remote`.
  - **What 0 means:** a limit of 0 means never wait; an interval or window of 0 turns the warm-up off.
  - **Items 3 and 5.** No code: item 3 needs a measurement on the lossy host, and item 5 is a table in handoff-F.
- **Assumed:**
  - GitHub answers a credential-less `GET info/refs` and an `ls-refs` POST with `ref-prefix` as git-http-backend does. The stand-in GitHub is git-http-backend.
  - A 401, 403 or 404 to that request means the repository is private or gone, so it is not retried until restart.
- **Hedged:**
  - Three of T's new tests compare `for-each-ref` after `git checkout -B main` against a direct fetch with no checkout, so they fail for any implementation. They are flagged for T and not edited.
  - On a scratch copy with only `same_result` moved before `checked_out`, all 35 tests passed 5 times out of 5.
  - AC6's measurement and argument changes, and AC7's code for any step without a limit, are left for a follow-up or O's split.
- **Evidence:**
  - Probe (git 2.53, `GIT_TRACE_PACKET`, scratch repositories): `git ls-remote <url> HEAD`, `… HEAD 'refs/heads/*'` and `… --heads` each send `command=ls-refs` with no `ref-prefix`, and the server lists `refs/pull/1/head` too. `git fetch <url> HEAD` sends `ref-prefix HEAD` and its expansions.
  - `cargo fmt --all --check` and the CI clippy command pass. `cargo test --workspace --no-fail-fast` fails only those 3 tests (`git_cache`: 32 passed, 3 failed).
  - The source facts relied on are in `evidence.md`.

## T (Phase 7, GREEN + Tier 2) — 2026-12-10
- **Decided:**
  - Repaired my 3 tests (reordered `same_result` before `checked_out`, as every earlier test does); F's diagnosis was correct. Test file only; no timing assertion weakened.
  - PASS: no production change needed. AC6/AC7 gaps are disclosed as deferred, not blocking, since F's code is correct for what it covers and A finding 12 lets O split.
- **Assumed:**
  - The `gridops-core` classifier "speed_check" failure under full-workspace load is an unrelated timing flake (passes alone; crate untouched).
- **Hedged:**
  - AC6 measurement and a hung-listing test are not covered.
- **Evidence:**
  - git_cache 35/35 four times on git 2.53 and once on git 2.43.0 (ubuntu:24.04); fmt and clippy clean.
  - Mutation (`within` made unbounded) fails all three limit tests on their own assertion; reverted.

## A (Phase 7, anti-duplication gate) — 2026-12-10
- **Decided:** PASS. F extended `Store::ready`, `refresh` and `fetch` (the `By` parameter), `Locks`, the `Store` maps, the `Config` builders, `main.rs::start_git_cache` and `NotReady` -> `Declined`. `warm.rs` is the sibling module A allowed in Phase 3 and holds no locks of its own.
- **Assumed:** F's deviation from A finding 9 (a hand-built `ls-refs` in `Proxy::list` and `protocol.rs`, in place of `git ls-remote`) is justified by its probe, and creates no second fetch builder or ref namespace.
- **Hedged:** four warn findings (the `info/refs` URL and header setup repeated between `authorize` and `listing`, and three deliberate overlaps), none a parallel path; items 3 and 5 are left to O as a follow-up.
- **Evidence:** read the full diff `1e860a3..ce648a7`, `warm.rs` in full, `proxy.rs` `authorize`, `relay_refusal` and the new `list`, and grepped for an existing pkt-line writer or `ls-refs` parser: none.
