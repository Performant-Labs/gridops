# Handoff-A-dup: Phase 7 - Git cache: serve every checkout fetch shape from a full mirror  (anti-duplication gate)

**Date:** 2026-12-10
**Branch:** feat/311-git-cache-full
**Diff base:** 4b0dd31   **Diff head:** 1ab7a28
**Reuse map:** none (no `survey.md`); the brief's "Notes for the implementor" and `handoff-A.md` § Notes for O name the objects to extend
**Verdict:** PASS

## Summary

PASS. F extended the objects the plan named and added no parallel path. The diff changes five existing files under
`crates/gridops-host-agent/` (`git_cache/{mod,protocol,proxy,store}.rs` and `tests/git_cache.rs`) plus `docs/fleet-agent.md`.
It adds no new source file or module.

- Shape classification stays in `protocol::servable`, widened to `Result<Fetch, Unservable>`. It remains a pure whitelist parser,
  and `proxy.rs` has no second classifier.
- `Store::ready` and `Store::refresh` gained a `history` flag and a state-driven depth mode (`--depth=1`, `--unshallow` or none).
  They did not gain a separate `unshallow()` or `fetch_full()`. The credential-through-environment config, CA, timeout,
  single-flight task and `served`/`refreshed`/`touch` bookkeeping are reused as they were.
- `store::upload_pack` passes its per-call config through the existing `command(config)` seam (`UPLOAD_PACK_CONFIG`).
  This also covers mirrors already on disk.
- `proxy::from_mirror`, `serve` and `pass_through` carry the decline reason and the single served line. They do not add a second
  serving or pass-through route.
- `store` still does not import `protocol`, and `proxy` converts `Unservable` and `NotReady` into its private `Declined`.
  Layering and dependency direction are unchanged.
- `store::git` and `mirror_path` keep their signatures, so the `runner_cache` users are untouched. `maintenance.rs` is
  unchanged. A refresh still writes only `refs/gridops/want/<oid>`, so the "apply unchanged" contract holds.
- No change outside `git_cache/`, its tests and its doc section.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/git_cache/store.rs` (`Store::state`, `shallow`) | Two small new private helpers read the mirror's state. They are not a duplicate of anything in `ready` or `refresh`. `ready` and `refresh` both call `shallow()`, and `refresh` additionally calls `state()` for the empty/whole split, so the state is read in two places per refresh. This is a minor repeat, not a parallel path. | None needed. If the state is ever needed from a third place, pass the `State` in rather than re-read it. |
| 2 | warn | `docs/handoffs/0311-git-cache-full/handoff-F.md` (Deviations) | The "PR ref" shape is not named in the log (a PR commit is a plain `want <oid>`), and F did not re-sweep checkout's source. This is a spec deviation for S, not architectural drift. | For S/O to judge. |

No duplication; extension is clean.

## Notes for F

None required (PASS).
