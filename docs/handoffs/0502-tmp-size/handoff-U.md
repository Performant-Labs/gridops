# Handoff-U: UI walkthrough, pool setting for the in-memory /tmp size (#502)

**Verdict: PASS**

## Run environment
- Built the SPA from this branch (`vite build` to a scratch dir), served with `vite preview` on 127.0.0.1:4502.
- API answered by Playwright routes from `tests/a11y/api-fixtures.json` (admin), with a stateful stub for
  `/api/v1/fleet/pools/{id}/profile` (GET/PUT). No Rust server was run: server behaviour is covered by T's HTTP tests.
- Headless Chromium via the release's `u-drive.mjs` launch helper. Account-wide state: none touched (stubbed API).
- The page is a React SPA (no HTMX/Alpine), so the dead-component/overlay bundle does not apply; console was watched instead.

## Path
SPA nav: /runner-pools -> pool link -> pool "Settings" link -> /runner-pools/{id}/settings (Fleet execution section). Hard reload spot-checked.

## Per-control checklist
| Action | Expected | Observed | Result |
|---|---|---|---|
| Open, stored size 1024, switch off | Switch off, size 1024 shown, disabled, "Turn on In-memory /tmp to change the size." | as expected | PASS |
| Turn switch on | Size enabled, keeps 1024, help shows "at most half, 4096 MB" | as expected | PASS |
| Type 2048 | no error | none | PASS |
| Type 4097 (memory 8192) | inline error "At most 4096 MB, half of Memory per runner..." | as expected | PASS |
| Type 0 | inline "Enter at least 1 MB, or turn In-memory /tmp off." | as expected (screenshot matches wireframe state D) | PASS |
| Save with 0 / 4097 | callout "Could not save: /tmp size: ...", no request sent | callouts match wireframe; 0 requests | PASS |
| Save with 2048 | PUT has inMemoryTmp true, inMemoryTmpMib 2048; callout cleared; toast | as expected | PASS |
| Hard reload | switch on, size 2048 | as expected, no discrepancy with SPA path | PASS |
| Server 400 refusal | "Could not save" callout | shown | PASS |
| Switch off, Save | PUT without inMemoryTmpMib; size shown disabled | as expected | PASS |
| 360px width, size 0 | row stacks, no horizontal overflow, error visible | scrollWidth <= viewport; matches wireframe | PASS |

## Console
Errors seen were fixture gaps on unrelated endpoints (500/404 for repositories etc. not in the recording) and the 400 from my induced refusal. No page errors, none from the new controls.

## Wireframe conformance
Row order (Memory, Disk, In-memory /tmp, /tmp size), copy, disabled state, error states and callouts match `wireframe.html`.

## Notes
- The audit-log metadata and API contract were not driven here (no live API); covered by T's tests.
- Visual/WCAG verdict is S's.
- Screenshots were scratch (u-initial/u-zero/u-saved at 1280, u-zero at 360) and are removed.
