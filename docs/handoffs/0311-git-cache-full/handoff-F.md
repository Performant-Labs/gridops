# Handoff-F: Phase 6 - Git cache: serve every checkout fetch shape from a full mirror

**Date:** 2026-12-10
**Branch:** feat/311-git-cache-full
**Issue:** #311

## What was done

- `crates/gridops-host-agent/src/git_cache/protocol.rs`: `servable` is still a whitelist parser with no I/O. It now returns `Result<Fetch, Unservable>` and accepts every shape checkout sends: `deepen <n>` for any n from 1 to 2147483647, no `deepen` at all (full), `shallow` lines with `deepen 2147483647` (unshallow), `deepen-relative`, `deepen-since`, `include-tag`, and the filters `blob:none`, `blob:limit=<n>[kmg]` and `tree:<n>`. `Fetch` gains `history` (whether the fetch needs more than depth 1) and `shape` (a `Display` for the log: `depth-1`, `full`, `deepen N`, `deepen +N`, `unshallow`, `deepen-since`, with `, tags` and `, filter <spec>` suffixes). `Unservable` is `NotAFetch` (ls-refs and anything else that is not `command=fetch`) or `Fetch(reason)`. The reason names only the argument's keyword, never a value.
- `crates/gridops-host-agent/src/git_cache/store.rs`: `Store::ready` takes `history` and returns `Result<guard, NotReady>`, where `NotReady` is `Unreadable`, `RefreshFailed`, `StillMissing` or `StillShallow`. A fetch that needs history from a shallow mirror triggers the single-flight refresh even when every want is present. `Store::refresh` takes `history` and chooses its mode from the mirror's state (new `State`/`state()`, read from git's own `<mirror>/shallow` file plus a `for-each-ref --count=1`): `--depth=1` while the mirror is empty or shallow and only depth 1 is needed, `--unshallow` once when history reaches a shallow mirror, and no `--depth` when history reaches an empty mirror or the mirror is whole (incremental). It still writes only `refs/gridops/want/<oid>`. `upload_pack()` now passes `UPLOAD_PACK_CONFIG` (`allowAnySHA1InWant`, `allowFilter`, `allowSidebandAll`) on every call through the existing `command(config)` seam. The module header is updated.
- `crates/gridops-host-agent/src/git_cache/proxy.rs`: `from_mirror` returns `Result<Response, Declined>`, so every way it declines carries a reason. `pass_through` takes `why: Option<&str>`: a declined fetch is logged once at info with the reason, and ref listings and other traffic stay at debug. `serve` takes a `Served { mirror, shape }`. Its streaming task counts the bytes sent and logs one info line when the pack is done (`, cut short` if the runner went away or upload-pack failed). This replaces the old debug "served" line, which was logged before the pack was sent. The module header is updated.
- `crates/gridops-host-agent/src/git_cache/mod.rs`: the module header now describes the shapes served and the shallow-then-whole mirror.
- `docs/fleet-agent.md` § Git cache: "What is cached and what passes through" is rewritten: a table of checkout inputs, their `git fetch` lines and the logged shape; shallow-then-whole mirrors; single flight, including the wait behind an `--unshallow` (A finding 9); PR refs; the pass-through cases (`want-ref`, `deepen-not`, other filters, unknown arguments, real misses); and the log lines. "Disk use and upkeep" now gives the expected sizes (shallow ≈ a depth-1 snapshot; whole ≈ a bare clone, which `size-pack` shows) and notes that `gc --prune=now` on a whole mirror repacks the whole history while that repository's jobs wait (A finding 7).

## Design decisions

