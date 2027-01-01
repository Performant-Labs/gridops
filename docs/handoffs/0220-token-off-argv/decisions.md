# Decisions: #220 fleet-enroll-bot.sh keeps the API token off curl's command line

## A (Phase 3, Architecture, up-front plan review) - 2027-01-01T10:19:53-07:00
- **Decided:**
  - PASS, with no blocking findings and 9 warnings (`handoff-A.md`).
  - The token goes to curl through its config on stdin (`-K -`), inline in `request`, as in `scripts/release-preflight.sh`. No temp file and no shared helper.
  - The refusal of a token that a config cannot carry sits with the settings checks at the top of the script.
  - The test is `scripts/test-fleet-enroll-bot.sh`, which CI runs through one short Rust test in `fleet_http/api_tokens.rs`.
- **Assumed:**
  - With no `survey.md`, the brief and the files it names stand in for the Reuse map.
  - `printf` is built into the machine's `sh`, as in dash, bash and zsh; `scripts/release-preflight.sh` already relies on this.
- **Hedged:**
  - The approve retry on `revision_conflict` does not work today. It is left alone because the brief says nothing else changes; it needs its own issue.
  - Recording the arguments of tools other than curl is left to T.
- **Evidence:**
  - Read in full: `scripts/fleet-enroll-bot.sh`, `scripts/configure-tart-manager.sh`. Read in part: the two preflight scripts, `scripts/pull-tart-image-resumable.sh`, `scripts/install-tart-agent.sh`, the script tests in `fleet_http`, `.github/workflows/ci.yml`, `scripts/rust-test-parts.mjs`.
  - Searched `scripts/` and `deploy/` for tokens given to curl, awk, sed, jq, ssh or sudo: only `fleet-enroll-bot.sh` puts one in an argument.
  - Ran `approve --host` with a stand-in curl that answers 409 to the approve call: one approve call, exit 1, no error code printed, and the made-up token in all 3 recorded argument lists.
  - Ran the proposed `case` pattern in dash: it refuses a quote, backslash, line break, tab and DEL, and accepts plain letters.

## T (Phase 4, RED) - 2027-01-01T10:25:00-07:00
- **Decided:**
  - The checks are in `scripts/test-fleet-enroll-bot.sh`; one plain Rust test in `fleet_http/api_tokens.rs` runs it in CI.
  - The test accepts stdin only, as A ruled, so any file-based repair fails it.
  - Arguments of the other programs are recorded too, not only curl's (A, finding 6).
  - The stand-in curl answers with or without a token, so a run reaches every call and only the privacy checks fail in RED.
- **Assumed:**
  - `printf` is built into `sh`. The test would catch it only if it were started through `env` or another recorded program.
- **Hedged:**
  - The stand-in does not parse a curl config as curl does. The existing tests against the real API, with the real curl, cover that.
  - A refused approve POST is not tested: its retry is broken today and out of scope (A, finding 7).
- **Evidence:**
  - RED: 38 failing checks, 27 passing guards. A reference repair in scratch passes all; 6 wrong repairs each fail.

- **Waiver:** the T-red commit asked the pre-commit hook to skip its type check (AFTERSIGHT_RED_COMMIT=T-red): its tests come before their code.

## F (Phase 5, Implementation) - 2027-01-01T10:48:03-07:00
- **Decided:**
  - `request` pipes the header from `printf` into curl's `-K -`, as `scripts/release-preflight.sh` does. Nothing else in it changed.
  - The refusal of a quote, a backslash or a control character is a `case` right after the "is required" check.
  - One clause in `docs/fleet-automation.md` says the token is not put on a command line (A, finding 9, optional).
- **Assumed:**
  - `printf` is built into `sh`, as A and T assumed. A shell without it would start a program with the token as an argument.
- **Hedged:**
  - The `approve` retry, the docs examples and the unchecked tokens in two sibling scripts are named in `handoff-F.md`, not changed.
- **Evidence:**
  - `scripts/test-fleet-enroll-bot.sh` passes under dash and bash; the 4 script tests in `fleet_http` pass and leave no temp files.
  - With the real curl and a local echo server, the header arrived exactly as given for 4 kinds of token.

## T (Phase 6, GREEN) - 2027-01-01T11:04:30-07:00
- **Decided:**
  - PASS, with no blocking issue. No test and no production code changed.
  - The 14 `gridops-manager` failures under the leak check are the environment's (socket path too long), not this change's: the crate passes alone.
- **Assumed:**
  - CI's shorter temporary path keeps those socket tests within the limit.
- **Hedged:**
  - The web tests and Playwright were not run: no web file changed.
  - The `approve` retry, the docs examples and the two sibling scripts' unchecked tokens stay for the report.
- **Evidence:**
  - Script checks: 65 ok under dash and bash. Seven changes to a scratch copy of the script each make them fail.
  - Workspace: fmt and clippy clean; 2471 passed and 14 failed (`SUN_LEN`) with no temporary files left; `gridops-manager` alone 118 passed.

## A (Phase 7, Anti-duplication gate) - 2027-01-01T11:06:07-07:00
- **Decided:**
  - PASS: `request` was extended in place with the stdin form already used by `scripts/release-preflight.sh`. No parallel path.
- **Assumed:**
  - With no `survey.md`, the brief and `handoff-A.md` stand in for the Reuse map.
- **Hedged:**
  - `compose.yaml:113` puts the manager token on curl's command line in a healthcheck. It is outside this diff and should be named in the report.
- **Evidence:**
  - Read the code diff from 6c1c2f78 to 340a2ccf, `scripts/fleet-enroll-bot.sh` in full, and the script tests in `fleet_http`. No test was run: runtime is not this gate's check.
