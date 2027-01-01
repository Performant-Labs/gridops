# Handoff-A-dup: Phase 7 - fleet-enroll-bot.sh keeps the API token off curl's command line (#220)  (anti-duplication gate)

**Date:** 2027-01-01
**Branch:** issue-0220-token-off-argv
**Diff base:** 6c1c2f78   **Diff head:** 340a2ccf
**Reuse map:** none (no `survey.md`; the brief's "Where to look" and `handoff-A.md` stand in)
**Verdict:** PASS

## Summary

F extended the object the brief named: `request` in `scripts/fleet-enroll-bot.sh` is still the only place the script starts
curl, and it now hands over the header the way `request` in `scripts/release-preflight.sh` does. There is no new function,
helper, temp file or second request path. The new test script and its Rust runner are the two pieces the up-front review
asked for, in the places it named.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `compose.yaml:113` | The manager's healthcheck passes `GRIDOPS_MANAGER_TOKEN` to curl with `--header`, so it is on a command line: the same fault, outside `scripts/`, and outside this diff. The up-front review (which searched `scripts/` and `deploy/`) and `handoff-F.md` do not name it. | Not a change for this gate. Name it in the report with the other places AC5 lists, for a follow-up issue. |

No duplication; extension is clean. No rework has happened, so there is no rework drift.

Checked and consistent:

- The `printf ... | curl -K -` form matches `scripts/release-preflight.sh:154-155`. Keeping it inline follows the convention
  that each script stands alone; no shared shell helper exists to extend.
- `request` still runs in the caller's shell; only the pipe is inside `$(...)`.
- The token refusal sits with the other settings checks and uses `die`.
- `scripts/test-fleet-enroll-bot.sh` follows `scripts/test-release-preflight.sh` (own stand-in curl, own `check`). No shared
  stub library exists that it bypasses.
- The Rust runner is in `fleet_http/api_tokens.rs`, beside the other runs of this script, so no CI part list changes.

## Notes for F

None needed for a PASS.