- **The refresh mode comes from the mirror's state, not the request (A finding 1).** Once a mirror is whole, every refresh runs without `--depth`, so a depth-1 miss never makes it shallow again (AC6). The state is git's `shallow` file. "Empty" versus "whole" is decided by whether the mirror has any ref, so a newly created mirror (or one whose refs all expired and were gc'd) still takes the cheap `--depth=1` path for depth-1 jobs. No new on-disk marker.
- **Wants that are present are still refspecs when a mirror goes whole.** When a history fetch reaches a shallow mirror that already has every want, the refresh's refspecs are the wants themselves. `git fetch --unshallow` against a non-shallow upstream unshallows every boundary the client sends, whatever the refspecs, and the want refs anchor that history so `gc --prune=now` keeps it. A `--unshallow` with no refspec would fetch the upstream HEAD into `FETCH_HEAD`, which no ref keeps alive.
- **What counts as history.** `Fetch::history` is true for every shape except `deepen 1` without `deepen-relative`/`deepen-since`. A no-`deepen` fetch with `shallow` lines (a full fetch into a shallow clone) needs history: a shallow mirror would answer it with its own boundary, not GitHub's. A filter at depth 1 does not need history.
- **Tags.** The mirror keeps tag objects under want refs, not `refs/tags/*`, so its upload-pack does not add tags for `include-tag`. With protocol v2, git asks for the tag objects it learned from GitHub's `ls-refs` in the same request (probe below), so the refresh fetches them by ID and the result matches GitHub's (AC4's `same_result`). A depth-1 `fetch-tags: true` checkout stays a depth-1 refresh and does not make the mirror whole (probe: the first refresh of the AC4 test was `fetch --depth=1 … +<head>:… +<v1 tag>:…`, and the second, for depth 3, `fetch --unshallow …`).
- **`want-ref` and `deepen-not` pass through (A finding 6).** Both name a ref, and upload-pack would resolve it against the mirror, which keeps no branch, tag or pull refs. PR checkouts fetch `+<sha>:refs/remotes/pull/<n>/merge`, a want by object ID, which the refresh-by-ID path serves (AC5).
- **`filter` and `deepen-since` are served; `sparse:` and `combine:` filters pass through.** A raw probe of `git upload-pack --stateless-rpc` with the per-call settings answered `filter blob:none` (8 objects: commits and trees, no blobs), `filter tree:0` with `deepen 1`, `deepen-since` and `deepen-relative` correctly. `sparse:oid=` reads a blob by ref or ID on the server, and `combine:` can contain one; neither was probed, so both pass through.
- **`uploadpack.allowSidebandAll` added (A finding 5).** `sideband-all` was already on the pre-#311 whitelist, but the probe showed the mirror's upload-pack dies on it (`fatal: unexpected line: 'sideband-all'`) without this setting, after a refresh may already have run. Setting it per call makes the whitelist accurate. The alternative was to drop `sideband-all` from the whitelist (pass it through); I chose the setting because it is a one-line per-call setting on the seam A named.
- **Reasons and log levels (A finding 4).** `Declined::NotAFetch` keeps `ls-refs` and other non-fetch traffic at debug, so the info lines count fetches only: one "served … N bytes" line, or one "passed a fetch … (reason)" line. A refresh failure is still also warned in `Store::ready`, as before.
- **`ready`'s error type.** `ready` returns a small `NotReady` enum rather than a string, so the store does not depend on proxy types. It also does not take the protocol's `Shape`: per A finding 3 it takes only `wants` and `history`.

## Reuse / extend-vs-new

Everything extends the objects A named for Phase 7, and no new module or second fetch or serve path was added: `protocol::servable`/`Fetch` (widened), `Store::ready`/`Store::refresh` (a history flag and a state-driven depth mode, with the credential-through-environment, CA, timeout, single-flight task and `served`/`refreshed`/`touch` bookkeeping reused as they were), `store::upload_pack` (per-call config through the existing `command(config)`), and `proxy::serve`/`Proxy::from_mirror`/`Proxy::pass_through` (a reason plus the log line). `store::git` and `mirror_path` are unchanged (A finding 10). `maintenance.rs` is unchanged (A finding 7: refreshes still write only `refs/gridops/want/<oid>`).

## Architecture notes for A

- Layers are as before: `protocol` (pure parse) → `proxy` (orchestrate, authorize, log) → `store` (mirror I/O). `store` still does not import `protocol`; `proxy` converts `protocol::Unservable` and `store::NotReady` into its private `Declined`.
- Signatures changed, all `pub(super)` inside `git_cache`: `protocol::servable` now returns `Result<Fetch, Unservable>`; `Fetch` gains `history` and `shape`; `Store::ready` gains `history` and returns `Result<_, NotReady>`; `Store::refresh` (private) gains `history`; `serve` (private) gains `Served`; `pass_through` (private) gains `why`. No public or `pub(crate)` interface changed, and no dependency was added.
- No schema or on-disk format change. Existing mirrors keep working: their state is read from git, and the upload-pack settings are passed per call.

## Deviations from spec / wireframe

- **Shape "PR ref" is not named in the log.** Checkout fetches a PR merge commit by its object ID. In the request it is a `want <oid>` like any other, so the cache cannot tell it apart, and it is logged by its depth shape (for example `full, tags` or `depth-1`). Naming it would need state from `ls-refs`, which passes through without being parsed.
- **Exact `actions/checkout` command lines.** The brief asks for them in the PR. I did not re-sweep the checkout source (no network fetch of it in this phase). The lines below are T's sweep (`handoff-T-red.md`), and the tests use them:
  - `fetch-depth: 0`: `git -c protocol.version=2 fetch --prune --no-recurse-submodules origin +refs/heads/*:refs/remotes/origin/* +refs/tags/*:refs/tags/*`, plus `--unshallow` in a shallow workspace, plus `+<sha>:refs/remotes/pull/<n>/merge` on a PR. Request: `want` lines, no `deepen` (or `shallow` lines plus `deepen 2147483647`), `have`s on later fetches.
  - `fetch-depth: N`: `git -c protocol.version=2 fetch --no-tags --prune --no-recurse-submodules --depth=N origin +<sha>:refs/remotes/origin/<branch>`, without `--no-tags` when `fetch-tags: true`. Request: `deepen N`, plus `include-tag` and the tag objects' `want`s with tags.
  - With `filter`, git adds `--filter=<spec>` (request: `filter <spec>`).
  O/S should paste these into the PR body.

## Tier 1 self-check (incl. tests now GREEN)

All commands ran under the run's build env and process guard.

- `cargo build -p gridops-host-agent --all-targets --locked`: clean.
- `cargo test -p gridops-host-agent --test git_cache --locked` (T's suite, previously 8 passed and 7 failed):
  ```
  running 15 tests
  test owner_and_repository_names_outside_githubs_character_set_are_refused ... ok
  test an_unspecified_listen_address_is_refused_before_anything_is_created ... ok
  test a_gzipped_fetch_is_served_from_the_mirror_and_a_corrupt_one_goes_to_github_as_sent ... ok
  test a_shallow_fetch_is_served_from_the_mirror_and_its_repeat_never_reaches_github ... ok
  test an_unrecognised_fetch_and_a_real_miss_pass_through_and_get_githubs_answer ... ok
  test a_depth_2_checkout_gets_two_commits_and_its_repeat_never_reaches_github ... ok
  test no_token_reaches_a_log_line_a_childs_arguments_or_a_file ... ok
  test a_commit_pushed_after_the_mirror_was_filled_is_fetched_and_refs_are_never_stale ... ok
  test a_commit_pushed_after_the_mirror_went_full_is_fetched_into_it_incrementally ... ok
  test a_full_checkout_matches_one_from_github_and_its_repeat_never_reaches_github ... ok
  test a_token_github_refuses_is_refused_as_github_answers_and_nothing_comes_from_the_mirror ... ok
  test a_pull_request_merge_commit_is_fetched_into_the_mirror_once_and_then_served ... ok
  test an_unshallow_after_a_depth_1_checkout_completes_from_the_mirror ... ok
  test fetch_tags_brings_every_tag_in_reach_and_its_repeat_never_reaches_github ... ok
  test concurrent_fetches_of_one_missing_commit_share_one_refresh ... ok
  test result: ok. 15 passed; 0 failed
  ```
- `cargo fmt --all -- --check`: clean.
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`: clean (exit 0).
- `cargo test --workspace --locked --no-fail-fast`: see "Workspace tests" below.

### Workspace tests

`cargo test --workspace --locked --no-fail-fast`: every test binary passed except two tests, one each in `gridops-api` and `gridops-core`, neither in or using `git_cache`:

```
gridops-api  (bin): test fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading ... FAILED   (193 passed; 1 failed)
gridops-core (lib): test fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly ... FAILED   (436 passed; 1 failed)
```

Both are timing tests. Each passed when rerun alone (`… concurrent_misses_on_every_window_share_one_live_reading ... ok`, `… classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly ... ok`). This branch changes nothing in either crate: `gridops-api` depends on `gridops-host-agent` but does not use `git_cache`, and `gridops-core` does not depend on it. The `gridops-core` test also failed in my first, fail-fast workspace run. T should judge in Phase 6 whether they are load flakes on this host. Every `gridops-host-agent` binary passes (`cargo test -p gridops-host-agent`: all 13 result lines ok, including `git_cache` 15/15).

## Evidence appendix

`docs/handoffs/0311-git-cache-full/evidence.md`: the per-call upload-pack setting (old mirrors' config is written only at create), the `command(config)` environment seam, and maintenance's want-ref expiry and `gc --prune=now`.

## Tests that look wrong (for T)

None.

## Known issues

- **A boundary GitHub no longer has keeps a mirror shallow.** `--unshallow` makes every shallow boundary whole only for boundary commits the upstream still has. If a mirror's depth-1 commit was force-pushed away and gc'd on GitHub before the mirror went whole, the mirror stays shallow. Every history fetch then runs one cheap `--unshallow` refresh and passes through (`the mirror is still shallow after a refresh`), until maintenance expires that want ref after 7 days unserved and gc removes the boundary. The result is correct (the same as no cache), but slower. Not tested.
- **A first depth-1 fetch of a root commit makes the mirror "whole".** git writes no `shallow` file when the depth-1 commit has no parents, so such a mirror reads as whole, and the next depth-1 miss fetches that commit's whole history. This is correct but larger than a snapshot. It happens only when the first commit a new mirror sees is a root commit (an orphan branch with one commit). Not tested.
- `filter`, `deepen-since` and `deepen-relative` through the cache have no e2e test (T: not in the ACs). The stand-in GitHub does not advertise `filter`, so git would not send it there. They were checked by a raw upload-pack probe only.
- Whether GitHub advertises `ref-in-want` (which would make git send `want-ref`, which passes through) was not verified (A's assumption). If it does, branch fetches by name would pass through. Checkout's PR fetch is by object ID either way.

## Files changed

- `crates/gridops-host-agent/src/git_cache/mod.rs`
- `crates/gridops-host-agent/src/git_cache/protocol.rs`
- `crates/gridops-host-agent/src/git_cache/proxy.rs`
- `crates/gridops-host-agent/src/git_cache/store.rs`
- `docs/fleet-agent.md`
- `docs/handoffs/0311-git-cache-full/handoff-F.md`, `docs/handoffs/0311-git-cache-full/evidence.md`, `docs/handoffs/0311-git-cache-full/decisions.md` (run documents)
