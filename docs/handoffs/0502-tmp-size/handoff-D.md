# Handoff-D: Phase 2 - Pool setting for the size of the in-memory /tmp (#502)

**Date:** 2026-12-29
**Branch:** issue-0502-tmp-size
**Mode:** (a) generated low-fi
**Wireframe:** `docs/handoffs/0502-tmp-size/wireframe.html`

## One finding first

Acceptance criterion 7 asks for the size field "next to the in-memory `/tmp` switch". **The web UI has no such switch.** `inMemoryTmp`
appears under `src/` only in the GET schema (`src/features/fleet/admin-contracts.ts`), and `docs/fleet-api.md` says "The web form sends
none". The wireframe therefore adds both the switch and the size field.

## Screens & states covered

One screen: Pool settings, section "Fleet execution" (`src/features/fleet/fleet-profile-section.tsx`), two new rows after "Disk per runner".
The setting is a single value, so empty/one/many list states do not apply. The exact copy is in the wireframe.

| State | Truthful copy and actions |
|---|---|
| A. Switch off (new pool, existing pool) | Size field visible, disabled, shows the stored size or 1024. "Turn on In-memory /tmp to change the size." No error. Save enabled. |
| B. On, size fits | Help text gives the live limit (half of the Memory field) and what a full `/tmp` does. |
| C. On, size over half of memory | Inline error naming the limit, field marked invalid. Also reached by lowering memory, or by turning the switch on with memory under 2048. |
| D. On, size 0 | "Enter at least 1 MB, or turn In-memory /tmp off." |
| E. Save in C or D, or server refusal | Existing "Could not save" callout that names "/tmp size". In C and D no request is sent. |
| F. Saved | Existing "Fleet execution saved." toast. |
| Loading, load error, not an administrator | Unchanged. |
| Audit log | Raw metadata gains `inMemoryTmpMib`. No layout change. |

Behaviour that T and F need:

- The form sends `inMemoryTmp` on every save, and `inMemoryTmpMib` only while the switch is on. So a pool with little memory and the switch
  off can still be saved.
- `profileInputSchema` is a strict object and needs both fields as optional. The GET schema defaults `inMemoryTmpMib` to 1024.
- The new input uses `form={FORM_ID}`, like the other inputs of the section. It has no native `min`/`max` that would block submit before
  the wireframe's own messages (`min="0"` to block negatives, `step="1"`, `required`).
- A server refusal is recognised by `FleetRequestError.details` (`invalid_field` with the size field's name). Its `message` alone is the
  generic "Invalid fleet request". Other errors show as today.
- `docs/fleet-api.md` ("The web form sends none", the 1 GiB and 2048 statements) and the server's `NO_ROOM_FOR_IN_MEMORY_TMP` text, which
  hardcodes 1024, need updating.
- The editor re-mounts on platform revisions. A save that changes only the size must be part of the row change detection in
  `save_pool_fleet`, as the on/off setting is.

## Existing components/patterns reused

`SettingsSection`, `SettingsRow` (`inline` for the switch), `Switch`, `UnitField` with `Input type="number"` and unit "MB" (as "Memory per
runner"), `Callout` "Could not save", the section's own Save button and spinner, and the existing toast. The inline error under a field
follows the small under-field text of the platform image warning, in the danger colour.

## Open questions for approval

Each has a recommended default, which the wireframe assumes.

1. **Add the switch to the screen as well as the size?** Recommended: yes, since AC7 cannot be met without it.
2. **Which field does the refusal name?** Today it is `inMemoryTmp`, also when a save only lowers memory. Recommended:
   `inMemoryTmpMib` for every size refusal (AC4). This changes a documented response.
3. **Is a size checked while the switch is off?** Recommended: a supplied 0 is always refused. The half-of-memory limit applies only when
   the effective setting is on, so existing small-memory pools keep saving (AC2).
4. **Unit label.** "MB" (meaning MiB), matching "Memory per runner".

## Render check

Rendered with Playwright Chromium at 800 px wide and looked at: the glyphs (`●`, `○`, `✓`, `✕`) and all controls are complete and on
the canvas. The narrow-screen layout was not rendered.

## Approval

[To be filled by O: "Approved by operator <ISO timestamp>" — D does not self-approve.]
