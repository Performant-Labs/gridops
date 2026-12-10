## A (Phase 3, up-front plan review) — 2026-12-10
- **Decided:** PASS, 0 block and 15 warn findings (handoff-A.md).
  - The plan extends `Store::ready`/`refresh`/`create`, `store::upload_pack`/`UPLOAD_PACK_CONFIG`, the `Store` in-memory maps, maintenance's `exclusive`/`mirrors` and `proxy::serve`'s streaming task, all inside `git_cache/`; no parallel path.
  - Key directions:
    - serve and check from one config constant through the env seam (`pack.useBitmaps=false` in `UPLOAD_PACK_CONFIG` and in the on-disk mirror config);
    - build the rebuild in `.creating-<uuid>` staging and swap old→aside and staging→path in one exclusive-lock hold;
    - start the rebuild only from `Store::ready` with that request's header, never from a `Store` field or the check task;
    - move `exclusive()` into `Store` (dependency direction);
    - one `Store` trigger for checks, which also covers restart.
- **Assumed:**
  - The brief is the set-aside copy at `refs/aftersight/interrupted/315-A_ARCH-2` (d606cb7). `brief.md` is absent from the worktree, and that copy's spec matches issue #315's body verbatim.
  - git 2.43 serves no differently from the 2.53 probes. Serving runs on the host's git, so this matters only for client-side checks.
- **Hedged:**
  - AC1(b) cannot hold once item 0 works unless the check also fails on a present bitmap. Raised as a warn for T, F and S with a reconciling reading, not a block: it is a spec matter outside A's dimensions, as with #311's AC8 finding.
  - AC3 most likely cannot fail on ec57fac (probe), so T records why.
  - The cost of the check after every incremental refresh is left to O.
- **Evidence:**
  - Read `brief.md` (from d606cb7), all of `git_cache/{mod,store,proxy,maintenance}.rs`, `tests/git_cache.rs` (harness, fixtures, token test), `docs/fleet-agent.md` § Git cache, `verified_tree.rs` (head), #311's handoff-A, handoff-A-dup and decisions.md.
  - `gh issue view 315` body diffed against the brief.
  - Scratch-repo probes (git 2.53): stale bitmap after gc-while-shallow then unshallow reproduces `Could not read <oid>` (bitmap 53 vs 131 objects). `pack.useBitmaps=false` in upload-pack's own env fixes it, but on a local-path `git fetch` it does not reach upload-pack. Deleting the bitmap fixes it. gc with `repack.writeBitmaps=false` drops the old bitmap. Without the gc, unshallow of one want completes every earlier tip.

## T (Phase 4, RED) — 2026-12-10
- **Decided:** RED is valid. 9 new e2e tests are in `tests/git_cache.rs`.
  - 8 fail on their feature assertion: AC1(a), AC1(b), AC4/5, the AC6 trigger, AC6 config, AC6 one-time delete, AC6 serve-time, and design item 4.
  - AC3 passes on ec57fac. AC3 allows this when the reason is recorded: unshallow deepens every `shallow` line.
  - 6 existing tests wait with `until_served` before asserting that a repeat history fetch is served (AC5), and they still pass on ec57fac.
  - The recording `git` can hold `upload-pack`/`pack-objects`. That makes the background check observable and holdable (AC4).
- **Assumed:**
  - Brief = d606cb7 (`refs/aftersight/interrupted/315-A_ARCH-2`), since `brief.md` is absent from the worktree.
  - "Opened" = first use in this process (A finding 6).
  - The check fails while any `*.bitmap` is present (A finding 11). A bitmap appearing after verification does not unverify the mirror, so it is served without bitmaps (A finding 13).
  - The check makes a pack with `upload-pack` or `pack-objects` (A finding 1).
  - WARN wording: a failed check names `owner/repo` and contains "verif", plus the missing object's id when there is one. A serve failure names `owner/repo` and `upload-pack`.
- **Hedged:**
  - The commit-graph, multi-pack-index, `.rev` and `.keep` are recorded as unable to go stale. The multi-pack-index bitmap can, and it is covered as a `*.bitmap`. F's review may overturn this, in which case T adds tests at Phase 6.
  - The AC4 hold presumes that neither the refresh nor the pass-through runs `upload-pack`/`pack-objects` at top level.
- **Evidence:**
  - RED run: `cargo test -p gridops-host-agent --locked --test git_cache` gave 16 passed, 8 failed; exact lines are in handoff-T-red.md. fmt and clippy are clean.
  - Scratch probes (git 2.53): a stale pack bitmap and a stale midx bitmap both reproduce "did not send all necessary objects", and `pack.useBitmaps=false` serves both whole. A missing object makes upload-pack write `packfile` then die with 128. Nested git children bypass the PATH wrapper. A shallow repository writes no commit-graph.
  - The first RED run showed that AC1(b) needs the PR merge refspec: without it, `v0` (an unbitmapped want) makes the served pack whole.

