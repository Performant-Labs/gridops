# Handoff-T-red: Phase 4 - Never serve history from an unverified Git cache mirror (#315)

**Date:** 2026-12-10
**Branch:** fix/315-git-cache-verify
**Brief / wireframe reviewed:**
- `docs/handoffs/0315-git-cache-verify/brief.md` is **not in the worktree**. I read the final version from `refs/aftersight/interrupted/315-A_ARCH-2` (d606cb7, "Spec final 2026-12-10 ~12:00 PM MST"), the same copy A reviewed and diffed against issue #315's body.
- `handoff-A.md` (findings 1, 5, 6, 11, 12 and 13 shape these tests).
- No wireframe (no UI).

## A precondition

Confirmed: A returned PASS on the plan (Phase 3), with 0 block and 15 warn findings.

## Readings F must implement against (settled here, per A finding 11)

1. **"Opened" means first use in this process** (A finding 6). The one-time `*.bitmap` delete and the config write happen when the cache first uses a mirror, not on every `ready()`.
2. **The check fails while any `*.bitmap` is in the mirror.** This is AC1(b)'s reading of "a second guard", from A finding 11. A bitmap planted after the mirror was opened makes the check fail, so the fetch is passed through, the cache logs a warning and the mirror is rebuilt. A check that only builds a pack with `pack.useBitmaps=false` passes on that mirror, and AC1(b) then fails.
3. **A verified mirror is served without bitmaps.** A bitmap that appears in a mirror after it was verified at its current generation does not unverify it. The next history fetch is **served**, and `pack.useBitmaps=false` makes the pack whole. This is AC6's serve-time pin, from A finding 13.
4. **The check makes a pack with `upload-pack` or `pack-objects`** (A finding 1: "what a client would receive"). The AC4 test holds exactly those two top-level git commands. If the check used neither, the test could not hold it, and it would fail with "no check of the mirror made whole ran". Neither the refresh nor the pass-through may run `upload-pack` or `pack-objects` at top level. They do not today, and git's own child processes do not go through PATH (probe below).
5. **Log wording the tests match** (all at WARN):
   - **failed check:** the line names `acme/widgets` (`owner/repo`) and contains "verif" in any case, for example `Git cache: verifying acme/widgets failed (first missing object <oid>); …`. For a missing object, the line also contains that object's id (spec item 3).
   - **item 4, a serve that fails after it started sending:** the line names `acme/widgets` and contains `upload-pack`, as today's debug line `upload-pack in <path> ended …` does.

## Tests authored

All are in `crates/gridops-host-agent/tests/git_cache.rs`, which is the tier the spec requires (AC1–6): end-to-end, with real git, real TLS and `git http-backend`. There is no cheaper tier: every behaviour is the cache's answer to a real client over its proxy, or something the cache does in the background.

