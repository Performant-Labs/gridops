# Handoff-A-dup: Phase 7 - Prefetch new Playwright browser revisions  (anti-duplication gate)

**Date:** 2026-12-11
**Branch:** feat/335-playwright-prefetch
**Diff base:** b681dae4adfc7b8a9824e67f3c5929f68c232f5f   **Diff head:** c4114818900beff226c9f14dfa6bbaecc2af13e9
**Reuse map:** brief.md (Reuse and placement rulings) and handoff-A.md
**Verdict:** PASS

## Summary
F extended the analogous objects the brief named and built no parallel path. The new `playwright_cache/prefetch.rs` is a submodule of `PlaywrightCache` (the placement the brief allows, as `package_cache/cargo.rs` does). It calls `harvest` unchanged after `make_readable`, and uses `tree::shared_folder`, `remove_runner_folder` and `remove_container`. The Docker side is one pub async fn plus a sibling container helper beside `check_playwright_cache`, as ruled.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `docker.rs` `prefetch_container` | Sibling of `throwaway_run` rather than reusing it. This is mandated by the brief (network on, no DAC caps, user, memory). The `docker run` then `rm -f` on error pattern repeats `verify_npm_cache`'s shape. Small, deliberate. | None now. If a third such container appears, extract a shared "named container with timeout" helper. |
| 2 | warn | `prefetch.rs` `Version::parse`, `Check::latest_version` | The version validation and the reqwest client builder echo `native.rs::latest_release` and `client.rs`. Neither has a reusable helper (inline code with different constraints: bounded body, no redirect, loopback-only HTTP), so there is nothing to extend. | None. Optional later: a shared bounded-fetch helper. |
| 3 | warn | `docker.rs` `prefetch_user` | Blocking `std::fs::metadata` in an async path. A single stat call; not a layering matter. | Optional: `tokio::fs`. |

Checks that came out clean:
- Nothing outside `harvest` stages, places, renames into `store/` or writes a manifest (grep of `prefetch.rs` for rename, write and manifest: none).
- `playwright_cache` does not import `crate::docker` (rustdoc link only). `DockerRuntime` has no prefetch field. Prepare, Start, Cleanup and `runner_args` are untouched.
- The only shared-code change is `npm_verify_container` now calling a new `cache_container(prefix, root)`. This is a spec'd refactor-to-extend; the npm name is byte-identical, and the fixed-name rule is not duplicated.
- The scheduler state lives in one library object shared by clones, with `with_warm_interval` and `with_registry` overrides mirroring `git_cache` and `runner_cache::with_upstream`. `main.rs` only spawns the loop and warns, beside the existing hourly loops.
- The setting parser follows `runner_cache::enabled`. The module doc and fleet-agent.md are updated as ruled.
- No new dependency.

No duplication; extension is clean. No architectural drift found.

## Notes for F
None required (PASS).
