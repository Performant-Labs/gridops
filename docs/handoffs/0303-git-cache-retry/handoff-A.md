# Handoff-A: Phase 3 - Git cache: retry a failed bind, refuse 0.0.0.0, bound the maintenance lock, test gzip requests  (up-front plan review)

**Date:** 2026-12-09
**Branch:** fix/303-git-cache-retry
**Brief reviewed:** docs/handoffs/0303-git-cache-retry/brief.md   **Reuse map:** none (no `survey.md` in the handoff directory). The brief's "Notes for the implementor" was used as the map (see "Reuse baseline for Phase 7" below).   **Wireframe:** N/A (no UI surface)
**Verdict:** PASS

## Summary

PASS. The plan fixes each gap in the code that already owns it:
- the bind and its liveness in `git_cache::start`, `Handle` and the `up` flag with its `Up` guard (`src/git_cache/mod.rs`);
- the lock bound in `tidy` and `evict` (`src/git_cache/maintenance.rs`);
- the gzip coverage through the existing end-to-end fixtures (`tests/git_cache.rs`).

The plan leaves the fleet protocol, the server and `gridops-core` alone. `docker.rs` needs no change because it already filters on `is_up()` (`docker.rs:221`), which keeps clear of #299. There are no block findings. The warnings below settle the contract shape the brief leaves open: what `start` returns when the first bind fails, where the retry and the refusal go, and the test seams. They also record one justified second backoff function, so the Phase 7 duplication gate does not treat it as a parallel path.

## Findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 1 | warn | "Retry the bind … in a background task"; `Handle::is_up()` false until bound | pattern consistency (contract shape of `start`/`Handle`) | Today `start` binds inline. `Handle.listen` is the bound `local_addr()` and `up` starts `true` (`mod.rs:181-196`). The shared fixture starts the cache on `127.0.0.1:0` and builds `runner_args()` once, right after `start` returns (`tests/git_cache.rs:575-579`). If every bind moves into the background, the runner environment carries `http://127.0.0.1:0` and `is_up()` races right after `start`, which breaks every existing AC3 to AC6 test. | Keep the **first** bind attempt inline in `start`. On success, behave exactly as today. On failure, log the warn line, return the `Handle` with `up = false` and the configured address, and spawn the retry task. The task binds, sets `up`, logs the recovery line, then runs the existing `accept` under the existing `Up` guard. The `Up` guard wraps only the accept loop, so a failed attempt never logs "listener stopped". Invariant: `runner_args()` never carries a port other than the bound one. If port 0 can reach the retry path, keep the bound address in the `Handle`'s shared state instead of a plain field. |
| 2 | warn | Where the retry loop lives | layering | The retry belongs to the module that owns the listener, `up`, `Up` and `accept` (`git_cache/mod.rs`). Retrying `git_cache::start` as a whole from `main.rs::start_git_cache` has three problems. It would re-run root and CA setup on every attempt, which the brief says must keep its current behaviour. It cannot give `host_runtime_with` a `Handle` before the first success. It also adds churn to `main.rs`, which #299 is changing in parallel. | Put the retry loop in `git_cache/mod.rs` beside `accept`, not in a new listener module or in `main.rs`. Limit the `main.rs` change to the unspecified-address log (#5) and stale doc comments. Make no `docker.rs` edit. |
| 3 | warn | Backoff 1, 2, 4 … 60 s as a pure function (AC2) | abstraction level / duplication | `supervisor::backoff` already exists (`supervisor.rs:54-55, 606-613`), but it does not fit here. It is private, uses full jitter, caps at 30 s and cannot be injected. The brief needs a deterministic sequence capped at 60 s, with values a test can inject. Importing it would make `git_cache` depend on the session module. Generalizing it would be an out-of-scope edit to `supervisor.rs`. A second, private pure function is justified. | Add a private pure function in `git_cache`, for example `backoff(attempt, first, cap) -> Duration`, following supervisor's naming. Unit-test it in an in-module `#[cfg(test)] mod tests`, the crate's pattern for pure helpers (`supervisor.rs:672`, `docker.rs:1483-1490`). Do not touch `supervisor.rs` and do not add a shared util module. **Phase 7: this is not a parallel path.** |
| 4 | warn | "short backoff values injected by the test"; "short injected bound" (AC1, AC4) | pattern consistency (test seams) | Settings that only tests change are set with `#[must_use] with_*` builders on `Config`, documented "For tests." (`with_upstream`, `with_max_bytes`, `mod.rs:95-115`). Maintenance names its limits as module consts (`GC_TIMEOUT`, `GIT_TIMEOUT`, `maintenance.rs:21-22`). `maintenance::run` is a single hourly loop with no per-pass entry point. | Backoff: add one `Config::with_*` builder (for example `first` and `cap`) in the existing style. Lock bound: add `LOCK_TIMEOUT` (30 s) beside `GC_TIMEOUT` and `GIT_TIMEOUT`, and have `run` delegate each tick to a one-pass function that takes the bound, tested in-module. Do not add a public `Config` knob or a public maintenance trigger just for a test. |
| 5 | warn | "Refuse an unspecified IP … like the malformed-address case beside it" (AC3) | layering / single source of truth | The module already states the invariant in `Config::new`'s doc: "never `0.0.0.0`" (`mod.rs:81-84`). `main.rs` is the binary and has no test module, so a check that exists only inline in `start_git_cache` cannot be reached from `tests/git_cache.rs`, where AC3's "no cache handle is created" naturally lives. | Refuse in `git_cache::start` before `private_dir` and the CA, so a refused address creates nothing and spawns no retry. `main.rs`'s existing `Err` arm (`main.rs:362-367`) logs it and names `GRIDOPS_AGENT_GIT_CACHE_LISTEN`. Do not check `is_unspecified()` in two places. If F keeps the check beside the parse in `main.rs`, as the brief's wording allows, put it in a pure function with a test, not an inline-only branch. |
| 6 | warn | Log lines `git cache: listening on <addr>` / `git cache: cannot listen on …` | naming | The brief writes the prefix in lowercase. Every existing line in the module uses "Git cache" (`mod.rs:183,189,217,229,247`; `proxy.rs`; `store.rs`; `maintenance.rs:32,130`). `docs/fleet-agent.md:504` quotes `Git cache listening on …`, which is the startup line at `mod.rs:188-191`. | Use the module's "Git cache:" prefix. Change the one existing startup line instead of adding a second "listening" line, and update `docs/fleet-agent.md:504` to match. O and S: read the brief's quoted lines for their content, not their casing. |
| 7 | warn | Docs: "one sentence on the retry … one on the refused unspecified address" | consistency | `docs/fleet-agent.md:504-506` says "If the cache can't start (an address it cannot bind, say), the agent logs why and runs without it", which the retry makes false. Three doc comments also go stale: `start` ("Fails only when … the bind", `mod.rs:165-167`), `Config::new` (`mod.rs:81-84`) and `start_git_cache` (`main.rs:328-331`). | Amend that paragraph in place: a failed bind is retried, with its log lines, and an unspecified address is refused. Do not append sentences that contradict it. Update the three doc comments in the same change. |
| 8 | warn | `tidy`/`evict` bounded lock; skip "log at debug" | cross-cutting (logging) | `run` logs any `tidy` error at warn (`maintenance.rs:31-33`), so a lock timeout returned as `Err` would log at warn, not the debug the brief asks for. `tidy` and `evict` take the same lock (`maintenance.rs:71-72`, `163-164`). | Add one small helper in `maintenance.rs` that takes the exclusive lock with the bound and logs a timeout at debug; use it in both. On timeout, `tidy` returns without an error. `evict` uses `continue` without subtracting that mirror's size, so the next least recently used mirror is considered, which the current loop already allows. |
| 9 | warn | gzip request coverage (AC5) | duplication (test fixtures) | The GitHub stand-in already records `gzip` and forwards `HTTP_CONTENT_ENCODING` to `git http-backend` (`tests/git_cache.rs:201-260, 317`). `Fixture::upload_pack` (`tests/git_cache.rs:726-765`) already builds the raw v2 `fetch` request. `proxy::decoded` (`proxy.rs:316-330`) needs no change unless a test exposes a bug. | Extend `upload_pack` (for example with a body-encoding option) instead of adding a second request builder. Expect no production change in `proxy.rs` for this item. |

