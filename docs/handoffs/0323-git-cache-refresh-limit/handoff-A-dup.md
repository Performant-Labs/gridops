# Handoff-A-dup: Phase 7 - Bounded Git cache refresh on the request path (#323)  (anti-duplication gate)

**Date:** 2026-12-10
**Branch:** fix/323-git-cache-refresh-limit
**Diff base:** 1e860a3   **Diff head:** ce648a7
**Reuse map:** none (no `survey.md`); the brief's "Notes for the implementor" and the baseline list in `handoff-A.md` "Notes for O" were used.
**Verdict:** PASS

## Summary

F extended the objects the plan named and built no parallel path. The request-path bound is a deadline on the waits inside `Store::ready`. The warm-up goes through `Store::refresh` and `Store::fetch`, with a `By` parameter, so there is no second fetch builder. `Locks`, the `Store` maps, the `Config` builders, `main.rs::start_git_cache`, `NotReady` -> `Declined` -> `pass_through` and `super::backoff` are all extended in place. The one new module, `warm.rs`, is the sibling A finding 7 allowed. It holds no lock of its own. None of A's "parallel path" list was built: no `-c` arguments, no second ref namespace, no `ls-refs` parsing of jobs' traffic in `proxy`, no coordinator type with locks, no metrics subsystem, config file or credential store, no partial-answer path, no central timeouts module.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `proxy.rs` `Proxy::listing` vs `Proxy::authorize` | The warm-up listing repeats `authorize`'s `info/refs?service=git-upload-pack` URL and `git-protocol: version=2` setup. The differences (no credential, its own user agent, a body cap, a following `ls-refs` POST) are deliberate, so this is two call sites of one small shape, not a parallel path. | Optional follow-up: a small private `info_refs_url(mirror)` helper used by both. |
| 2 | warn | `protocol.rs` `ls_refs`, `listed`, `data` | F deviated from A finding 9 (`git ls-remote` through `store::git`) with a probe showing `ls-remote` sends no `ref-prefix`, so the server lists every `refs/pull/*`. The replacement is two pure functions in `protocol.rs`, where the protocol code already lives. Nothing of a job's `ls-refs` is parsed in `proxy`, and no pkt-line writer or `ls-refs` parser existed to extend. This is the reasoned alternative to A's suggestion and is recorded in `handoff-F.md`. | None. Keep the deviation recorded in the PR. |
| 3 | warn | `warm.rs` `Warmth` map | Per-mirror warm-up state (backoff, refused, tracked branches) is a local map in the loop, fed by an mpsc channel. A finding 7 allowed this ("in the warm task or a `Store` map"), and it has no locks of its own. | None. |
| 4 | warn | `store.rs` `Store::warm` | Its lock sequence (`refresh` try-lock, `access` read, `missing`, `refresh`) partly repeats the one in `ready`. The differences are real: try-lock instead of wait, a 5 s access bound, no credential, `By::Warm`, never re-creating a gone mirror. It calls the same `refresh()`, `open()` and `missing()`. | None. |
| 5 | warn | scope: design items 3 and 5 | Not duplication. Item 3 has no code (a measurement on the lossy host is needed) and item 5 is a table in `handoff-F.md`. A finding 12 let O split these, and they are recorded as deferred. This is a completeness matter for S and O, not an architecture one. | O to decide the follow-up. |

No duplication; extension is clean. No unplanned drive-by edit of shared or other-agent-owned code: `store::git` and `mirror_path` keep their signatures, and `maintenance.rs` changed only its header comment.

## Notes for F

None required (PASS). Optional: finding 1's shared URL helper in a later tidy.
