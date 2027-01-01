# Handoff-A: Phase 3 - fleet-enroll-bot.sh keeps the API token off curl's command line (#220)  (up-front plan review)

**Date:** 2027-01-01
**Branch:** issue-0220-token-off-argv
**Brief reviewed:** `docs/handoffs/0220-token-off-argv/brief.md`   **Reuse map:** none (no `survey.md`; the brief's "Where to look" stands in)   **Wireframe:** N/A (no UI)
**Verdict:** PASS

## Summary

The plan extends the right object: `request` in `scripts/fleet-enroll-bot.sh` is the only place the script starts curl, and
the channel it asks for (curl's config on stdin) is the one `request` in `scripts/release-preflight.sh` already uses. The
brief's claim about the sibling scripts holds: no other script under `scripts/` or `deploy/` puts a token in an argument.
There are no blocking findings. The warnings below settle choices the brief leaves open and name two traps.

## Findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 1 | warn | AC1, channel | pattern consistency | The brief allows stdin or a 0600 file. Stdin has two precedents here, and the script has no temp file or trap today. | Use stdin: `printf 'header = "Authorization: Bearer %s"\n' "$TOKEN"` piped into curl with `-K -`, as `scripts/release-preflight.sh:154-155`. Change only the `-H "Authorization..."` argument and the line that runs `"$@"`. The other arguments, `2>&1` on curl and `\|\| die` stay. The file-only part of AC4 then does not apply. Keep it inline: these scripts are each standalone, and none sources a shared helper. |
| 2 | warn | AC3, `request` | error handling | `request` must keep running in the caller's shell. Callers outside `$(...)` (`activate`, the approve POST) rely on `die` inside it ending the script. Only the `$(printf ... \| "$@" 2>&1)` part may be in a subshell. | Do not turn `request` into a subshell function or put its body on the right of a pipe. |
| 3 | warn | AC2, refusing a token | placement | The refusal belongs with the other settings checks, not in `request`. | Put a `case` right after the "GRIDOPS_API_TOKEN is required" check (line 42), using `die`, naming `GRIDOPS_API_TOKEN` and not its value. Refuse `*[[:cntrl:]]*`, `*\"*` and `*\\*` only. A stricter "must look like `gat_...`" check would change more than AC2 asks. |
| 4 | warn | AC4, where the test lives | file structure | AC4 wants a test CI runs with no workflow change, and one that runs locally without building the server. A test only in `fleet_http` meets the first but not the second, because that program depends on the API crate. | Two pieces, as the preflight has: `scripts/test-fleet-enroll-bot.sh` holds the stand-in curl and the checks (model: `scripts/test-release-preflight.sh`), and one short plain `#[test]` in `crates/gridops-api/tests/fleet_http/api_tokens.rs` runs it and prints its output on failure. It needs no `Fixture` and no line in `scripts/rust-test-parts.mjs` (`test fleet_http` is in part 2). No web test starts a script today, so that option has no precedent. |
| 5 | warn | AC4, the stand-in curl | pattern consistency | `scripts/test-release-preflight.sh` is not run by any workflow, so copying its pattern without the Rust runner would leave the new test out of CI. CI also fails a Rust part that leaves files in `TMPDIR` (`scripts/check-temp-leaks.sh`). | Keep the Rust runner, and remove the test's temp folder on exit. The stand-in should read stdin only when given `-K -` (or `--config -`), and the script should run with stdin from `/dev/null`, so that the red run fails instead of waiting on a terminal. |
| 6 | warn | AC2 and AC4, "any process" | cross-cutting | AC2 covers jq, sed, date and the rest, but AC4's test records only curl's arguments. | T may add recording pass-through stand-ins for the other tools the script calls. This is T's choice. |
| 7 | warn | `cmd_approve`, lines 207-213 | error handling (existing fault, out of scope) | The documented retry on `revision_conflict` never happens: `die` inside `request` ends the script, and its stderr goes to `/dev/null`. A run with a stand-in curl answering 409 made one approve call and exited 1 with no error code. AC3 says nothing else changes. | Do not fix it here; name it in the report for a follow-up issue. T should take AC4's failing call from a command whose error is visible (for example `issue` or `recover`), not from the approve POST. |
| 8 | warn | AC5, siblings | scope | `scripts/release-preflight.sh` and `scripts/pull-tart-image-resumable.sh` write a token into a curl config without refusing a quote, backslash or line break. That is a different fault from the one in AC5. | Leave both unchanged and name them in the report, together with the `docs/` curl examples. |
| 9 | warn | Header comment, docs, changelog | documentation | The header (lines 21-24) and "The script" in `docs/fleet-automation.md` both say the token is never echoed. The brief excludes only the curl examples under `docs/`. | Say in the header that the token goes to curl on stdin and which characters are refused. One clause in that docs paragraph is allowed and optional. The changelog entry goes under `## Unreleased`, `### Fixed`, ending `(#220)`. |

## Notes for O

None needed for a PASS. Findings 1-5 are rulings for T and F. Finding 7 is worth its own issue.

## Patterns referenced

- `scripts/release-preflight.sh` (lines 138-159: the token through `-K -`)
- `scripts/test-release-preflight.sh` (the stand-in curl, and the "never on a command line" checks at lines 230-232)
- `crates/gridops-api/tests/fleet_http/api_tokens.rs` and `crates/gridops-api/tests/fleet_http/release_preflight.rs` (Rust tests that run the real scripts)
- `scripts/pull-tart-image-resumable.sh` (curl config on stdin)
- `.github/workflows/ci.yml` and `scripts/rust-test-parts.mjs` (what CI runs)