| Test | Pins | Notes |
|---|---|---|
| `a_whole_looking_mirror_missing_a_parent_is_passed_through_and_rebuilt` | AC1(a) and AC2 | The mirror is planted as the previous build created it, as an agent restarted over it finds it. It is whole on disk with no `shallow` file, but `main~2` is deleted. The first full fetch must reach GitHub and match a direct fetch (`same_result`, which includes `git fsck`). Then a WARN naming `acme/widgets`, "verif" and the missing commit must be logged. Then a full fetch must be served (no upload-pack fetch to GitHub) and be whole. |
| `a_whole_mirror_with_a_bitmap_from_its_shallow_days_is_passed_through_and_rebuilt` | AC1(b) and AC2 | Depth-1 tips go through the cache (so the mirror is opened): `main`, `feature`, and PR #7's merge. The test then runs `gc` with `repack.writeBitmaps=true` while the mirror is shallow, and unshallows it outside the cache (the lossy host's sequence). Premise checks: the mirror is whole and its bitmap is stale (`rev-list --objects --all` counts differ with and without `--use-bitmap-index`). The full fetch includes the PR merge refspec. Without it, `v0` (an unbitmapped want) makes pack-objects walk the lost history, and the bad pack never shows (seen on the first RED run). Assertions are the same as (a), without a named object. |
| `several_depth_1_tips_made_whole_by_a_history_fetch_of_one_all_get_their_history` | AC3 | Depth-1 tips: `main`, `feature`, the PR head, and the PR merge (whose parents are `main` and the PR head). A history fetch of `feature` alone follows. Then: the mirror is not shallow; `fsck --connectivity-only` is clean; each tip's `rev-list --count` in the mirror equals GitHub's; and a full fetch with the merge, once served, is whole. **Green on ec57fac** (see below). |
| `a_history_fetch_while_the_mirror_is_verified_is_passed_through_and_the_next_after_is_served` | AC4 and AC5 ("a test pins that verification ran") | The recording `git` now holds `upload-pack` and `pack-objects` while a `hold-pack-making` file exists. A depth-1 fetch runs, then the hold is set. Each of these two fetches must answer within 20 s, reach GitHub and match direct: the full fetch that makes the mirror whole, and the next full fetch. Between them, the cache must start a held `upload-pack` or `pack-objects` with no fetch being served: the check ran. Then the hold is released, and a full fetch must be served and be whole. |
| `a_mirror_gcd_while_shallow_then_made_whole_serves_a_whole_full_fetch` | AC6 trigger | Depth-1 tips are `main`, `feature` and the PR merge. The test runs maintenance's own `git gc --quiet --prune=now` under the mirror's own config. The cache's history fetch (with the merge) then makes the mirror whole, and must be whole itself. The next served full fetch must also be whole. |
| `every_mirror_new_or_existing_is_configured_to_write_no_bitmap` | AC6 config | Both mirrors must reach `repack.writeBitmaps` = false (`config --type=bool`) within 20 s of use: one the cache creates (`acme/secret`), and one planted in the pre-#315 config and then opened by a depth-1 fetch. |
| `the_bitmaps_an_existing_mirror_holds_are_deleted_when_the_cache_opens_it` | AC6 one-time delete (pack bitmap **and** multi-pack-index bitmap) | The planted mirror is gc'd (pack bitmap) and gets `multi-pack-index write --bitmap`; the premise check is that it holds 2 `*.bitmap` files. A depth-1 fetch through the cache must check out correctly. No `*.bitmap` may remain within 20 s. |
| `a_stale_bitmap_in_a_verified_mirror_is_never_used_to_serve` | AC6 serve-time `pack.useBitmaps=false` (pack **and** multi-pack-index bitmap) | The mirror is made whole and verified through the cache (`until_served`). Then a stale bitmap is planted: a temporary `shallow` file at the want refs' commits, `repack -A -d -b` (then `--write-midx -b`), and the `shallow` file removed. The premise check is that the bitmap is stale. The full fetch must be **served** (no upload-pack fetch to GitHub) and be whole. |
| `upload_pack_failing_after_it_started_sending_is_a_warning_naming_the_repository` | Design item 4 | The mirror is verified. The test then deletes `main~2` (packs unpacked first). The next full fetch is served, and upload-pack writes `packfile` and then dies (probe). The cache must log a WARN naming `acme/widgets` and `upload-pack`. The client's own failure is not asserted. |

**Harness changes (test code only):**
- The recording `git` gains the hold: after it records a call, a `case` on `upload-pack`/`pack-objects` waits while `<test dir>/hold-pack-making` exists. With no file, nothing changes.
- `Captured::start`/`warning` were factored out of the token test, and the token test now uses them.
- New `Fixture` helpers:
  - `until_served`: repeats a fetch in new checkouts until the mirror answers one, within 60 s; every attempt must succeed;
  - `plant_mirror`, `tips`, `drop_object`, `bitmaps`, `stale_bitmap`, `plant_stale_bitmap`, `config_bool`;
  - `passed_through_then_rebuilt`, shared by AC1(a) and AC1(b).
- New constants: `FULL`, `HOLD`, `PACK_MAKING`, `SOON` (20 s).

**Existing tests adjusted for AC5 ("every existing git_cache test passes"):**
- Under #315, a history fetch right after the mirror is made whole is passed through until the background check passes. Each existing test that asserts a repeat history fetch "never reaches GitHub" now first calls `fixture.until_served(<that fetch>)`.
- The tests are:
  - `a_full_checkout_…`
  - `a_depth_2_…`
  - `an_unshallow_after_…` (with `FULL`)
  - `fetch_tags_…` (both depths; at depth 1 it returns on the first try)
  - `a_pull_request_merge_commit_…`
  - `an_unrecognised_fetch_…` (before the control)
- Their assertions are unchanged, and on ec57fac `until_served` returns on its first attempt.

## RED confirmation

The full `git_cache` suite ran on the unchanged production code (ec57fac + the A commit), through the build env and process guard:

`cargo test -p gridops-host-agent --locked --test git_cache` gave `test result: FAILED. 16 passed; 8 failed`. `cargo fmt --check` and `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` are clean, so no test fails to compile or set up.

The 8 new tests fail on their feature assertion:

