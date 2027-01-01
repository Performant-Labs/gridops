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
