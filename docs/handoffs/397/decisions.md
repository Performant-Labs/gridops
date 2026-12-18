
## Phase 2 - Design (D)

- **Decided:** Low-fi HTML wireframe (`wireframe.html`) with 6 screens plus a copy table: gated machine page, confirmation, outcome toasts, post-lift and events states, no-button cases, machine list. The button sits inside the existing "Not accepting new runners" callout on the page and in the status badge group on the list, via one shared component.
- **Assumed:** The toast, event label ("Start gate lifted") and confirmation copy are proposals; the button text is the brief's. The lift is not styled as destructive because three new failures re-set the gate.
- **Hedged:** A read-grant-only user sees the button and gets 403 (brief accepted this). The events row shows no actor.
- **Evidence:** Brief `docs/handoffs/397-brief.md`; `src/routes/_app/fleet.machines.$hostId.tsx` (HostAlerts, EventsSection, useFleetAction), `src/routes/_app/fleet.index.tsx` (MachineRow), `src/components/confirm-dialog.tsx`, `src/features/fleet/placement-failures.ts`. Rendered in headless Chrome and viewed.