## F (Phase 6, implement) — 2026-12-10
- **Decided:** the 24 git_cache tests are GREEN; production changes are confined to `git_cache/{store,proxy,maintenance,mod}.rs` and the doc section.
  - Item 0:
    - `pack.useBitmaps=false` in `UPLOAD_PACK_CONFIG` (env seam);
    - one `MIRROR_CONFIG` written by an idempotent `configure()`, which also deletes `*.bitmap`;
    - `configure()` runs from `create()`/rebuild staging, on a job's first use (`OnceCell`), and in a start-up sweep inside `start()`;
    - gc runs with `repack.writeBitmaps=false` per call.
  - Items 2 and 3: an in-memory `Verification` per mirror (generation bumped by every refresh and by a failed serve). A history fetch is served only when the mirror is verified at its generation; otherwise it is passed through while a single-flight check or rebuild runs in the background.
  - The check: it fails on any bitmap; otherwise `pack-objects` (with `UPLOAD_PACK_CONFIG`) → `index-pack` into `.verifying-*`, then `fsck --connectivity-only` there, naming the first missing object.
  - The rebuild: a non-shallow fetch of the request's wants into `.creating-*` with the request's header, then the check, then a swap under one exclusive hold. The next rebuild waits 10 min after a failed one.
  - Item 1: the unshallow also fetches the `shallow` file's commits; if that fails, it retries with only the asked-for objects.
  - Item 4: a WARN plus `unverify` when upload-pack fails after it started sending; a runner that went away stays at debug.
- **Assumed:**
  - Brief = d606cb7.
  - T's readings 1–5 (opened = first use; the check fails on any `*.bitmap`; a bitmap that appears after verification does not unverify; the check uses `pack-objects`; the WARN wording).
  - "The wants" in item 3 are the triggering request's wants.
  - gc does not change reachability, so it does not unverify.
- **Hedged:**
  - The start-up sweep moved from the maintenance task (A finding 7) into `start()`, because the background sweep raced the tests' planting (1 failure in 7 runs). `start()` still never fails on it.
  - The rebuild does not hold the `refresh` mutex while it fetches (A finding 2 suggested it), so depth-1 misses are not held for minutes. The swap's exclusive lock excludes an in-flight refresh.
  - `gridops-core`'s lock-timing test failed in its crate's full parallel run on a loaded host (load average 13–16 on 16 cores). It passes alone, and that crate is untouched.
- **Evidence:**
  - Runs after the last edit: `cargo fmt --all --check` clean, workspace clippy clean, host-agent lib 32/32, git_cache 24/24 ×5. Before it: 12/12 runs, plus the workspace runs.
  - Probes (git 2.53): pack-objects names `Could not read <missing>`; fsck names `missing <type> <oid>`; a stale-bitmap pack indexed into scratch fails fsck, and with `useBitmaps=false` it passes; blobs work as wants; no commit-graph is written while shallow.
  - Check time on a 248 MiB aftersight bare clone: about 4.0 s.
  - evidence.md lists the unchanged-source facts the change relies on.

## T (Phase 7, GREEN + Tier 2)

- **Decided:**
  - The suite is GREEN: git_cache 24/24 in 10 runs, host-agent lib 32/32, all host-agent binaries ok; fmt and workspace clippy clean.
  - I repaired one test of mine, `a_stale_bitmap_in_a_verified_mirror_is_never_used_to_serve`: it now unsets the mirror's own `pack.useBitmaps` before planting the stale bitmap, so the serve-time setting is pinned alone.
  - Verdict PASS: no production change is needed.
- **Assumed:**
  - The `gridops-core` lock-timing failure is load-related and unrelated to this change (passes alone, crate untouched).
- **Hedged:**
  - AC9 (git 2.43, a real seeded fetch) is not run here; it stays with the operator's session.
- **Evidence:**
  - Mutation 1 (serve history without verification): 3 tests fail. Mutation 2 (drop `pack.useBitmaps=false` from `UPLOAD_PACK_CONFIG`): before the repair 24/24 stayed green (the mirror config covered it), after the repair the stale-bitmap test fails with "Failed to traverse parents of commit". Production was restored after each.

## A-dup (Phase 7) - 2026-12-10
- **Verdict:** PASS. F extended `Store::ready`/`refresh`/`create`, the `command()` seam, `exclusive` and the maintenance walker; no parallel path.
- **Warns:** `maintenance::exclusive` wrapper is thin; the walker hoist is reused, not duplicated.
