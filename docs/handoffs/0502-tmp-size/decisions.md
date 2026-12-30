# Decisions: #502 pool setting for the size of the in-memory /tmp

## D (Phase 2, Design) - 2026-12-29T18:42:41-07:00
- **Decided:**
  - Two new rows in "Fleet execution" after "Disk per runner": the "In-memory /tmp" switch and "/tmp size" in MB.
  - With the switch off the size is shown but disabled, and the web form leaves `inMemoryTmpMib` out of the save.
  - A size of 0 or over half of memory shows an inline error, and Save shows a callout naming the field without sending a request.
- **Assumed:**
  - The API field is `inMemoryTmpMib`, and a size refusal names it.
  - The server refuses a supplied 0 always, and applies the half-of-memory limit only when the effective setting is on.
  - "MB" in the UI means MiB, as for "Memory per runner".
- **Hedged:**
  - AC7 assumes a switch that the screen does not have; adding it is a reading of the criterion.
  - Naming `inMemoryTmpMib` changes the documented refusal, which names `inMemoryTmp` today.
  - The narrow-screen layout was not rendered.
- **Evidence:**
  - Search of `src/` for `inMemoryTmp`: only the GET schema. `docs/fleet-api.md`, "In-memory `/tmp`": "The web form sends none".
  - `src/features/fleet/fleet-profile-section.tsx`, `src/components/settings-ui.tsx`, `crates/gridops-api/src/fleet/profiles.rs`.
  - `wireframe.html` rendered with Playwright Chromium and inspected.

## T-red (Phase 4, Author tests) - 2026-12-29T18:52:00-07:00
- **Decided:**
  - Extended the existing #394 tests where one more case was enough; new tests only for storing, refusing and fitting a size, and for the screen.
  - A size refusal names `inMemoryTmpMib`, so the existing test that expected `inMemoryTmp` was changed and renamed.
  - The size stays out of the profile's `config_json`, so that a rollback does not stop the pool.
  - No test for AC8 (docs); Phase 6 checks it.
- **Assumed:**
  - D's recommended answers to its four open questions hold. No approval is recorded in `handoff-D.md`.
  - Architecture review passed: the run directory has no `handoff-A.md`.
- **Hedged:**
  - A size over half sent while the option is off is not pinned: AC4 read literally refuses it, D accepts it.
- **Evidence:**
  - 6 Rust and 8 web tests fail for the missing feature; the outputs are in `handoff-T-red.md`.
  - The same tests all passed against a throwaway sketch of the feature in a scratch copy.
  - `cargo fmt --check`, `cargo clippy` on both crates and ESLint on `tests` are clean.

- **Waiver:** the T-red commit asked the pre-commit hook to skip its type check (AFTERSIGHT_RED_COMMIT=T-red): its tests come before their code.