| Test | Failing output (the job's `git fetch` through the cache unless noted) | Why it is the right reason |
|---|---|---|
| AC1(a) `a_whole_looking_mirror_missing_a_parent_…` | `remote: fatal: Failed to traverse parents of commit b856c93…` / `fatal: protocol error: bad pack header` | The cache served from the whole-looking broken mirror instead of passing the fetch through. |
| AC1(b) `a_whole_mirror_with_a_bitmap_from_its_shallow_days_…` | `fatal: Failed to traverse parents of commit e1f786d…` / `error: https://github.com/acme/widgets did not send all necessary objects` | The lossy host's failure exactly: the cache served from the mirror with the stale bitmap. |
| AC4/5 `a_history_fetch_while_the_mirror_is_verified_…` | `Error: the history fetch that makes the mirror whole got no answer within 20s while the check's pack making was held: the cache waited for the check, or served it from the mirror before it was verified` | ec57fac serves straight after the unshallow, with no check, so its serving `upload-pack` is the held call. |
| AC6 trigger `a_mirror_gcd_while_shallow_…` | `fatal: Failed to traverse parents of commit e1f786d…` / `error: https://github.com/acme/widgets did not send all necessary objects` | AC6's stated failure on ec57fac. |
| AC6 config `every_mirror_new_or_existing_…` | `Error: the mirror the cache created has repack.writeBitmaps None, not false, 20s after the cache used it` | The key is not set. |
| AC6 delete `the_bitmaps_an_existing_mirror_holds_…` | `Error: 20s after the cache opened the mirror it still holds [".../multi-pack-index-0ca4d21….bitmap", ".../pack-….bitmap"]` | No bitmap is deleted on open. |
| AC6 serve-time `a_stale_bitmap_in_a_verified_mirror_…` | `Error: a full fetch served with a stale Pack bitmap in the mirror` / `fatal: Failed to traverse parents of commit b856c93…` / `… did not send all necessary objects` | `upload-pack` uses the bitmap. |
| Item 4 `upload_pack_failing_after_it_started_sending_…` | `Error: the cache logged no warning that upload-pack on acme/widgets' mirror failed after it started sending within 20s` | The log shows that the failure happened after sending started and is logged only at debug: `DEBUG … upload-pack in …/acme/widgets.git ended … git-pack-objects died with error.` and `INFO … served a full, tags fetch of acme/widgets from its mirror: 242 bytes, cut short`. |

**AC3 passes on ec57fac, as AC3 allows ("if it can't, record why").** Upload-pack answers `deepen 2147483647` by unshallowing every `shallow` line the client sends. The mirror's `git fetch --unshallow` sends all its shallow commits, so a history fetch of `feature` alone makes every earlier depth-1 tip whole, PR merge included. A's probe (d) and this test agree. Every depth-1 tip the cache fetched already has its own want ref, so item 1 ("each under its own want ref") adds no observable difference without a gc. Item 1 stays as defence in depth, and this test is its regression guard.

**The 6 adjusted existing tests and the other 10 existing tests pass on ec57fac.**

**Probes behind the fixtures** (scratch repos under `$TMPDIR`, git 2.53, since removed):
- gc while shallow, then unshallow, reproduces "did not send all necessary objects" at this repository's size (27 objects without the bitmap, 20 with it).
- Grafting a whole mirror with a temporary `shallow` file, then `repack -A -d -b` (or `--write-midx -b`), plants a stale pack or multi-pack-index bitmap. In both cases, `upload-pack` with `pack.useBitmaps=false` serves a whole pack.
- For a missing object, `upload-pack --stateless-rpc` writes `000dpackfile` and then the error, and exits 128.
- The recording wrapper sees only top-level calls. `git fetch`'s own `index-pack`/`rev-list` and upload-pack's `pack-objects` do not go through PATH.
- A shallow repository writes no commit-graph (`commit-graph write --reachable` and `gc` leave `objects/info` with only `packs`).

## Derived indexes (AC6 "for each found unable to, a recorded reason"), T's reading for F's review to confirm

- **Pack bitmap:** can go stale. Pinned: config, one-time delete, and serve-time.
- **Multi-pack-index bitmap:** can go stale; the probe reproduced it. It is a `*.bitmap`, so the same three measures cover it. Pinned: delete and serve-time.
- **Commit-graph:** cannot go stale across shallow-to-whole. Git writes none in a shallow repository (probe; A's probe (e)) and does not read one there. A mirror never goes from whole back to shallow, and a rebuild is a fresh repository.
- **Multi-pack-index (without bitmap):** maps objects to packs and offsets only, and records no reachability.
- **`.rev`:** maps pack order to index order for one pack; it is a function of that pack's bytes alone.
- **`.keep`:** a marker that keeps a pack from repacking. It holds no index of objects or reachability.

If F's review finds any of these able to go stale, T adds a test of the same shape at Phase 6.

## Ready for F

Confirmed: the RED is valid. Every new test fails on its feature assertion, AC3 is recorded as green on ec57fac, and the existing tests pass. F may implement against these tests.

Staged by explicit path: `crates/gridops-host-agent/tests/git_cache.rs`.
