# Handoff-S: Phase 8 - Never serve history from an unverified Git cache mirror (#315)

**Date:** 2026-12-10
**Branch:** fix/315-git-cache-verify
**Issue:** #315
**Handoff-T reviewed:** docs/handoffs/0315-git-cache-verify/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0315-git-cache-verify/handoff-A.md (plan) and handoff-A-dup.md (anti-duplication)
**Handoff-F reviewed:** docs/handoffs/0315-git-cache-verify/handoff-F.md
**Operator-facing report:** not applicable (no visual surface)
**Spec read:** the body of issue #315 (`gh issue view 315`). `docs/handoffs/0315-git-cache-verify/brief.md` is not in the worktree. A, T and F all worked from the set-aside copy at `refs/aftersight/interrupted/315-A_ARCH-2`, which A diffed against the issue body. I judged against the issue body itself.

## A precondition
Confirmed. A returned PASS on the plan (0 block, 15 warn) and A-dup returned PASS on the diff (0 block, 2 warn).

## T precondition
Confirmed. T-green reports "Blocking issues: None". Tier 1 and Tier 2 passed; the one unrelated `gridops-core` lock-timing test is recorded below.

## Browser-tool and visual-diff-tool preconditions
Not applicable. The change is a Rust crate (`gridops-host-agent`'s Git cache) and a docs section. There is no rendered surface, so no visual diff, no HTML report and no CANNOT-AUDIT.

## Spec / source-of-truth sanity check
I checked the spec before auditing the code. It has one defect that A already named (A finding 11), and it has a workable reading, so it is not an ADVISORY-HOLD.

- AC1(b) plants a bitmap written while the mirror was shallow and expects the fetch to be passed through and the failed verification to be logged. Design item 0 deletes every bitmap when the cache opens a mirror and serves without bitmaps. Taken alone, those two cannot both hold.
- The reconciling reading, settled in handoff-T-red and followed by F: item 2's "a second guard, not the fix" includes a guard that fails the check while any `*.bitmap` is present. The cache never writes one, so a bitmap that appears after a mirror was opened came from outside.
- I accept this reading. It is consistent with the issue's own text ("a mirror can be complete on disk and still serve incomplete packs"), and it makes AC1(b) testable. It costs one rebuild if an external actor plants a bitmap after the mirror was opened. It does not affect correctness, because a verified mirror is served with `pack.useBitmaps=false` anyway (the repaired serve-time test pins that).

## Independent verification I ran

All commands ran through the run's build environment and process guard, on git 2.53.0 (host `host-c`).

| Check | Result |
|---|---|
| `cargo fmt --all --check` | clean |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | clean, no warnings |
| `cargo test -p gridops-host-agent --locked` (every binary) | all ok: lib 32, dispatch 8, docker_gitlab 11, docker_runtime, git_cache 24, package_cache 17, playwright_cache 11, runner_cache 17, version 1 |
| `gridops-core` `classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`, alone | passes (1 passed). It is the timing test F and T saw fail under load. `gridops-core` has no diff in this change. |
| `git_cache` suite, 20 more runs (4 rounds of 5 in parallel, on a host at load average 9) | 20 of 20 ok, 24/24 each |
| `no_token_reaches_a_log_line_a_childs_arguments_or_a_file`, 48 runs (6 rounds of 8 in parallel) | 48 of 48 ok (the racy-in-principle test; see advisory 4) |
| **The new test file against the unchanged production code** (`git archive 26ddd8f`, new `tests/git_cache.rs` copied over it, fresh mtimes) | `16 passed; 8 failed`. The 8 failures are exactly T-red's: AC1(a), AC1(b) ("did not send all necessary objects"), AC4/5, the AC6 trigger ("did not send all necessary objects"), AC6 config, AC6 one-time delete, AC6 serve-time, and design item 4. The 15 existing tests and AC3 pass there. This confirms "each must fail without the change" independently. |
| Commit-graph probe (scratch repository, git 2.53) | In a depth-1 repository, `commit-graph write --reachable` and `gc --prune=now` wrote no commit-graph (`objects/info` held only `packs`); `gc` did write a bitmap. After `fetch --unshallow`, `gc` wrote a commit-graph and `commit-graph verify` passed. This matches A's, T's and F's probes. |

Housekeeping: my base-code comparison reused the run's cargo target directory, so I ran `cargo clean -p gridops-host-agent -p gridops-core` and re-ran the suite on the worktree afterwards (24/24). `git status` is clean, and every scratch directory was removed by a `trap`.

## Spec compliance

| Spec item | Where | Compliant |
|---|---|---|
| **0. Bitmaps off: config, new and existing mirrors** | `MIRROR_CONFIG` (`repack.writeBitmaps=false`, `pack.useBitmaps=false`, plus the old keys) is written by one idempotent `configure()`. It runs from `staging()` (so `create()` and a rebuild's new mirror), from `Store::open()` on a mirror's first use in this process, and from `maintenance::configure_all()` in `start()`. | YES |
| **0. Every existing `*.bitmap` deleted once, idempotent, at agent start and when a mirror is opened** | `configure()` deletes every `objects/pack/*.bitmap` (pack and multi-pack-index). `start()` awaits `configure_all` before returning. `open()` is a per-mirror `OnceCell` and is not set while the mirror has no `HEAD`. | YES. The start-up sweep is in `start()`, not the maintenance task: a documented deviation from A finding 7, with a recorded reason (1 flake in 7 runs when it was in the background). `start()` still fails only when it cannot start, and logs and continues on every sweep failure. |
| **0. Serving `upload-pack` always runs with `pack.useBitmaps=false`** | In `UPLOAD_PACK_CONFIG`, through `command()`'s environment seam. The brief says `-c`; A finding 1 directs the env form because a `-c` argument breaks `command()`'s "config never in arguments" rule, and A's probe shows the effect is the same. | YES (deviation approved by A, pinned by test) |
| **0. gc writes no bitmap** (beyond the brief) | `tidy`'s gc runs with `repack.writeBitmaps=false` per call. | YES |
| **0. Review of every other derived index** | Commit-graph: none is written or read while shallow (three probes plus mine), a mirror never goes back to shallow, a rebuild is a fresh repository. Multi-pack-index: without a bitmap it records pack and offset only; with a bitmap it is a `*.bitmap`, so the three measures cover it (T planted a stale one and the tests pin it). `.rev`: a function of one pack's bytes. `.keep`: a marker. Reasons are recorded in handoff-T-red, handoff-F and `docs/fleet-agent.md`. | YES |
| **1. Make it whole correctly** | `refresh` adds every commit in the `shallow` file to an unshallow fetch, each to its own want ref, and retries with only the asked-for objects if that fetch fails (a recomputed PR merge commit). | YES |
| **2. Verify before trusting, off the critical path** | A per-mirror `Verification` (generation, verified-at, checking, broken, rebuilding) sits beside `served`/`refreshed`. `refresh` bumps the generation, so the check runs after the unshallow, a first full fetch, a rebuild and every incremental refresh, and for every mirror after a restart. `ready()` ends in `servable()`: a history fetch is served only when verified at the current generation, otherwise it passes through and a single-flight background check starts. Depth-1 serves skip it. The check makes the pack as a client gets it (`pack-objects` with `UPLOAD_PACK_CONFIG`), indexes it into a scratch repository and runs `fsck --connectivity-only` there, so it proves what a client receives, not just what is on disk. | YES |
| **3. On failure: warn naming the repository and first missing object; pass through; rebuild; concurrent fetches pass through** | `verify()` logs `Git cache: verifying owner/repo failed (first missing object <oid>); …` at warn. The next history fetch starts the rebuild with its own header: a non-shallow fetch of its wants into `.creating-<uuid>`, a check, then a swap under one hold of the exclusive lock. Concurrent history fetches pass through (`Rebuilding`). | YES. The new mirror is built beside the old one, not "move aside, then build": A finding 2 (the path would sit empty for minutes and a depth-1 job could recreate it). |
| **4. Serve check: warn when upload-pack fails after it started sending** | `proxy::serve`'s streaming task tells "the runner went away" (debug) from "upload-pack failed" (warn, naming `owner/repo` and `upload-pack`, and unverifying the mirror). | YES. It also fires for a shallow mirror, which is benign over-reporting (advisory 6). |
| **5. Root cause** | Stale bitmap, recorded; item 0 removes the class, items 1 to 3 are defence in depth. | YES |
| **6. Keep everything else from #311** | Shapes, pass-through rules and single-flight are unchanged (the 15 existing tests pass; six now call `until_served` first, with their assertions unchanged). Credentials stay in the child environment: the token test passes, the check holds none, and the rebuild holds the triggering request's header in a `SecretString`, with its lifetime stated in the docs (A finding 3). | YES |
| **AC1 (a)/(b)** | `a_whole_looking_mirror_missing_a_parent_…` (asserts a clone that passes `git fsck`, a warn naming `acme/widgets` and the missing commit) and `a_whole_mirror_with_a_bitmap_from_its_shallow_days_…` (a real gc-while-shallow, then an unshallow outside the cache, with the stale bitmap premise checked). | YES |
| **AC2** | The same two tests continue to `until_served`, which requires a fetch with no upload-pack fetch reaching GitHub, then `fsck`. | YES |
| **AC3** | `several_depth_1_tips_made_whole_by_a_history_fetch_of_one_…` checks `fsck --connectivity-only`, per-tip `rev-list --count` equal to GitHub's, and a served full fetch. It passes on the unchanged code; the brief allows this "if it can't [fail], record why", and handoff-T-red records why (upload-pack answers `deepen 2147483647` by unshallowing every `shallow` line the client sends). | YES |
| **AC4** | `a_history_fetch_while_the_mirror_is_verified_…` holds pack making: both history fetches answer within 20 s from GitHub, a pack is made with no fetch served (so the check ran), and the next fetch after release is served. | YES |
| **AC5** | The same test pins that verification ran. Every existing git_cache test passes. | YES |
| **AC6 trigger** | `a_mirror_gcd_while_shallow_then_made_whole_serves_a_whole_full_fetch` runs the maintenance gc command while shallow. I confirmed it fails on the unchanged code with "did not send all necessary objects". | YES |
| **AC6 class pins** | Config (`every_mirror_new_or_existing_…`), one-time delete of a pack bitmap and a multi-pack-index bitmap (`the_bitmaps_an_existing_mirror_holds_…`), and serve-time (`a_stale_bitmap_in_a_verified_mirror_…`). T repaired the last one by mutation so it pins the serve-time setting on its own. | YES |
| **7. Docs** | `docs/fleet-agent.md` § Git cache now states that history is served only from a verified mirror (and what the check does), the rebuild, the no-bitmap rule and the index review, the new pass-through reasons, every new log line, the header lifetime, and the disk use of a check or rebuild (with the 6 h leftover removal). | YES |
| **8. Checks** | fmt, clippy and host-agent tests pass (above). | YES |
| **9. Before staging (operator's session)** | git 2.43 and a real `fetch-depth: 0` of aftersight against a mirror seeded the way the lossy host's was. No one in the pipeline ran it. | OPEN, by the brief's own words: "done by the operator's session, recorded in the PR" |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No endpoint changes. `git_cache::{start, Config, Handle, mirror_path, git}` keep their signatures. `start()` now awaits the configure sweep; its doc comment says so. |
| Error handling | PASS | A failed check marks the mirror broken and warns with the repository and first missing object. A failed rebuild removes its staging directory and waits 10 min before the next. A failed swap puts the old mirror back. No `unwrap`/`expect`/`panic!`/`unsafe` in the new code (grep clean). |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | A: PASS on the plan, A-dup: PASS on the diff. I found nothing that conflicts with either. |
| Code organization | PASS | Everything is in `git_cache/{store,proxy,maintenance,mod}.rs` and the doc section. One fetch builder (`Store::fetch`), one staging (`staging()`), one command seam (`command()` with `UPLOAD_PACK_CONFIG`) shared by serving and the check, one lock helper (`Store::exclusive`). `store` imports neither `maintenance` nor `protocol`. No TODO/FIXME/`dbg!`/`println!`/`#[allow]` in the diff. |
| Security | PASS | No credential is stored in a `Store` field or used by the check. The rebuild's header lives in a `SecretString` for the rebuild's life, and the docs' Security bullet says so. `no_token_reaches_…` passes (48 stress runs). Git runs through the one `command()` seam, with `GIT_*` stripped and the user's and system's config off. |
| Performance | PASS, with advisory 2 | Check time measured by F: about 4 s on a 248 MiB bare clone (the lossy host's is slower). It runs in the background; no job waits for it. |
| Visual regression | N/A | No visual surface. |
| Naming consistency | PASS | The "Git cache:" log prefix, plain-verb names (`verify`, `rebuild`, `check`), dot-prefixed work directories without `.git` (so `mirrors()` skips them). |
| Test quality (`testing/test-quality.md` §7) | PASS | See below. |

### Test quality (§7)

- **One behaviour each, failing for the right reason.** I re-ran the suite on the unchanged production code: 8 of 9 new tests fail there, on their feature assertion. The ninth (AC3) is green by design (see the spec table). T-green's two mutations also hold: serving history without verification fails 3 tests, and removing `pack.useBitmaps=false` from `UPLOAD_PACK_CONFIG` fails the repaired serve-time test.
- **Tier.** Every new test is end-to-end with real git, real TLS and `git http-backend`, which is the tier the brief requires (AC1 to AC6) and the cheapest that can see "what a client receives". `first_missing` is a pure function, but the AC1(a) test already pins its output (the missing object's id in the log line), so a unit test would only duplicate that signal.
- **Non-duplicative.** AC1(a) and AC1(b) share `passed_through_then_rebuilt` instead of copying it. The config, one-time-delete and serve-time tests each pin a separate layer. I found no test to delete or merge.
- **Behavioural.** The tests assert what the client gets (`git fsck`, `same_result` against a direct fetch), what reaches GitHub, and the warning's content. The one structural coupling is the AC4 hold, which stops the cache's `upload-pack` and `pack-objects` calls; the brief's AC4 needs a hold point and T recorded the reading (reading 4).
- **Proportionality.** Nine new tests for nine spec behaviours; six existing tests gain one `until_served` call each with their assertions unchanged.
- **Smells.** None of delete-on-sight class. The polls (`until_served` 60 s, `SOON` 20 s) are deadline-bounded waits for background work, not fixed sleeps.

## Scope check
F delivered the brief's scope and no more. Files changed: the four `git_cache` source files, `tests/git_cache.rs` and the doc section. The out-of-scope items are untouched (sparse-checkout and partial-clone whole-making; which fetch shapes are served). F's additions beyond the brief are small guards: gc's per-call `repack.writeBitmaps=false`, the 10 min rebuild back-off, the 6 h leftover removal, and unverifying after a failed upload-pack. Each is documented, and none changes a #311 behaviour.

## Verdict

PASS. All acceptance criteria that this pipeline can verify (AC1 to AC8, and design items 0 to 6) are met and spec-compliant. Fmt, clippy and tests are clean, the new tests fail on the unchanged code as required (AC3 excepted, as the brief allows), and the code is organised and secure. Ready for O to commit. AC9 stays open for the operator's session, as the brief says.

## Advisory notes
Non-blocking.

1. **AC9 is not done and is the real-world proof.** Run the git_cache tests on git 2.43 (the pl-runner client) as well as 2.53, and a real `fetch-depth: 0` of aftersight through the cache against a mirror seeded the way the lossy host's was (depth-1 tips, then gc'd, then made whole). Record it in the PR. One thing to watch on 2.43: `first_missing()` reads git's wording ("Could not read <oid>", "missing <type> <oid>"). If 2.43 words it differently the check still fails the mirror and rebuilds it, but the log line would lose the object id, and AC1(a)'s test asserts that id.
2. **A history fetch that triggers a refresh always goes to GitHub, by the brief's design.** Every incremental refresh unverifies the mirror, so the job whose new commit caused the refresh waits for it and is then passed through, and history fetches go to GitHub for the length of the check (about 4 s on aftersight, more on the lossy host). A follow-up could scope the check to what a refresh added. This is O's call, as A finding 14 and F say.
3. **AC3's test also cannot tell item 1's code from its absence.** It is green on ec57fac, as the brief allows. By reading, and by A's probe (d) and T's, removing the `shallow_commits` expansion would not fail it either, because every depth-1 tip already has a want ref and the unshallow deepens every `shallow` line. Item 1 stays as defence in depth, and the test guards its outcome. I did not run that mutation myself.
4. **`no_token_reaches_a_log_line_…` is racy in principle.** It walks every file under the root with `fs::read` while a background check may still be removing its `.verifying-*` scratch directory. It passed 48 of 48 runs here, plus F's and T's. If it ever flakes, the fix is test-only: wait with `until_served` before the walk, or skip a file that is gone.
5. **Every check failure marks the mirror broken, including a timeout or a full disk.** The next history fetch then downloads the whole history. The 10 min back-off bounds that, and "a broken mirror can cost speed, never a failed job" holds. Worth knowing if the lossy host's disk runs tight, since a rebuild needs a second copy of the mirror (the docs say so).
6. **The item 4 warning also fires for a shallow mirror** (the spec says "whole mirror"). It is benign over-reporting, and unverifying a shallow mirror has no effect.
7. **`maintenance::exclusive` remains as a thin logging wrapper over `Store::exclusive`** (A-dup finding 1). A later tidy could fold it into its caller.
8. **The brief file was never committed to the worktree.** `docs/handoffs/0315-git-cache-verify/brief.md` is absent, and A, T and F each read `refs/aftersight/interrupted/315-A_ARCH-2` instead. For O: the run-state helper set it aside twice. It may be worth a look before the PR, since the PR body is where AC9 is to be recorded.
