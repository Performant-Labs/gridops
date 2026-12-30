# Handoff-U: UI walkthrough, pool setting for the in-memory /tmp size (#502)

**Verdict: PASS**

## Round note
This round: `git diff 2429065d HEAD -- src tests crates migrations` is empty (only handoff files changed since the last walked
round), so the built SPA is byte-identical in source and the walk below was not re-driven; its results stand.

## Run environment
- SPA built from this branch (`vite build` to a scratch dir), served with `vite preview` on 127.0.0.1:4502.
- API answered by Playwright routes from `tests/a11y/api-fixtures.json` (admin), with a stateful stub for
  `/api/v1/fleet/pools/{id}/profile` (GET/PUT; memory 8192 MB, switch off, size 1024). No Rust server was run: server
  behaviour is covered by T's HTTP tests. Account-wide state: none touched (stubbed API).
- Headless Chromium via the release's `u-drive.mjs` (launch + `collectEvidence`). The page is a React SPA (no HTMX/Alpine),
  so dead-component/overlay checks are trivial; console was watched instead.

## Path
SPA nav: /runner-pools -> pool link -> pool "Configuration" tab (/runner-pools/{id}/settings), "Fleet execution" section.
Hard reload spot-checked.

## Per-control checklist
| Action | Expected | Observed | Result |
|---|---|---|---|
| Open, stored 1024, switch off | switch off, 1024 shown, disabled | as expected | PASS |
| Turn switch on | field enabled, 1024, help "at most half, 4096 MB" | as expected | PASS |
| Type 4097 (memory 8192) | inline error "At most 4096 MB, half of Memory per runner..." | as expected | PASS |
| Type 0 | inline "Enter at least 1 MB, or turn In-memory /tmp off." | as expected | PASS |
| Save with 0 | "Could not save" callout, no request sent | callout shown, 0 PUTs | PASS |
| Save with 2048 | PUT with inMemoryTmp true, inMemoryTmpMib 2048; toast | as expected | PASS |
| Hard reload | switch on, 2048 | as expected, same as SPA path | PASS |
| Server 400 refusal | "Could not save" callout | shown | PASS |
| Switch off, Save | PUT has inMemoryTmp false, no inMemoryTmpMib | as expected | PASS |
| 360px width, size 0 | no horizontal overflow | scrollWidth 360 = viewport 360 | PASS |

Evidence bundle (field open): deadComponents [], blockingOverlays [], centerHitIsModal false.

## Console
Only fixture-gap errors on unrelated endpoints (one 500, 404s for data not in the recording) and the 400 from the induced refusal.
No page errors, nothing from the new controls.

## Notes
- Wireframe row order, copy, disabled state and error states match `wireframe.html` (as checked in the earlier round; no UI
  source changed since).
- My first stub run echoed a PUT body into the GET answer and dropped `revision` from the platforms, which made the section fail
  to parse on reload; that was the stub, not the app, and was fixed before the results above.
- Audit-log metadata and API contract were not driven (no live API): covered by T's tests. Visual/WCAG verdict is S's.
- Scratch (build, script, screenshots) removed.
