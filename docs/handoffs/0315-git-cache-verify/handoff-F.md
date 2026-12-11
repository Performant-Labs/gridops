# Handoff-F: Phase 6 - Never serve history from an unverified Git cache mirror (#315)

**Date:** 2026-12-10
**Branch:** fix/315-git-cache-verify
**Issue:** #315

| Field | Value |
|-------|-------|
| GitHub issue | #315 |
| Working branch | fix/315-git-cache-verify |
| Build plan phase | Phase 6 (F, implement against T's RED) |
| Input documents read | brief (from `refs/aftersight/interrupted/315-A_ARCH-2`, d606cb7; `brief.md` is not in the worktree), handoff-A.md, handoff-T-red.md, decisions.md, `tests/git_cache.rs` (all of it), `git_cache/{mod,store,proxy,maintenance,protocol}.rs`, `verified_tree.rs` (staging staleness), `docs/fleet-agent.md` § Git cache |
| Acceptance criteria count | 9 (AC1–AC8 here; AC9 is the operator's session) |
| Handoff document path | docs/handoffs/0315-git-cache-verify/handoff-F.md |

This was a workflow run, so nobody was asked to confirm the table. Scope cap: not triggered. The change is 4 source files in one module (`git_cache/`) plus its doc section.

## What was done

- `crates/gridops-host-agent/src/git_cache/store.rs`:
  - **Item 0, no bitmaps:**
    - `UPLOAD_PACK_CONFIG` gains `pack.useBitmaps=false`, the serve-time setting, which reaches git through the env seam.
    - A new `MIRROR_CONFIG` constant (`gc.auto`, `maintenance.auto`, `uploadpack.allowAnySHA1InWant`, `repack.writeBitmaps=false`, `pack.useBitmaps=false`) is written by one idempotent `configure()`. `configure()` also deletes every `objects/pack/*.bitmap`.
    - `create()` now builds its staging directory through `staging()` → `configure()`, replacing the raw config append.
    - `Store::open()` runs `configure()` on a mirror's first use in this process (a per-mirror `OnceCell` in `Locks`).
  - **Item 1:** when `refresh` makes a shallow mirror whole (`--unshallow`), it also fetches every commit in the mirror's `shallow` file, each to its own want ref. If that fetch fails, it retries once with only the objects asked for. Only the asked-for objects count as served.
  - **Items 2 and 3:**
    - A new in-memory `Verification` per mirror (generation, verified-at, checking, broken, rebuilding, rebuild-failed-at) sits beside `served` and `refreshed`.
    - `refresh` bumps the generation (`unverify`).
    - `ready()` now ends in `servable()`, which serves a history fetch only when the mirror is verified at its current generation. Otherwise it returns a new `NotReady` variant (`Unverified`, `Rebuilding`, `RebuildFailed`) and, single-flight, spawns either the background check (`verify` → `check`) or a rebuild (`rebuild` → `rebuilt` → `swap`).
    - The check (`check`/`check_pack`) works like this:
      - It fails if any `*.bitmap` is present.
      - Otherwise it runs `pack-objects --revs --stdout` on every want ref, with `UPLOAD_PACK_CONFIG`, and pipes the pack into `index-pack --stdin` in a scratch repository `.verifying-<uuid>` beside the mirror.
      - It then runs `fsck --connectivity-only --no-dangling` there on the wants.
      - It names the first missing object from git's output.
    - The rebuild works like this:
      - It builds a new mirror in `.creating-<uuid>` with a non-shallow fetch of the triggering request's wants, using that request's header. This reuses the refresh's fetch builder, now `Store::fetch(git_dir, …)`.
      - It checks the new mirror, then swaps it in under one hold of the exclusive lock (old → `.replaced-<uuid>`, new → path).
      - It records the new mirror as verified and deletes the old one.
      - After a failed rebuild, the next one may start no sooner than 10 minutes later.
  - `exclusive()` moved here from `maintenance` (A finding 4). `forget(path, None)` also drops the verification record.
  - Module header rewritten (A finding 15).
- `crates/gridops-host-agent/src/git_cache/proxy.rs` (item 4):
  - The streaming task now tells "the runner went away, we stopped upload-pack" (still debug) apart from "upload-pack failed after it started sending".
  - The latter is a WARN naming `owner/repo` and `upload-pack`. It also calls `store.unverify()`, so the mirror is checked again, and rebuilt if broken, before it serves history.
  - `Served` carries the `Arc<Store>`.
- `crates/gridops-host-agent/src/git_cache/maintenance.rs`:
  - `configure_all()` configures every existing mirror once as the cache starts, under each mirror's shared lock, and logs failures.
  - gc runs with `repack.writeBitmaps=false` per call (#311's env seam).
  - Each pass first runs `remove_leftovers()`, which removes `.creating-`/`.verifying-`/`.replaced-` directories older than 6 h (A finding 8).
  - `exclusive()` is now a thin logging wrapper over `Store::exclusive`.
  - `directories()` was hoisted out of `mirrors()`, and `mirrors()` skips every work prefix.
- `crates/gridops-host-agent/src/git_cache/mod.rs`:
  - `start()` awaits `maintenance::configure_all()` after the listener is up or being retried, and before it returns (see Design decisions).
  - Header docs updated.
- `docs/fleet-agent.md` § Git cache (AC7) now covers:
  - history served only from a verified mirror (what the check does, and pass-through while it runs);
  - the rebuild;
  - no bitmaps, and the derived-index review;
  - the new pass-through reasons and log lines;
  - the header lifetime under Security (A finding 3);
  - the disk use of the check and the rebuild, and the 6 h leftover removal.

## Design decisions

- **The check is `pack-objects` → `index-pack` → `fsck` in a scratch repository, not a local `git fetch` (A finding 1).**
  - `pack-objects` is what upload-pack runs, and it gets the same `UPLOAD_PACK_CONFIG` through the same `command()` seam, so the check proves the pack a client gets.
  - A local `git fetch <mirror>` would drop that config at the transport boundary (A's probe).
  - On git 2.53, `pack-objects` on a mirror missing a parent prints `error: Could not read <missing>`, then `fatal: Failed to traverse parents of commit <child>`. fsck prints `missing <type> <oid>`. `first_missing()` reads either, and the check's commands run with `LC_ALL=C` so the match holds on a translated host.
  - I chose a stateless private function in `store.rs` over a sibling module: a module would need `store`'s private `command`, `git` and config constants while `store` calls it, which is a two-way dependency.
- **The check fails while any `*.bitmap` is present** (T's reading 2, A finding 11). A bitmap that appears after a mirror was verified does not unverify it (T's reading 3). Such a mirror is still served, with `pack.useBitmaps=false`.
- **"Opened" means the first use by a job in this process** (T's reading 1). It is a `OnceCell` per mirror. It is not set while the mirror has no `HEAD`, so a mirror is never marked opened before it exists.
- **The start-up sweep runs inside `start()`, not in the maintenance task.** This deviates from A finding 7, deliberately.
  - My first version ran it at the head of `maintenance::run`, as finding 7 suggests. That was flaky: 1 failure in 7 runs of `the_bitmaps_an_existing_mirror_holds_are_deleted_when_the_cache_opens_it`.
  - The cause: the background sweep raced the test's planting of a mirror right after start. It set `repack.writeBitmaps=false` before the test's own `gc`, so the test's premise (a pack bitmap) failed. An earlier variant marked the mirror opened before `git init` had written `HEAD`.
  - In `start()`, the sweep runs after the listener is up or being retried. It logs and continues on every failure, so `start()`'s "fails only when it cannot start at all" contract holds, and it does not delay the listener.
  - It costs about 5 `git config` calls and one `read_dir` per mirror before `start()` returns.
  - After the move, the suite passed 19 runs in a row: 12, then one in each workspace run, then 5 after the last edit.
- **The rebuild fetches the triggering request's wants, not every old want ref.**
  - The brief says "a non-shallow fetch of the wants", which in item 1's vocabulary are the request's wants.
  - Fetching old want refs risks a permanent failure, because one may be gone from GitHub (a recomputed PR merge commit).
  - Commits only the old mirror held are fetched again incrementally on their next miss.
- **The rebuild does not hold the `refresh` mutex while it fetches.** This differs from A finding 2's suggestion.
  - Holding it would make every depth-1 job that misses wait minutes behind the rebuild.
  - The swap's exclusive lock already excludes a refresh in flight, since a refresh holds the shared lock for its whole fetch (evidence.md).
  - What a depth-1 refresh writes into the old mirror during a rebuild is lost at the swap and fetched again on its next miss.
- **A history fetch that triggered a refresh still waits for that refresh, then goes to GitHub, because the mirror is now unverified.**
  - T's tests require this (`!mirror_is_shallow()` right after the fetch).
  - It keeps #311's single-flight behaviour.
  - Brief item 2 ("verify … after making it whole … before any history fetch is served from it") rules out serving that fetch from the mirror. This answers finding 14's question for S.
- **Every check failure marks the mirror broken, a timeout or a disk error included.** A rebuild that then fails waits `REBUILD_RETRY_AFTER` (10 min) before the next. This keeps a persistent fault from downloading the whole history for every job. It is a guard the brief does not spell out.
- **gc does not unverify.**
  - With bitmaps off (per-call config plus mirror config), `gc --prune=now` under the exclusive lock keeps every object reachable from the want refs.
  - Re-checking after every hourly gc would double the check load for no failure mode I could name.
  - A finding 5 left this to O. Raise it if O disagrees.
- **An upload-pack that fails after it started sending unverifies the mirror** (A finding 9, optional part). Without that, a verified mirror that broke later would serve broken packs to every history fetch until the agent restarted.

## Reuse / extend-vs-new

Everything extends the objects A's Phase-7 baseline names:
- `Store::ready`: the verified check, the single trigger for checks and rebuilds.
- `Store::refresh`: its fetch plumbing became `Store::fetch(git_dir, …)`, which both refresh and rebuild use. There is no second fetch builder.
- `Store::create`: its staging became `staging()`, which both create and rebuild use.
- `UPLOAD_PACK_CONFIG` → `command()`: shared by the serve path and the check. There is no raw `Command::new("git")`.
- The `served`/`refreshed`/`forget` bookkeeping, plus one new map, `verifications`, of the same shape.
- `maintenance::exclusive` → `Store::exclusive`, and `maintenance::mirrors` (its walker hoisted as `directories()` and reused by `remove_leftovers`).
- `proxy::serve`'s streaming task.

No new module, type with its own locks, directory walker or serving path.

## Architecture notes for A

- Layers: `git_cache/` only, plus its doc section. `store` still imports neither `maintenance` nor `protocol`. `maintenance` now also imports `store::{WORK_PREFIXES, configure}`. `proxy` passes `Arc<Store>` into `serve`.
- No new dependency. `tokio::sync::OnceCell` is in the existing tokio.
- Public API unchanged: `git_cache::{start, Config, Handle, mirror_path, git}` keep their signatures. `start()` now awaits the configure sweep before returning (doc comment updated).
- Credential lifetime: a rebuild holds the triggering request's header (in a `SecretString`) until it ends. That can outlast the request, as the #311 refresh task already could. The Security bullet now says so (A finding 3). The check holds no credential.
- On disk, beside the mirrors under `<owner>/`: `.verifying-<uuid>` (one pack copy, for the check's duration), `.creating-<uuid>` (a rebuild's new mirror) and `.replaced-<uuid>` (the old mirror, deleted right after the swap). Leftovers are removed after 6 h.

## Deviations from spec / wireframe

- **Item 0 says "`-c pack.useBitmaps=false`".** It is passed through the environment (`GIT_CONFIG_*`), as A finding 1 directs, because `command()` never takes config as arguments. The effect is the same, and the tests prove it (`a_stale_bitmap_in_a_verified_mirror_is_never_used_to_serve`).
- **Item 0 says bitmaps are deleted "at agent start".** This happens in `start()` before it returns, not in the background maintenance task (see Design decisions, A finding 7).
- **Item 3 says "move it aside, then build".** The new mirror is built beside the old one, and the old one is moved aside only at the swap (A finding 2), so the path never sits empty.
- No wireframe (no UI).

## Tier 1 self-check (incl. tests now GREEN)

Each command ran through the build env and process guard.

```
cargo fmt --all --check                                → fmt-clean
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
                                                       → Finished `dev` profile … (no warnings)
cargo test -p gridops-host-agent --locked --lib        → test result: ok. 32 passed; 0 failed
cargo test -p gridops-host-agent --locked --test git_cache   (×5 after the last edit; 12 + 2 runs before it, all after the sweep moved)
  test a_whole_looking_mirror_missing_a_parent_is_passed_through_and_rebuilt ... ok
  test a_whole_mirror_with_a_bitmap_from_its_shallow_days_is_passed_through_and_rebuilt ... ok
  test several_depth_1_tips_made_whole_by_a_history_fetch_of_one_all_get_their_history ... ok
  test a_history_fetch_while_the_mirror_is_verified_is_passed_through_and_the_next_after_is_served ... ok
  test a_mirror_gcd_while_shallow_then_made_whole_serves_a_whole_full_fetch ... ok
  test every_mirror_new_or_existing_is_configured_to_write_no_bitmap ... ok
  test the_bitmaps_an_existing_mirror_holds_are_deleted_when_the_cache_opens_it ... ok
  test a_stale_bitmap_in_a_verified_mirror_is_never_used_to_serve ... ok
  test upload_pack_failing_after_it_started_sending_is_a_warning_naming_the_repository ... ok
  (and the 15 existing tests) … test result: ok. 24 passed; 0 failed   (5 of 5 runs)
cargo test --workspace --locked --no-fail-fast (excluding gridops-api, gridops-agent, which passed in the first full run)
  → every binary ok, including git_cache 24/24, package_cache, runner_cache, docker_*,
    except gridops-core lib: 436 passed; 1 failed
    (fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly;
     see Known issues: it passes alone, 1 passed in 0.47s)
```

**Measured check time (A finding 14).** I took a bare `--no-local` clone of the local aftersight repository: a 248 MiB pack (the issue's mirror was about 286 MB), 32 wants. Run with the check's own commands and flags on tmpfs, at load average 13 on 16 cores:
- `pack-objects | index-pack`: 3.85 s;
- `fsck --connectivity-only` on the wants: 0.12 s;
- total: about 4.0 s.

The lossy host's disk and CPU are slower; expect several times that, still seconds to tens of seconds. For that long after each incremental refresh, history fetches go to GitHub. O can judge whether a follow-up should scope the check to what a refresh added.

## Evidence appendix

`docs/handoffs/0315-git-cache-verify/evidence.md`

## Tests that look wrong (for T)

None. Two observations about how the suite interacts with background work. Neither needs a test change now:
- `the_bitmaps_an_existing_mirror_holds_are_deleted_when_the_cache_opens_it` and `every_mirror_new_or_existing_is_configured_to_write_no_bitmap` plant a mirror right after `start()`. Any background start-up work over the mirrors races with that planting. This is why the sweep is synchronous in `start()`.
- `no_token_reaches_a_log_line_a_childs_arguments_or_a_file` walks every file under the root with `fs::read`. A background check removes its `.verifying-*` scratch when it ends, so in principle the walk could find a file that is gone by the time it reads it. In practice the check of the tiny test repository ends during the pass-through it runs beside. This test passed in all 26 runs I made.

## Known issues

- **AC9 (git 2.43 and a lossy-host-seeded real aftersight fetch)** is the operator's session, by the brief. I ran the suite on git 2.53 only. The check's commands and flags (`pack-objects --revs --stdout --delta-base-offset`, `index-pack --stdin`, `fsck --connectivity-only --no-dangling --no-progress <oid>…`, `config --replace-all`) all exist in 2.43, and they run on the host's git, not the client's.
- **`gridops-core`'s `classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` failed** in its crate's full parallel run, twice. It passes alone. It is a lock-hold timing test, and the machine was at load average 13–16 on 16 cores from other runs. `gridops-core` has no diff in this change and does not depend on the host agent. I report it rather than claim the workspace run was clean.
- **The check passes the want ids to `fsck` as arguments.** At about 41 bytes each, the OS argument limit (~2 MB) allows about 50 000 wants. Want refs expire after 7 days unserved; the lossy host had 185.
- **Derived-index review (AC6, T's list): I confirm it and add nothing.**
  - Commit-graph: re-probed on 2.53. `commit-graph write --reachable` and `gc` in a shallow mirror write none. After the unshallow, `gc` writes one that `commit-graph verify` passes.
  - Multi-pack-index bitmap: a `*.bitmap`, covered by the same three measures.
  - The other indexes (multi-pack-index without a bitmap, `.rev`, `.keep`) cannot go stale, for T's recorded reasons. They are in the docs too.

## Files changed

- crates/gridops-host-agent/src/git_cache/store.rs
- crates/gridops-host-agent/src/git_cache/proxy.rs
- crates/gridops-host-agent/src/git_cache/maintenance.rs
- crates/gridops-host-agent/src/git_cache/mod.rs
- docs/fleet-agent.md
