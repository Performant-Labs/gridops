# Handoff-A-dup: Phase 7 - Shared host package cache (npm, Cargo) (#298)  (anti-duplication gate)

**Date:** 2026-12-09
**Branch:** feat/298-package-cache
**Diff base:** decc23d   **Diff head:** 5a66fc4
**Reuse map:** none (`survey.md` absent); the brief's Work list and `handoff-A.md` name `DockerRuntime::start`, the externals cache and shared-folder code in `docker.rs`, and a new `package_cache.rs`.
**Verdict:** PASS

## Summary
PASS. F extended `DockerRuntime` (a field, a `with_package_cache` builder and one 5-line block in `start`) and reused `remove_shared_folder`, `docker()`, `LABEL`, `Refusal` and the `--mount type=bind` shape from `shared_socket_args`. The new `package_cache.rs` is named by the brief and A's plan review, and its dependency runs `docker` -> `package_cache` only. No parallel path.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/main.rs:390` | `env_value<T>` duplicates `crates/gridops-tart-agent/src/main.rs:671`. It is a separate binary crate, A's plan review (warn 7) accepted the copy, and the helper is 10 lines. Neither crate depends on the other, so sharing it would need a new shared seam. | Leave it. If #297 adds the same helper, whichever merges second reuses this one. A later story could move it into `gridops-core`. |
| 2 | warn | `crates/gridops-host-agent/src/main.rs:347` | `package_cache()` reads the setting and builds the cache outside `docker_runtime()`. It wires in through a new `host_runtime_with(docker)` that `host_runtime()` delegates to, so `probe` and `helper` are unchanged. This is a small extension of the existing constructor, not a parallel one. | None. #297 touches the same `serve` arm and `host_runtime`, so expect a trivial merge there. |

No other duplication found. `used_bytes`, `create_folder`, the hourly interval and the `RwLock` between Start and the check have no existing equivalent in the host-agent crate. The emptying goes through the existing `remove_shared_folder`, not a copy. No change to `gridops-core`, the protocol, `HelperRequest` or the journal. No new crate dependencies.

## Notes for F
None.
