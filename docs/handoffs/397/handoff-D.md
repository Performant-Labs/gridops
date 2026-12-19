# Handoff-D: Phase 2 - Design: lift a machine's start gate early (#397)

**Date:** 2026-12-18
**Branch:** issue-397-start-gate-lift
**Mode:** (a) generated low-fi
**Wireframe:** docs/handoffs/397/wireframe.html

## Screens & states covered
1. **Machine page, gate set, operator** (`projection === "host"` and `startGate` set): a primary "Start accepting runners now" button inside the existing "Not accepting new runners" callout. Disabled and labelled "Starting…" while a fleet action runs. The gate message tail (`startGateLabel`) now says "or sooner if a start on it succeeds or an operator starts it accepting runners".
2. **Confirmation** (existing `confirmAction`): title "Start accepting runners now?"; the description states the failure count (`startGate.failures`) and the time the gate would otherwise lift (`startGate.until`, reader's time). Buttons "Cancel" / "Start accepting" (not destructive). The title must be the only "?" in the message, since `confirmAction` splits there.
3. **Outcomes** (toasts): `lifted` success; `not_gated` neutral "was already accepting new runners. Nothing changed."; error shows the server message, else "Action failed."; the gate and button stay on error.
4. **After the lift / events list**: callout and button gone; a "Start gate lifted" row (`start_gate_lifted`) in Recent events. Empty ("No events yet.") and error ("Couldn't load events") states are existing and unchanged. The lift row is not red and shows no actor, like every other event.
5. **No button**: host projection without a gate (nothing shown, not a disabled button); limited projection (no gate data, existing callout only).
6. **Machine list**: the same shared component as a small outline button in the status cell, after the "Not accepting new runners" badge, outside the row link; wraps under the message on a phone. Rows without a gate and limited rows are unchanged.
7. A copy and behavior table for F and T.

## Existing components/patterns reused
- `Callout` (machine page alert), `confirmAction`/`ConfirmHost` dialog, sonner toasts via `useFleetAction` (moved unchanged into `src/features/fleet/`), `Button` variants/sizes, the status-cell badge group in `fleet.index.tsx`, `EventsSection`/`eventLabel`, `startGateLabel`.
- The visibility rule is the one every machine action uses (`projection === "host"`); no per-feature capability flag, per the brief.
- One shared lift component serves both routes (nothing copied into `fleet.index.tsx`).

## Open questions for approval
None that block. Assumptions the operator may overrule:
- Copy is mine: the button text comes from the brief; the toast, event label ("Start gate lifted") and confirmation description are proposals.
- A user with only a read grant gets the full `host` projection today, so sees the button and gets a 403 error toast (brief and review accepted this).
- The events row shows no actor; who lifted it is in the audit log and the event record.

Verification: I rendered the HTML in headless Chrome and looked at it; layout, copy and placement are as intended. It uses no icons beyond plain Unicode (`↻`, `✓`, `✕`, `ℹ`); there is no hand-authored SVG.

## Approval
[To be filled by O: "Approved by operator <ISO timestamp>" — D does not self-approve.]