## Notes for O

PASS, so nothing needs amending. Two optional points for O:
- Confirm the log-line casing (#6), so S does not read "Git cache:" as a mismatch with the brief.
- This run has no `survey.md` or Reuse map. The baseline below stands in for it at Phase 7.

## Reuse baseline for Phase 7 (anti-duplication gate)

F should **extend**:
- `git_cache::start`, `Handle` (its `up` flag and `listen`), `Up` and `accept` in `src/git_cache/mod.rs`, for the retry, the bound state and the unspecified refusal;
- `Config`'s `with_*` builders, for the injected backoff;
- `start_git_cache` in `src/main.rs`, for the log wording only;
- `tidy`, `evict` and `run` in `src/git_cache/maintenance.rs`, for the lock bound;
- `Fixture`, `Fixture::upload_pack` and the GitHub stand-in in `tests/git_cache.rs`, for AC1, AC3 and AC5.

F should **not** touch `src/docker.rs` (it already filters on `is_up()`), `src/supervisor.rs`, the heartbeat, host status, the fleet protocol, the server or `gridops-core`.

One new object is allowed, as row #3 justifies: a private deterministic `backoff` pure function inside `git_cache`.

## Patterns referenced

- `crates/gridops-host-agent/src/git_cache/mod.rs`: `Config` builders, `start`, `Handle`, `Up`, `accept`.
- `crates/gridops-host-agent/src/git_cache/maintenance.rs`: `run`, `tidy`, `evict`, timeout consts.
- `crates/gridops-host-agent/src/main.rs`: `start_git_cache`, `host_runtime_with`.
- `crates/gridops-host-agent/src/supervisor.rs:606-613` (`backoff`), `crates/gridops-host-agent/src/docker.rs:221` (`is_up()` filter).
- `crates/gridops-host-agent/tests/git_cache.rs:542-590, 726-765` (fixture, `upload_pack`) and `docs/fleet-agent.md:500-528`.
