# Handoff-S: Phase 8 - fleet-enroll-bot.sh keeps the API token off curl's command line (#220)

**Date:** 2027-01-01
**Branch:** issue-0220-token-off-argv
**Issue:** #220
**Handoff-T reviewed:** `docs/handoffs/0220-token-off-argv/handoff-T-green.md` (and `handoff-T-red.md`)
**Handoff-A reviewed:** `docs/handoffs/0220-token-off-argv/handoff-A.md` (and `handoff-A-dup.md`)
**Handoff-F reviewed:** `docs/handoffs/0220-token-off-argv/handoff-F.md`
**Operator-facing report:** none (no visual surface)

**Verdict: PASS**

## A precondition

Confirmed: A returned PASS on the plan and PASS on the anti-duplication gate.

## T precondition

Confirmed: T reported zero blocking issues.

## Visual-diff-tool precondition

N/A. The change is a shell script, its test, one Rust test runner, one docs clause and a changelog entry. No web file
changed, so there is no browser render, pixel diff or HTML report.

## Spec compliance

The spec is the brief (`brief.md`), which carries the acceptance criteria for issue #220. The spec itself raises no
concern: it matches the issue's requested fix (`--config -`, with a test that the token is not in curl's arguments).

| Requirement | Checked by | Compliant |
|---|---|---|
| AC1: the `Authorization` header reaches curl through standard input in every call; no other header or part of the token changes | Read the diff and the whole script: `request` is the only place curl is started, with `-K -` fed by the shell's `printf`. The other arguments are unchanged. | YES |
| AC2: the token is in no argument of any process and in no message | The token is used only by the two settings checks and the `printf` built into `sh`. curl's output, errors included, is captured and not shown. | YES |
| AC2: a token with a quote, backslash, line break or control character is refused, naming the setting and not the value | The `case` after the "is required" check: fixed message, runs before any call. | YES |
| AC3: same commands, stdout, exit codes, error codes, idempotency key and body | Only the header argument and the pipe changed; `request` still runs in the caller's shell. The three real-API script tests pass (T's run). | YES. The one new refusal is the one AC2 requires. |
| AC4: test with a stand-in curl, every command and a failing call, run in CI with no workflow change, runnable with no server build or network | `scripts/test-fleet-enroll-bot.sh`, run by `the_script_keeps_the_token_off_every_command_line` in `test fleet_http`. The `rust-tests` job has no path filter. I ran the script at head: exit 0, 65 `ok`, no `FAIL`. The file-form clause does not apply (stdin is used). | YES |
| AC5: sibling scripts fixed or named; `docs/` examples named | Searched `scripts/` for tokens and `Authorization`: no other script passes a token as an argument. The items to name are listed below. | YES |
| AC6: one changelog line under the unreleased section | `CHANGELOG.md`, `## Unreleased`, `### Fixed`, one entry ending `(#220)`. | YES |

Public-repository rule: a search of the run's handoff files and the new test for home-directory paths, host names,
personal names and IP addresses found none. The test token is made up.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No API change. |
| Error handling | PASS | The refused call, refused write and no-answer messages are as before. |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | A: PASS twice. No quality finding here conflicts with it. |
| Code organization | PASS | A small change in place; the comments match the behaviour. No dead code or TODO added. No new dependency. |
| Security | PASS | See AC1 and AC2. Stdin leaves no file to protect or remove. |
| Performance | PASS | One built-in `printf` per call. |
| Visual regression | N/A | No visual surface. |
| Naming consistency | PASS | Follows `scripts/release-preflight.sh` and `scripts/test-release-preflight.sh`. |
| Test quality (`<release>/testing/test-quality.md` section 7) | PASS | See below. |

### Test quality

- **Behaviour, not structure:** the checks look at what programs receive, what the script prints and what it leaves
  behind. The stand-in accepts `-K -` or `--config -`.
- **Fails for the right reason:** T-red shows 38 failures on the old script, and T-green shows seven separate breakages
  each failing.
- **Tier and duplication:** one shell script that needs no server, and one short Rust runner that only puts it in CI. It
  does not repeat what the three real-API tests prove.
- **Proportion:** most checks come from one table of four privacy checks per run, over the commands AC4 lists, and one
  table of refused tokens. The refused samples go past one per alternative of the `case`, and a trailing line break,
  a trailing carriage return and DEL each catch a different weaker check. The tab sample adds the least; it is cheap
  and not worth a rework.
- **Smells:** none found. The checks that already passed in RED guard what AC3 says must not change.

## Scope check

F delivered the phase scope. The only extra is one clause in `docs/fleet-automation.md` (A, finding 9, optional); the
curl examples under `docs/`, which the brief excludes, are untouched.

## Verdict

PASS: all six acceptance criteria are met and quality is acceptable. Ready for O to commit.

## Advisory notes

For the run's report (AC5). None of these is changed by this story:

1. `docs/fleet-automation.md`, `docs/fleet-agent.md` and `docs/per-run-runners.md` show
   `curl -H "Authorization: Bearer $GRIDOPS_API_TOKEN"`, which puts the token on the reader's command line.
2. `compose.yaml:113`: the manager healthcheck passes `GRIDOPS_MANAGER_TOKEN` to curl with `--header`. It is the same
   fault outside `scripts/`; `handoff-F.md` does not name it, so the report should. Worth a follow-up issue.
3. `scripts/release-preflight.sh` and `scripts/pull-tart-image-resumable.sh` write a token into a curl config without
   refusing a quote, backslash or line break.
4. The `approve` retry on `revision_conflict` does not happen, because `die` inside `request` ends the script. It is
   older than this change, but the comment in `cmd_approve` and `docs/fleet-automation.md` still promise it. Worth a
   follow-up issue.
