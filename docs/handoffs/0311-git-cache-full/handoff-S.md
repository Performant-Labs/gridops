# Handoff-S: Phase 8 - Git cache: serve every checkout fetch shape from a full mirror

**Date:** 2026-12-10
**Branch:** feat/311-git-cache-full
**Issue:** #311
**Handoff-T reviewed:** docs/handoffs/0311-git-cache-full/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0311-git-cache-full/handoff-A.md (plan) and handoff-A-dup.md (anti-duplication)
**Handoff-F reviewed:** docs/handoffs/0311-git-cache-full/handoff-F.md
**Spec:** docs/handoffs/0311-git-cache-full/brief.md (issue #311 verbatim)
**Operator-facing report:** N/A (no visual surface; markdown handoff only)

## A precondition
Confirmed. `handoff-A.md` (plan review): PASS, 0 block and 10 warn. `handoff-A-dup.md` (anti-duplication): PASS, no parallel path; F extended `protocol::servable`, `Store::ready`/`refresh`, `store::upload_pack` and `proxy::{serve,from_mirror,pass_through}` in place, with no new module.

## T precondition
Confirmed. `handoff-T-green.md`: "Blocking issues: None". `git_cache` 15 passed, 0 failed; fmt, clippy (`-D warnings -A clippy::unused_async_trait_impl`) and workspace tests green. No code changed after T-green's run: `git diff 73273f3..HEAD` is three handoff/decision documents only.

## Visual-diff-tool precondition
N/A. This slice is a host-agent Rust module (`crates/gridops-host-agent/src/git_cache/`), its end-to-end tests and one doc section. There is no rendered surface, so no browser tool, Playwright capture or ImageMagick diff applies.

## Visual diff results
N/A (no visual surface).

## Preview / spec sanity check
The spec is the issue text. I found one internal tension and no source-of-truth defect:
- AC8 ("every existing git_cache test passes unchanged") conflicts with AC1: the old test `a_fetch_without_depth_1_is_passed_through_to_github` asserted that GitHub receives a full fetch, which AC1 reverses. A raised this (finding 8) and T resolved it by reading AC8 by its heading, "No regressions". I agree with that reading (see Spec compliance, AC8). This does not need ADVISORY-HOLD: the intent is unambiguous and nothing is blocked.
- GitHub's real protocol v2 advertisement, checked for this audit (`GIT_TRACE_PACKET=1 git -c protocol.version=2 ls-remote https://github.com/actions/checkout.git`): `fetch=shallow wait-for-done filter`, `ls-refs=unborn`, `server-option`, `object-format=sha1`. No `ref-in-want`, no `sideband-all`, no `packfile-uris`, no `bundle-uri`. This closes the assumption A, F and T all left open: git never sends `want-ref` to GitHub, so the `want-ref`/`deepen-not` pass-through is a safe guard, not a hot path. It also shows `filter` IS advertised, so real clients do send it.

## Spec compliance

Each row was checked against the diff (`4b0dd31..HEAD`), not only the handoffs.

| # | Requirement | Compliant | Evidence |
|---|---|---|---|
| Design | Mirror non-shallow the first time a request needs more than depth 1; one `--unshallow` (or full fetch) with the job's own `Authorization`, single-flight per repo | YES | `Store::refresh` chooses the mode from the mirror's state (`State::{Empty,Shallow,Whole}`, git's own `shallow` file): `--depth=1` while empty/shallow and depth 1 suffices, `--unshallow` once, no `--depth` after. Credential still only in the child's env via `command(config)`; same `ready` single-flight hand-off task. |
| Design | Refreshes are incremental afterwards; depth-1 works from a full mirror as now | YES | `(State::Whole, _) => incrementally`. A's finding 1 (a `--depth=1` refresh would re-shallow a full mirror) is handled and pinned by AC6's `!mirror_is_shallow()` check. |
| Design | Size limit / LRU eviction unchanged; docs give expected sizes | YES | `maintenance.rs` untouched; refreshes still write only `refs/gridops/want/<oid>` (A finding 7). Docs give sizes relative to a snapshot and how to measure (`size-pack`). They give no absolute figures, which is reasonable because sizes are per-repository. |
| Shapes 1-4 | `fetch-depth: 0`, `N`, unshallow/deepen, tags incl. `include-tag` | YES | `protocol::servable` widened to a whitelist returning `Fetch { wants, history, shape }`; e2e tests AC1-AC4 compare refs, objects, shallow state and `git fsck` against a direct fetch. |
| Shape 5 | PR merge refs as a `want` by oid; the mirror fetches the PR commit on a miss; `want-ref` if sent | YES | By oid (checkout's actual form, verified below); AC5 asserts the merge commit is in the mirror after the first job and served after. `want-ref` passes through, which A finding 6 requires (the mirror keeps no `refs/pull/*`, so it would resolve stale). GitHub does not advertise `ref-in-want`, so the case does not arise. |
| Shape 6 | `filter`: serve if upload-pack can, else pass through, say so in the docs | YES (not e2e-tested) | `blob:none`, `blob:limit=<n>[kmg]`, `tree:<n>` served via per-call `uploadpack.allowFilter`; `sparse:` and `combine:` pass through; documented. F's evidence is a raw upload-pack probe only. |
| Shape 7 | `deepen-since` / `deepen-not` | YES (not e2e-tested) | `deepen-since` served (raw probe); `deepen-not` passes through with the reason recorded (names a ref the mirror does not keep). Documented. |
| Serving | `git upload-pack` on the mirror; protocol v2 framing; GitHub authorization before serving; credentials only in a child's env, never logged | YES | `Authorization` check ahead of `ready` is unchanged. Decline reasons use only an argument's keyword (`keyword()`, capped at 40 chars), never a value. Log lines carry owner/repo, path and shape (filter specs are digit-validated). Token test retained and extended. |
| Serving | `ls-refs` passes through | YES | `Unservable::NotAFetch` routes it to GitHub at debug level. |
| Serving | Missing `want`: refresh once (single-flight), serve, else pass through | YES | `ready` returns `NotReady::{Unreadable,RefreshFailed,StillMissing,StillShallow}`; each passes through with its reason. |
| Serving | Unrecognised shape passes through unchanged | YES | Whitelist kept (A finding 3); AC7 asserts byte-identical upstream body and identical (status, body) vs a direct request. |
| Logging | One info line per served request (shape + bytes); one per pass-through with the reason | YES, with one deviation | Served line is written when the pack finishes, with the bytes sent (`, cut short` if the runner left). Declined fetches log one info line with the reason. Non-fetch traffic (ref listings, pushes) stays at debug with no reason, which A finding 4 prescribed so the info lines remain countable. **Deviation:** the "PR ref" shape name is not logged. A PR commit is a plain `want <oid>`, indistinguishable from any other want without parsing `ls-refs`. F recorded this; docs say "by its depth". Accepted. |
| AC1 | `fetch-depth: 0` identical to direct; repeat makes no upstream fetch | YES | `a_full_checkout_matches_one_from_github_and_its_repeat_never_reaches_github` |
| AC2 | `fetch-depth: N` gives N commits | YES | `a_depth_2_checkout_gets_two_commits_and_its_repeat_never_reaches_github` (`rev-list --count == 2`) |
| AC3 | `--unshallow` after depth 1 completes from the mirror | YES | `an_unshallow_after_a_depth_1_checkout_completes_from_the_mirror` |
| AC4 | `fetch-tags` and `+refs/tags/*`, annotated tags included | YES | `fetch_tags_brings_every_tag_in_reach_...` (depths 1 and 3; `v1` is a tag object); the refspec form is AC1's fetch. |
| AC5 | PR merge ref served, fetched into the mirror once on a miss | YES | `a_pull_request_merge_commit_is_fetched_into_the_mirror_once_and_then_served` |
| AC6 | Incremental refresh, asserted by upstream size | YES | `a_commit_pushed_after_the_mirror_went_full_is_fetched_into_it_incrementally`: 1-3 objects vs a 10-object snapshot, mirror stays whole, 5-commit history. |
| AC7 | Unrecognised shape and a real miss pass through, same result as no cache | YES | `an_unrecognised_fetch_and_a_real_miss_pass_through_and_get_githubs_answer`, with a control that a full-shape fetch is answered by the mirror. |
| AC8 | No regressions | YES, on T's reading | Eight existing tests are retained unchanged and green (depth-1 path, auth checks, gzip handling, concurrency, character-set refusal, listen address). `a_fetch_without_depth_1_is_passed_through_to_github` is removed and `no_token_reaches_a_log_line_...` is amended; both are explained in handoff-T-red.md. The removed test's behaviour ("an unservable shape reaches GitHub unchanged") survives in the AC7 test, with a control, so nothing is uncovered. A literal "unchanged" cannot hold alongside AC1. I judge AC8 on its heading, as A advised. **O: say so in the PR body.** |
| AC9 | Docs updated | YES, with two inaccuracies (advisory 2) | Git cache section: shapes table, shallow-then-whole mirrors, sizes, pass-through cases, log lines, the wait behind an `--unshallow` (A finding 9), `gc` repack cost on a whole mirror (A finding 7). |
| AC10 | fmt, clippy, workspace tests | YES | T-green: all green. F's two workspace timing failures did not reproduce and are in code this branch does not touch. |
| Scope | Inside `git_cache/`, its tests, its doc section | YES | Changed files: `git_cache/{mod,protocol,proxy,store}.rs`, `tests/git_cache.rs`, `docs/fleet-agent.md`, run documents. `store::git` and `mirror_path` keep their signatures (the `runner_cache` users are untouched). No dependency added. |

### The checkout sweep (the brief asks for it "in the PR")

F did not re-sweep, and T's sweep text claims v4-v7 but is accurate only for v4/v5. I read `src/git-command-manager.ts`, `src/git-source-provider.ts` and `src/ref-helper.ts` at tags v4, v5, v6 and v7 for this audit, and traced real git 2.53 requests. **O should paste this section, not F's or T's text, into the PR body.**

Every version runs `git -c protocol.version=2 fetch <flags> origin <refspecs>` with these flags:

- `--no-tags`: v4/v5 unless `fetch-tags: true` or the refspecs include `+refs/tags/*:refs/tags/*`. **v6/v7: always** (tags come only via an explicit `+refs/tags/*:refs/tags/*` refspec).
- `--prune --no-recurse-submodules`, and `--progress` when progress is shown.
- `--filter=<spec>` when the `filter` input is set, **or `blob:none` whenever `sparse-checkout` is set** (all versions).
- `--depth=<N>` when `fetch-depth` > 0; otherwise `--unshallow` when `.git/shallow` exists.

Refspecs:

- `fetch-depth: 0`: `+refs/heads/*:refs/remotes/origin/*`, `+refs/tags/*:refs/tags/*`, and for `refs/pull/<n>/*` also `+<sha>:refs/remotes/pull/<n>/merge`. If the ref no longer matches the sha, a second fetch follows with the targeted refspec.
- `fetch-depth: N`: `+<sha>:refs/remotes/origin/<branch>`, or `+<sha>:refs/remotes/pull/<n>/merge`, or (v4/v5) `+<sha>:refs/tags/<t>`; v7 uses `+refs/tags/<t>:refs/tags/<t>` for a tag ref. v7 with `fetch-tags: true` puts `+refs/tags/*:refs/tags/*` first.

Protocol v2 `fetch` requests they produce (the first three traced with git 2.53; none of these shapes carries `want-ref`, since GitHub does not advertise `ref-in-want`):

| Case | Request arguments |
|---|---|
| depth 1 | `thin-pack`, `no-progress`, `ofs-delta`, `deepen 1`, `want <sha>`, `done` |
| depth 1 with `filter` / `sparse-checkout` | the above plus `filter blob:none` |
| lazy blob fetch during `git checkout` in a sparse or partial clone | `shallow <commit>`, `filter blob:none`, `want <blob oid>` for each blob, **no `deepen`** |
| depth N | `deepen N` |
| `fetch-depth: 0` | `want` for each branch tip and tag object, no `deepen`; `have`s on later fetches |
| `--unshallow` in a shallow workspace | `shallow <oid>` lines, `deepen 2147483647` |
| v4/v5 `fetch-tags: true` | `include-tag`, and tag objects as `want`s |
| v6/v7 `fetch-tags: true` | `deepen N` (or none), `want` for every tag object plus the sha, **no `include-tag`** |

## Test-quality audit (`testing/test-quality.md` section 7)

| Test | Names one behaviour | Fails in isolation, right reason | Tier-correct | Behavioural |
|---|---|---|---|---|
| `a_full_checkout_matches_one_from_github_and_its_repeat_never_reaches_github` (AC1) | yes | RED: "second job's full fetch reached GitHub" | e2e, required by the brief | same refs/objects/shallow state/fsck as a direct fetch; upstream call count |
| `a_depth_2_checkout_gets_two_commits_...` (AC2) | yes | RED confirmed | e2e | yes |
| `an_unshallow_after_a_depth_1_checkout_...` (AC3) | yes | RED confirmed; T's mutation (`--unshallow` to `--depth=1`) turned this and the AC4 test red | e2e | yes |
| `fetch_tags_brings_every_tag_in_reach_...` (AC4) | yes | depth-3 step RED; depth-1 step is a deliberate regression guard, noted by T | e2e | yes |
| `a_pull_request_merge_commit_is_fetched_into_the_mirror_once_...` (AC5) | yes | RED: "merge commit not in the mirror" | e2e | yes |
| `a_commit_pushed_after_the_mirror_went_full_...` (AC6) | yes | transfer check fails on today's snapshot refresh (10 objects), shown by T's validity probe | e2e | upstream pack size and mirror state, not internals |
| `an_unrecognised_fetch_and_a_real_miss_...` (AC7) | yes | RED on the control | e2e | byte-identical upstream body and identical answer |
| `no_token_reaches_a_log_line_...` (amended) | yes | pass-through case now really passes through (asserted) | e2e | yes |

Per suite: seven new tests for seven ACs, one removed, one amended. That is proportionate for a feature story. I found no smell: no assertion-free or tautological test, no duplicate-signal sibling, no snapshot test. The call counts are effects ("GitHub was not reached"), not mock-shaped assertions. There is no "delete or merge" finding. Two coverage gaps are in advisory 3; they are not in the ACs, and the failure mode there is a graceful pass-through.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP surface change; the proxy's external behaviour is "same answer as GitHub". |
| Error handling | PASS | Every decline carries a reason (`Declined`, `NotReady`, `Unservable`); a failed refresh, a still-missing object, a still-shallow mirror and a silent upload-pack all pass through unchanged and are logged. |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | A: PASS (plan) and PASS (anti-duplication). Layering kept: `protocol` (pure parse) to `proxy` (orchestrate, authorize, log) to `store` (mirror I/O); `store` does not import `protocol`. No conflict between my findings and A's. |
| Code organization | PASS | Small, documented helpers; module headers updated to the new design; no TODO/FIXME/dbg/println, no `unwrap`/`expect`/`panic`/`unsafe`/`#[allow]` in added source lines. |
| Security | PASS | Authorization check precedes serving; the job's header reaches only a child's environment; decline reasons and log lines name keywords and paths, never values; object ids are validated to 40 hex characters before they become refspec text; an unclear GitHub authorization answer declines to pass-through. |
| Performance | PASS with notes | Incremental refresh after the first whole fetch. See advisories 1 and 4. |
| Visual regression | N/A | |
| Naming consistency | PASS | `history`, `shape`, `Unservable`, `NotReady`, `State` read plainly and match the brief's vocabulary (depth-1, full, deepen N, unshallow, tags, filter). |
| Test quality (section 7) | PASS | See the audit above. |

## Scope check
F delivered the brief's scope: the four `git_cache` objects, the e2e tests, the doc section. Nothing outside `git_cache/`, its tests and its docs changed, which respects the instruction to keep clear of #310. Nothing is under-delivered against the ACs. The shape-sweep deliverable (PR text) was only partly done by F and T; this handoff supplies the verified version.

## Verdict

PASS - all ten acceptance criteria are met, the implementation matches the design, and quality is acceptable. Ready for O to commit and open the pull request.

Before opening the PR, O should (a) paste the verified sweep above into the PR body, (b) state that AC8 was read as "No regressions" and name the one replaced and one amended test, and (c) keep the "PR ref" log deviation visible. The advisories below are non-blocking; advisory 1 deserves its own issue.

## Advisory notes

1. **A sparse-checkout or partial-clone job makes the mirror whole when it does not need to (follow-up issue recommended).** Checkout sets `filter blob:none` whenever `sparse-checkout` is set, and `git checkout` then lazily fetches blobs. I traced that request: `shallow <commit>`, `filter blob:none`, `want <blob>`..., no `deepen`. `protocol::Arguments::fetch` classes any request without `deepen` as `Depth::Full`, so `history` is true, and `Store::ready` runs `--unshallow` on a shallow mirror. That is a full-history download for a request that needs no history. I confirmed a shallow mirror answers the same lazy fetch correctly (files checked out, `git fsck` clean, mirror still shallow), so the trigger is avoidable. The result is correct, so this is not a rework item; the cost is one extra whole-history download per repository per machine, which for a large monorepo on a slow uplink can be long and holds that repository's single flight. It matches the brief's literal model ("no `deepen` = full") and the docs ("every shape but `depth-1`"), so I did not block on it. A fix would decide `history` from the wants' object types (`missing()` already runs `cat-file --batch-check`), needing no new state. This is a design change beyond the brief, hence a follow-up issue rather than a rework cycle.
2. **Docs table, two inaccuracies for checkout v6/v7 (fix in the PR or a follow-up).** The "`fetch-tags: true`" row describes the v4/v5 form (`include-tag`, logged as `..., tags`). On v6/v7 the fetch always has `--no-tags`, and `fetch-tags: true` adds `+refs/tags/*:refs/tags/*` to the refspecs, so it is served and logged as plain `deepen N` or `depth-1`. The table also does not mention `sparse-checkout`, which implies `filter blob:none` and the lazy fetch in advisory 1. Both are served correctly; only the description is off.
3. **No durable test for shapes 6 and 7 or the `want-ref`/`deepen-not` pass-through.** `filter`, `deepen-since`, `deepen-relative` and the two ref-naming pass-throughs were checked only by F's one-off raw upload-pack probe. T excluded them as not in the ACs, and the stand-in GitHub does not advertise `filter`. The failure mode is graceful: a regression makes upload-pack fail and the request pass through. A cheap guard would be cases in the AC7 test through `Fixture::request` (a `filter blob:none` request answered by the mirror, `want-ref` and `deepen-not` byte-identical at GitHub). The `servable` parser has no unit tier and never had one; `pub(super)` items cannot be reached from `tests/`. Not blocking.
4. **A full fetch of a repository with a very large number of refs may exceed the argument limit.** The refresh passes one `+<oid>:refs/gridops/want/<oid>` refspec (about 100 bytes) per missing want on the command line; roughly 20 000 wants would reach the typical 2 MB limit, the spawn would fail, and the fetch would pass through (correct, slower, repeated on each job). `git fetch --stdin` would remove the limit. Not a regression, since those fetches passed through before.
5. **F's recorded known issues** (a boundary GitHub has lost keeps a mirror shallow until its want ref expires; a first depth-1 fetch of a root commit makes the mirror read as whole) are correct-but-slower edge cases, untested and accepted. Whether GitHub advertises `ref-in-want` is now answered: it does not.
6. **Production git is 2.43; all tests ran on 2.53.** The per-call upload-pack settings and `--unshallow` semantics used here exist in 2.43, but the first run on the lossy host is worth watching: count `Git cache: served a ... fetch` lines against `passed a fetch ... (reason)` lines.
7. **Tidy-up for T/F in a later story, no action now:** the "PR ref" shape could be named later if `ls-refs` is ever parsed.
