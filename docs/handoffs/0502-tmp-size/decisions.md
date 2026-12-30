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
