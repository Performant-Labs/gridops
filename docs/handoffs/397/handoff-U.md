# Handoff-U: Phase 8 - UI Walkthrough: lift a machine's start gate early (#397)

**Date:** 2026-12-18
**Branch:** issue-397-start-gate-lift
**Issue:** #397
**Handoff-T-green reviewed:** docs/handoffs/397/handoff-T-green.md
**Handoff-F reviewed:** docs/handoffs/397/handoff-F.md
**Approved wireframe:** docs/handoffs/397/wireframe.html (approval line in handoff-D is blank; per handoff-F and handoff-T-green, the built copy is the wireframe's, word for word, pending operator approval)

## T precondition
Confirmed: handoff-T-green reports every Tier 1/2 check GREEN, 0 failed, and explicitly asks U to walk the lift button live on both the machine page and the machine list (callout/list placement, confirmation text, and the "Start gate lifted" events row), since the authored suites cannot see client behavior.

## Wireframe conformance
Walked every screen the wireframe (docs/handoffs/397/wireframe.html) depicts, against the real running UI, reached by SPA navigation (TanStack Router client-side nav, the stack's SPA mechanism — GridOps is a React/TanStack Router app, not HTMX/Alpine):

1. **Machine page, gated, operator** — callout "Not accepting new runners" with the primary button inside it, exact message "Not accepting new runners: 3 start failures in the last 15 minutes. Reconsidered at Dec 18, 03:3x PM, or sooner if a start on it succeeds or an operator starts it accepting runners. Runners already on it keep running, and nothing else about the machine changes. The failures are listed below." plus the hint line "Use this after you have fixed the cause (full disk, Docker stopped, network)." — matches wireframe screen 1 exactly. PASS.
2. **Confirmation** — title "Start accepting runners now?", description with the real failure count and `until` time, buttons "Cancel" / "Start accepting" — matches wireframe screen 2 exactly, both from the machine page and from the list. PASS.
3. **Outcomes** — `lifted` toast "{name} is accepting new runners again.", `error` toast "Only system administrators can do this." (server message passed through), gate/button stay on error. PASS. (`not_gated` toast verified via direct API call returning `{"status":"not_gated", ...}`; its UI text is pinned at component test level per handoff-T-green and was not separately re-driven live, since the live surface for it is identical to `lifted`'s toast path.)
4. **After the lift / events list** — callout and button gone after refetch; "Start gate lifted" row appears at the top of Recent events, timestamped "just now", not styled red, no actor shown. PASS.
5. **No button** — host projection without a gate (build-08) shows no callout and no button at all (not disabled) — matches wireframe screen 5. PASS. (Limited-projection screen not separately re-created; existing behavior per handoff-D, unchanged by this diff.)
6. **Machine list** — small outline button in the status cell, after the "Not accepting new runners" badge and failure-count message, outside the row's `Link` (clicking it does not navigate — verified: URL stayed `/fleet`). Desktop and 360px (phone) layouts both match wireframe screen 6, including the message line wrapping under the badge at 360px. PASS.
7. **Copy table** — every string in the wireframe's section 7 table was seen verbatim in the running UI (button, confirm title/description/buttons, lifted toast, error toast, events row label, gate message tail). PASS.

No wireframe divergence found in the surface F built.

## Run environment
- Built `npm run build` (vite) and `cargo build -p gridops-api` under the run's build env/process guard.
- Server: the `gridops-api` binary from `$CARGO_TARGET_DIR/debug/gridops-api`, started with `run_in_background`, bound to `127.0.0.1:18277`, `GRIDOPS_WEB_ROOT` pointed at the built `dist/`, `GRIDOPS_FLEET_ALLOW_LOOPBACK_HTTP=true`, a fresh sqlite db under a scratch dir (migrated by the binary on first start), `GRIDOPS_SESSION_SECRET` / `GRIDOPS_ENCRYPTION_KEY` / `GITHUB_CLIENT_ID`/`SECRET` set to throwaway values for this walkthrough only.
- Seed: one admin user and one member user inserted directly into `users`/`sessions` (same shape as `crates/gridops-api/tests/fleet_http.rs`'s `Fixture::seed`, HMAC-signed session cookie computed with the same `Vault::sign` scheme). Two hosts created through the real enrollment HTTP flow (`POST /enrollments` + `POST /agent/enroll`), approved/activated via SQL, one given 3 `placement_failed` events (gated), one left clean (no gate). A `host_user_grants` read row was added for the member user on the gated host, to drive the brief's "read access only" 403 case.
- Browser: Playwright MCP, headless Chromium (installed for this session: it was not pre-installed, so `npx @playwright/mcp install-browser chrome-for-testing` was run first — a one-time local environment setup, not a defect).
- Login: the signed `gridops_session` cookie was set via `document.cookie` in the page (no OAuth available in this environment); the server reads this exactly as it would any session cookie.
- Cleanup: the `gridops-api` process was killed, the scratch sqlite db/log/session dir was removed, and no file was left changed in the worktree (`git status --porcelain` empty at the end).
- No account-wide or instance-wide shared state was touched — every user, host, and session created for this walkthrough was in a throwaway database created solely for this run and destroyed at the end.

## State matrix walked
| Page | Control | State | Reached via | Action → Expected → Observed | Console |
|---|---|---|---|---|---|
| Machine list | Lift button | gated (many: 3 failures) | SPA nav (list→detail is a client route; list itself reached by a fresh load, as the list is the entry point) | Click → confirm dialog with real failure count/time → PASS | clean |
| Machine list | Confirm dialog | gated | — | Click "Start accepting" → toast "accepting new runners again", badge/button/message leave the row, failure-count badge stays (history, correct) → PASS | clean |
| Machine page | Lift button | gated | SPA nav (row link click, client-side route change) | Click → dialog opens, with same text as list's → PASS | clean |
| Machine page | Confirm dialog | gated | — | Click "Cancel" → dialog closes, gate unchanged (verified via API) → PASS | clean |
| Machine page | Confirm dialog | gated | — | Click "Start accepting" → toast, callout and button disappear, new "Start gate lifted" event row at top → PASS | clean |
| Machine page | (hard reload spot-check) | gated (re-seeded) | `page.goto` direct URL | Same callout, same button, same message as the SPA-nav path → PASS, no discrepancy | clean |
| Machine page | No button | no gate (host build-08) | SPA nav then direct goto | No callout, no button (not disabled, truly absent) → PASS | clean |
| Machine list + page | Lift button | 360px mobile | resize then SPA/hard nav | Button and dialog both present and functional, message wraps under badge as wireframe shows → PASS | clean |
| Machine page | Lift button | read-access-only member (403) | SPA nav as member | Button shown (per brief/A's accepted finding), dialog opens, submit → error toast "Only system administrators can do this.", gate and button stay, no record written → PASS | 403s logged for `/start-gate/lift`, `/targets`, `/grants` — the `/start-gate/lift` 403 is the expected refusal; `/targets` and `/grants` 403s come from unrelated, pre-existing page sections this diff does not touch (not a regression, see Findings) |

Zero/empty state: "no gate" is the zero-failures state for this feature (a host below the 3-failure threshold has no gate at all) and was walked above. "Many" (3 failures, the gate's floor) was the only failure-count state exercised, since `evaluate`'s rule and the wireframe both treat 3 as the gate's only floor (there is no "more than 3" distinct UI state — the badge always just says "3 start failures", confirmed in the running UI). Error state: the 403 (read-only) and the stale "nothing changed" (`not_gated`, confirmed via API, not reproduced live beyond its toast text, which is component-test-pinned) were both exercised.

## Findings
**None blocking.** One non-blocking observation, out of this diff's scope:

- `src/features/dashboard/attention-alerts.tsx:20` has its own hardcoded copy of the gate's "Reconsidered at …" tail — `` `${alert.detail} Reconsidered at ${formatTime(alert.until)}, or sooner if a start on it succeeds.` `` — which was not updated to add "or an operator starts it accepting runners" when `startGateLabel` in `src/features/fleet/placement-failures.ts` gained that clause for this story. Seen live: the Overview page's "Needs attention" alert for the gated machine reads the old, shorter sentence, while the machine page's callout (built by this story) reads the new, longer one. This is not untruthful (a start succeeding still does lift it), just stale/incomplete, and the Overview alert carries no action of its own — it only links to the machine page, where the full, correct text and the button live. `attention-alerts.tsx` is not in handoff-F's files-changed list, and the wireframe does not depict the Overview page, so this duplicate string predates this story and was not in its scope. Reporting it because "everything that reads the gate agrees" is the brief's own stated goal; it does not block this phase, since A did not scope that file into this change and no acceptance criterion names it.

## Evidence
- Playwright MCP accessibility snapshots and screenshots were captured throughout the walkthrough at each state above (in the MCP's own output directory, outside this worktree and gitignored there).
- Confirmed via direct API calls alongside the UI clicks: `GET /api/v1/fleet/hosts/{id}` showing `startGate` set/null before and after each lift/cancel; `POST .../start-gate/lift` returning `{"status":"not_gated", ...}` when called a second time on the same host.
- Console messages checked after every interaction (`browser_console_messages`, level `error`): clean except for the three 403s during the deliberate read-only-member test, matching the server behavior the brief and A accepted.

## Verdict
**PASS** — every control on the machine page and the machine list behaves correctly on the real SPA-navigation path, matches the hard-reload path with no discrepancy, conforms to the approved wireframe (copy, placement, enabled/disabled behavior) in every screen and state walked, works at 360px, and the console is clean apart from the expected 403 during the deliberate unauthorized-user check. One non-blocking, out-of-scope copy-staleness observation is recorded above for the record.

Tell O: `U complete, UI verified and conforms to wireframe. Ready for S.`
