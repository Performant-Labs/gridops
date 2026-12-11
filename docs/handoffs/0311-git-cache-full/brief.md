# [#311](https://github.com/Performant-Labs/gridops/issues/311) Git cache: serve every checkout fetch shape from a full mirror

- Title (Conventional Commit): feat(host-agent): serve full, deepen, tag and PR-ref fetches from the Git cache
- Closes (PR body): #311
- Rigor: in-session

The issue body follows, verbatim; it is the spec.

## Problem

The Git cache (#297, #303) answers only a protocol v2 `fetch` at `deepen 1`. Every other fetch shape passes through to GitHub. On a machine with a slow, lossy uplink, those are the slow ones. On the lossy host on 2026-12-10 (8:12–8:13 AM MST), three aftersight jobs on `actions/checkout@v5` with `fetch-depth: 0` each spent 7m44s–7m51s in checkout while running at the same time. Jobs on the same machine whose checkout hits the cache take about 5 s.

The machine's mirror can't serve them today: `store.rs` keeps one **shallow** bare repository per GitHub repository, fetched `--depth=1`.

## Goal

Every fetch shape `actions/checkout` v4–v7 sends is answered from the machine's mirror. Each machine downloads a repository's history once, then only what is new. GitHub is used only on a real miss (an object or ref the mirror lacks after one refresh), and anything the cache can't answer still passes through unchanged. A stale or empty cache gives the same result as none, as today.

## Design

### Mirror holds full history

- A mirror becomes non-shallow the first time a request needs more than depth 1. One `git fetch --unshallow` (or a full fetch of the wanted refs) runs into the mirror, with the job's own `Authorization`, single-flight per repository as today.
- From then on, refreshes are incremental, fetching only what is new.
- Depth-1 requests keep working from a full mirror exactly as now.
- The size limit and LRU eviction (`maintenance`) apply unchanged. A full mirror is bigger, so the docs give the expected sizes.

### Fetch shapes to serve locally

This list is what `actions/checkout` v4–v7 sends. Sweep its source for each version (`src/git-command-manager.ts`, `src/git-source-provider.ts`, `fetchDepth` / `fetchTags` / `filter` / `sparse-checkout` handling) and record in the PR the exact `git fetch` command lines and the protocol v2 requests they produce, then serve every one:

1. **`fetch-depth: 0`:** a full fetch of `+refs/heads/*:refs/remotes/origin/*` and `+refs/tags/*:refs/tags/*`, or of the one ref plus tags. This means no `deepen`, many `want`s, and `have`s on later fetches.
2. **`fetch-depth: N`:** `deepen N`.
3. **`--unshallow`, and deepening an existing shallow clone:** the client sends `shallow <oid>` lines plus `deepen` / `deepen-relative`.
4. **Tags:** `fetch-tags: true`, and the `+refs/tags/*` refspec. Tag objects must come with what they point to, including `include-tag`.
5. **PR merge refs:** `refs/pull/<n>/merge` and `refs/pull/<n>/head` (pull_request events), as a `want` by oid and through `want-ref` if checkout sends one. The mirror fetches the PR ref on a miss.
6. **`filter`** (`blob:none`, `tree:0`, when checkout's `filter` input is used): serve it if the mirror's upload-pack can (`uploadpack.allowFilter`); otherwise pass it through, and say so in the docs.
7. **`deepen-since` and `deepen-not`:** serve them if upload-pack against a full mirror answers them correctly. Otherwise pass them through and record why.

### Serving

- Answer by running `git upload-pack` against the full mirror, as the depth-1 path does today. Keep the protocol v2 framing, the GitHub authorization check (GitHub must confirm the job's own `Authorization` reads the repository before anything is served), and the rule that credentials only ever reach a child's environment and are never logged.
- `ls-refs` keeps passing through to GitHub, so refs are always current.
- **When a `want` is missing from the mirror:** refresh the mirror once (the wanted oids and the requested refs, single-flight per repo), then serve. If it's still missing, pass the request through to GitHub.
- A request shape the cache doesn't recognise still passes through to GitHub unchanged.

### Logging

One info line per request served locally, naming its shape (depth-1, full, deepen N, unshallow, tags, PR ref, filter) and the bytes sent, so live hits can be counted. One line per pass-through, with the reason.

## Acceptance criteria

End-to-end tests drive real `git` against the cache, with real TLS and `git http-backend` as the stand-in GitHub, as `tests/git_cache.rs` does. Each must fail without the change.
1. **`fetch-depth: 0`:** checkout's exact fetch command gives a full clone identical to one made straight from the upstream: same refs, same objects, `git fsck` clean. The second such fetch makes no upstream fetch.
2. **`fetch-depth: N`:** gives exactly N commits of history.
3. **`--unshallow`:** run after a depth-1 checkout, it completes from the mirror.
4. **Tags:** `fetch-tags: true` and the `+refs/tags/*` refspec bring every tag, annotated tags included.
5. **PR refs:** `refs/pull/<n>/merge` is served, and fetched into the mirror once on a miss.
6. **Incremental refresh:** a new commit upstream after the mirror went full is fetched into it incrementally, so only that commit is transferred. The test asserts the upstream fetch's size or object count.
7. **Pass-through:** an unrecognised shape, and a real miss, still pass through and give the same result as no cache.
8. **No regressions:** every existing git_cache test passes unchanged, including the depth-1 path, the auth checks and the gzip handling.
9. **Docs:** `docs/fleet-agent.md`'s Git cache section is updated (shapes served, full mirrors, expected sizes, the pass-through cases).
10. **Checks:** `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` and the workspace tests pass.

## Out of scope

- Changing workflows to avoid history.
- LFS.
- Submodules beyond what their own fetches through the same proxy already get.

## Notes for the implementor

- The Git cache is `crates/gridops-host-agent/src/git_cache/` (`protocol.rs` parses requests and accepts only `deepen 1` today; `store.rs` keeps shallow mirrors and fetches `--depth=1`; `proxy.rs` serves through `git upload-pack`; `maintenance.rs` tidies and evicts). The end-to-end tests in `crates/gridops-host-agent/tests/git_cache.rs` already run real git, real TLS and `git http-backend`; reuse their fixtures.
- #310 (runner pool choose-first/choose-last) runs in parallel and touches gridops-api, gridops-core, the reconciler, migrations and the web UI; keep this slice inside `git_cache/`, its tests and its doc section.
- pl-runner image: git 2.43. The lossy host: Ubuntu, git 2.43.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on. CI runs clippy 1.98.1 with `-A clippy::unused_async_trait_impl`.
