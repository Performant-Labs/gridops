# Handoff-T-red: Phase 4 - Git cache: serve every checkout fetch shape from a full mirror

**Date:** 2026-12-10
**Branch:** feat/311-git-cache-full
**Brief / wireframe reviewed:** docs/handoffs/0311-git-cache-full/brief.md (issue #311 verbatim); no wireframe (no UI); docs/handoffs/0311-git-cache-full/handoff-A.md

## A precondition

Confirmed: A returned PASS on the plan (Phase 3), 0 block and 10 warn findings. Findings 1 (a depth-1 refresh must not re-shallow a full mirror), 7 (the want-ref namespace) and 8 (AC8 against the old pass-through test) are acted on below.

## Tests authored

All tests are in `crates/gridops-host-agent/tests/git_cache.rs`. All are end-to-end, because the brief requires it ("End-to-end tests drive real `git` against the cache, with real TLS and `git http-backend` as the stand-in GitHub"). Each needs the real client, the proxy, the mirror's upload-pack and the upstream together, so no cheaper tier would pin the criterion.

### Fixture additions (test code only, existing tests unaffected)

- `Seen.objects`: the stand-in GitHub records the object count of the pack in each upload-pack answer (`pack_objects`, read from the `PACK` header). AC6 uses it.
- `GitHub::fetch_calls()`: counts upload-pack calls that fetch objects, meaning every upload-pack call except an `ls-refs`. A gzipped body is counted because it can't be read. "Never reaches GitHub" is measured with it.
- `Fixture.upstream`, `Fixture::direct_request`: send a raw request straight to the stand-in GitHub, without the cache (AC7's "same result as no cache").
- `Fixture::request(token, repo, arguments, encoding)`, with `fetch_arguments`, `fetch_body` and `upload_pack_post`: the old `upload_pack` generalised to any argument list. `upload_pack` is now a wrapper that sends byte-identical bodies, so its callers are unchanged.
- `Fixture::checkout_fetch(dir, args)`: `git -c protocol.version=2 fetch <args>` with only a runner's environment, which is how checkout runs it.
- `Fixture::direct(args)`: the same fetch straight from the upstream bare repository over `file://`, which is the reference result.
- `Fixture::same_result(through, direct)`: compares the same refs (`for-each-ref`), the same objects (`cat-file --batch-all-objects`), the same shallow state and boundary (`.git/shallow`), and checks that `git fsck` is clean.
- `Fixture::mirror_is_shallow()`, `Fixture::github_got(mark, body)`.
- `history()`: grows `acme/widgets` to 4 commits on `main` holding 8 files, adds a `feature` branch with its own commit, a lightweight `v0` on `main[2]` and an annotated `v1` on the head. `pull_request()` adds `refs/pull/7/head` and `refs/pull/7/merge`, a `--no-ff` merge that no branch reaches.

### The fetch commands (from `actions/checkout` v4–v7 `git-command-manager.ts` / `ref-helper.ts`)

- `fetch-depth: 0`: `-c protocol.version=2 fetch --prune --no-recurse-submodules origin +refs/heads/*:refs/remotes/origin/* +refs/tags/*:refs/tags/*`. With `--unshallow` added when the workspace is already shallow. A PR adds `+<sha>:refs/remotes/pull/<n>/merge`.
- `fetch-depth: N`: `... fetch --no-tags --prune --no-recurse-submodules --depth=N origin +<sha>:refs/remotes/origin/main`. With `fetch-tags: true`, the same without `--no-tags`.

### Tests

| Test | Criterion | What it pins |
|---|---|---|
| `a_full_checkout_matches_one_from_github_and_its_repeat_never_reaches_github` | AC1 (and AC4's `+refs/tags/*` refspec) | `fetch-depth: 0` through the cache gives the same refs, objects and non-shallow state as straight from GitHub, with `git fsck` clean and `v1` a tag object. A second job's identical fetch makes **no** upstream fetch call. |
| `a_depth_2_checkout_gets_two_commits_and_its_repeat_never_reaches_github` | AC2 | `--depth=2` gives exactly 2 commits, the same result as straight from GitHub. The repeat makes no upstream fetch call. |
| `an_unshallow_after_a_depth_1_checkout_completes_from_the_mirror` | AC3 | Depth-1 checkout, then checkout's `--unshallow` all-history fetch, gives the full history (same as a direct full fetch). After the first job, a second job's depth-1 fetch and unshallow make no upstream fetch call. The first job covers the shallow-mirror to full-mirror transition. |
| `fetch_tags_brings_every_tag_in_reach_and_its_repeat_never_reaches_github` | AC4 | `fetch-tags: true` at depth 1 (already served before #311, kept as a regression step) and at depth 3, where `v0` (lightweight) and `v1` (annotated, tag object) are both in reach. Each result matches the direct fetch, and each repeat makes no upstream fetch call. |
| `a_pull_request_merge_commit_is_fetched_into_the_mirror_once_and_then_served` | AC5 | The PR `fetch-depth: 0` fetch (branches, tags and `+<merge>:refs/remotes/pull/7/merge`) matches the direct fetch, and the merge commit is in the mirror after the first job. A second identical fetch and a depth-1 PR checkout then make no upstream fetch call. |
| `a_commit_pushed_after_the_mirror_went_full_is_fetched_into_it_incrementally` | AC6 (and A finding 1) | After a full checkout the mirror is non-shallow. A commit pushed afterwards and fetched by a depth-1 job reaches the mirror in upstream packs totalling 1–3 objects (its commit, root tree and changed blob), not a snapshot (10 objects). The mirror stays non-shallow and holds the new commit's whole history (5 commits). |
| `an_unrecognised_fetch_and_a_real_miss_pass_through_and_get_githubs_answer` | AC7 | **Replaces** `a_fetch_without_depth_1_is_passed_through_to_github`; see "Departures" below. Control: a raw full fetch (no `deepen`) of a commit the full mirror holds is answered by the mirror. Then a request with an unknown argument, and one wanting a commit nobody has, each reach GitHub **byte-identical**, and the job gets exactly the (status, body) GitHub gives the same request directly. |
| `no_token_reaches_a_log_line_a_childs_arguments_or_a_file` (amended) | AC8 / #297 AC6 | Keeps its full fetch, which from #311 on is a full-history refresh with the job's header, so the token check now covers that refresh. It adds a real pass-through (unknown argument, checked to reach GitHub), because the full fetch is no longer one. |

### Departures from AC8's "unchanged" (A finding 8)

AC1 reverses the premise of `a_fetch_without_depth_1_is_passed_through_to_github`, which asserted that GitHub receives a full fetch. Keeping it "unchanged" would either fail or pass only by mistaking the cache's own refresh for the pass-through. AC8 is read by its heading, "No regressions":

- `a_fetch_without_depth_1_is_passed_through_to_github` is removed. Its intent (a request the cache can't serve goes to GitHub unchanged) moves to the AC7 test, with a request that still passes through and a control.
- `no_token_reaches_a_log_line_a_childs_arguments_or_a_file`: its pass-through case is now a request that really passes through. Its full fetch stays (see above).
- `Fixture::upload_pack` is refactored but sends byte-identical bodies. Every other existing test is untouched and passes.

S should judge AC8 on this reading.

### Not covered by a test (by design)

- AC9 (docs) and AC10 (fmt/clippy/workspace tests) are checked by commands in Phase 6, not by tests.
- Logging (one info line per served request with its shape and bytes, one per pass-through with the reason) is in the brief's Design but not in its ACs. Pinning wording would test implementation, so S/T-green check it by reading.
- `filter` and `deepen-since`/`deepen-not` (shapes 6–7) are "serve if possible, otherwise pass through", and no AC names them. Either outcome gives the client the same result. F records the decision in the PR.

## RED confirmation

Command (under the run's build env and process guard):
`cargo test -p gridops-host-agent --test git_cache`. Also `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` (clean) and `cargo fmt --all -- --check` (clean).

Result: `8 passed; 7 failed`. The 8 passing are the retained existing tests. The 7 failures, each on the assertion the feature satisfies:

```
a_full_checkout_matches_one_from_github_and_its_repeat_never_reaches_github
  Error: the second job's full fetch reached GitHub (2 upload-pack fetch calls, 1 before): the mirror did not answer it
a_depth_2_checkout_gets_two_commits_and_its_repeat_never_reaches_github
  Error: the second job's depth-2 fetch reached GitHub (2 upload-pack fetch calls, 1 before): the mirror did not answer it
an_unshallow_after_a_depth_1_checkout_completes_from_the_mirror
  Error: the second job's checkout reached GitHub: 0 upload-pack fetch calls for its depth-1 fetch, 2 for its unshallow; the mirror did not answer them
fetch_tags_brings_every_tag_in_reach_and_its_repeat_never_reaches_github
  Error: the second job's --depth=3 fetch with tags reached GitHub (5 upload-pack fetch calls, 3 before): the mirror did not answer it
a_pull_request_merge_commit_is_fetched_into_the_mirror_once_and_then_served
  Error: the merge commit of pull request #7 is not in the mirror after a job fetched it
a_commit_pushed_after_the_mirror_went_full_is_fetched_into_it_incrementally
  Error: there is no mirror at .../state/git-cache/mirrors/github.com/acme/widgets.git   (the full checkout passed through; nothing went full)
an_unrecognised_fetch_and_a_real_miss_pass_through_and_get_githubs_answer
  Error: the control, a full fetch of <sha> after a full checkout, reached GitHub: the mirror did not answer it
```

In every case the checkouts themselves succeed and match the direct result (pass-through gives a correct answer today). What fails is the "served from the mirror" or "in the mirror" assertion, which is the feature. No failure is a compile, import or setup error.

**Validity probe for the assertions after each RED point.** In a temporary copy, since restored, I disabled each test's RED assertion: the "no upstream fetch" checks, AC5's mirror check and AC6's first mirror check. Every remaining assertion then held on today's code except AC6's transfer check. That one failed with `took 10 object(s) from GitHub (packs [10])`: today's depth-1 snapshot refresh, which is the non-incremental behaviour AC6 must tell apart. This shows the pack-header parser counts correctly, the AC7 byte-identical and same-answer checks work, and nothing after the RED points fails for an unrelated reason.

**One RED was invalid at first and is fixed.** The first version of the AC4 test covered only `fetch-tags: true` at depth 1, and it **passed** on unchanged code. Today's cache already serves that shape: the request carries `deepen 1`, and git's tag-object backfill also arrives at depth 1 and is refreshed under a want ref (A's probe saw the same). The test now also covers depth 3, which is RED. The depth-1 step stays as a regression check.

## Ready for F

RED is valid. F may implement against these tests. Notes for F:

- "No upstream fetch" means no upload-pack call to GitHub other than `ls-refs`. The authorization `info/refs` GET and pass-through `ls-refs` are not counted. A refresh on a repeat of a fetch the mirror can already answer fails AC1–AC5.
- AC6 requires the refresh into a full mirror to be incremental (no `--depth=1`) and to leave `<mirror>/shallow` absent (A finding 1).
- AC7's control requires a full-shape request of an object a full mirror holds to be served without a refresh. An unknown argument must still pass through byte-identical (A finding 3: keep `servable` a whitelist).
- Existing tests still use `refs/gridops/want/<sha>` to recognise a refresh (`Fixture::refreshes`). The new tests do not.
