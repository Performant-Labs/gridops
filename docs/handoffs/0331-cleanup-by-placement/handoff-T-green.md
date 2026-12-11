# Handoff-T-green: Phase 7 - Clean an uncertain placement whose start was never confirmed, by placement (#331)

**Date:** 2026-12-11
**Branch:** fix/331-cleanup-by-placement
**Issue:** #331
**Handoff-F reviewed:** docs/handoffs/0331-cleanup-by-placement/handoff-F.md
**Handoff-T-red:** docs/handoffs/0331-cleanup-by-placement/handoff-T-red.md

## GREEN confirmation

Ran under the run's build env and process guard, on HEAD e3753a0 (clean tree before and after):

- `cargo fmt --all -- --check`: clean.
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`: Finished, no warnings.
- `cargo test --workspace --locked --no-fail-fast`: every `test result` line is `ok`, 0 failed anywhere. This includes all 13 tests I authored:
  - core `fleet_agent_commands` 10/0, `fleet_agent_outcomes` 9/0, `fleet_schema` 17/0, core lib 448/0 (#3, #4);
  - reconciler 182/0 (#5, #6);
  - host-agent `dispatch` 13/0 (#7 to #11);
  - api `fleet_http` 170/0 (#12, #13).
- The two load flakes F reported (`classifying_inside_a_gitlab_write_transaction...`, `cleanup_removes_the_work_folder...`) did **not** recur in my full run.

**Spot-check that tests pin behavior.** I temporarily changed `Dispatcher::cleanup_by_placement` so `rebooted` was always `false` (instead of `Journal::rebooted_since_start`). `a_cleanup_by_placement_looks_again_rather_than_trust_an_earlier_unknown` failed (`left: [true, false]`, `right: [true, true]`); the other four dispatch tests stayed green. I reverted with `git checkout`; the tree is clean. Phase 4 already killed the stale-epoch exemption and the behaviour stubs.

## Tier 1 results

| Check | Result |
|---|---|
| fmt | PASS |
| clippy -D warnings (workspace, all targets) | PASS |
| Existing + new tests (workspace) | PASS, 0 failed |
| Re-ran F's reported commands | Match F's numbers; no discrepancy (the two flakes F saw did not recur) |
| Server start / API smoke | Covered by `fleet_http` (real API binary + real host agent, #12/#13): PASS |
| Frontend build/lint | Not run: one string literal changed, and the worktree has no `node_modules`. Diff reviewed by eye: quotes and syntax intact. Advisory |

## Tier 2 results

- **Coverage per criterion:** every criterion has a test (see below). PASS.
- **Test quality:** each test names one behavior and sits at its cheapest tier (serde and `evidence_matches` at unit, gate and handshake at service, `finish` at reconciler, resolution at dispatcher, wait at the real Docker runtime, delivery and visibility at e2e). #2 and #8 and #5 cover different halves of AC2 (protocol, agent, server) and don't duplicate. #6 is a deliberate guard. Suite is proportionate; nothing to delete or merge. PASS.
- **Type safety:** no `any`/casts; identity is `Option<LocalResourceIdentity>` with `serde(default, skip_serializing_if)`. A confirmed start's `Cleanup` still requires `Some(expected)`. PASS.
- **Error paths:** unknown runtime answer returns `Uncertain{LocalStateUnknown}`; helper `Failed` passes through; a helper `Cleaned` naming another object becomes unknown (dispatcher re-check); older agent refused (`CleanupByPlacementUnsupported`), counted. Tested (#3, #5, #10, #13). PASS.
- **Data integrity:** release only through the existing `apply_to_placement` cleanup arm; `evidence_matches` for `CleanupPlacement` allows only all-same-object or all-absent (#2 pins mixed and different-object refusals). Capability is read in `issue_command`'s IMMEDIATE transaction, so a session replaced in between can't race it. PASS.
- **API contract:** wire form `{"kind":"cleanup_placement"}`, handshake field omitted when false (older wire unchanged, #4), existing `Cleaned` serialization byte-identical (#2). PASS.
- **Security:** no token or key written or read by the change. Capability gate present. PASS.
- **Migration safety:** `0057` is `ADD COLUMN ... NOT NULL DEFAULT 0` (additive, data preserved, existing hosts default to "no capability"); `fleet_schema` lists updated and green. PASS.
- **Playwright:** not applicable (no UI flow added). The frontend change is copy only.
- **Evidence appendix:** F's `evidence.md` lists the unchanged-code facts the tests rely on (cleanup release arm, `host_commands.kind` CHECK, Tart/unknown routing, `SocketHelper` default lookup, journal envelope and boot, `AgentOperation` tagging). I found no further unchanged-source fact my tests rely on that is missing. No additions.
- **User-facing text (A finding 6):** `docs/fleet-agent.md`, `docs/fleet-automation.md`, `health_live.rs` detail and `fleet-profile-section.tsx` read consistently and state the older-agent and Tart/helper-socket limits. PASS.

## Acceptance criteria status

- AC1 (agent resolves and cleans the journaled/found runner): PASS, #7, #12.
- AC2 / AC3 (absence: no environment journaled, or lookup finds nothing, answers `Cleaned` with no object and releases): PASS, #2, #5, #8.
- AC4 (lookup repeated each time; an earlier `unknown` not trusted; `rebooted` from the start's boot): PASS, #9, #12.
- AC5 (unknown or failed cleanup releases nothing, stays visible): PASS, #10, #13.
- AC6 (older agent never receives the form; capability recorded per session): PASS, #3, #4, #5.
- AC7 (docs/user text): PASS by review.
- AC8 (fmt, clippy, workspace tests): PASS.

## Blocking issues

None.

## Advisory notes

- Frontend string change was not built or linted (no `node_modules` in the worktree). It is a single string literal.
- The docs name the needed agent as "built with #331 (the first release after v0.2.0)"; replace with the real version at release.
- Docker's lookup is capped at 3 x 5 s; a heavily loaded daemon can answer unknown, which releases nothing and is retried a minute later (accepted by A).
- No wireframe, so U is N/A for new screens; the only UI change is copy in the pool-queue waiting reason.
