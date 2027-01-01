# Handoff-F: Phase 5 - fleet-enroll-bot.sh keeps the API token off curl's command line (#220)

**Date:** 2027-01-01
**Branch:** issue-0220-token-off-argv
**Issue:** #220

## What was done

- `scripts/fleet-enroll-bot.sh`:
  - `request` no longer passes `-H "Authorization: ..."`. curl reads that header from its config on stdin (`-K -`).
  - A token with a double quote, a backslash or a control character is refused at the start, before any call. The message
    names `GRIDOPS_API_TOKEN` and not its value.
  - The header comment and the comment on `request` say how the token travels and what is refused.
- `docs/fleet-automation.md`: "The script" now says the token is never put on a command line either (one clause, rewrapped).
- `CHANGELOG.md`: one entry under `## Unreleased`, `### Fixed`.

## Design decisions

- **Stdin, not a 0600 file:** A's ruling (finding 1). There is nothing to clean up, and the script has no temp file today.
- **`printf` piped into curl, not a here-document:** it is the form in `scripts/release-preflight.sh`, and some shells write a
  here-document to a temp file. It relies on `printf` being built into `sh`, as in dash, bash and zsh.
- **Only the pipe is in a subshell:** `request` still runs in the caller's shell, so a refused write still ends the script
  (finding 2).
- **The refusal covers only what a quoted config value cannot carry.** There is no check that the token looks like `gat_...`
  (finding 3).

## Reuse / extend-vs-new

Extended `request` in `scripts/fleet-enroll-bot.sh`, with the pattern of `request` in `scripts/release-preflight.sh`. No new
file, function or helper.

## Architecture notes for A

None: no new dependency, and no change to an interface, schema or contract. One input is newly refused:
a token with a quote, a backslash or a control character.

## Deviations from spec / wireframe

None. No wireframe (no UI).

## Tier 1 self-check (incl. tests now GREEN)

`sh scripts/test-fleet-enroll-bot.sh`: `all passed`, no `FAIL` line (38 failed in RED). The same when both the test and the
script run under bash.

`sh scripts/check-temp-leaks.sh cargo test -p gridops-api --locked --test fleet_http script`:

```
running 4 tests
test api_tokens::the_script_refuses_unsafe_urls_and_missing_tokens ... ok
test api_tokens::the_script_keeps_the_token_off_every_command_line ... ok
test api_tokens::the_documented_script_onboards_a_host_end_to_end ... ok
test api_tokens::the_documented_script_recovers_a_quarantined_host ... ok

test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 241 filtered out; finished in 0.68s

the run left no entries in its temporary directory
```

- `cargo fmt --all -- --check`: clean.
- `shellcheck scripts/fleet-enroll-bot.sh`: one info note (SC2086), on the `jq` line that reads the error code, which this
  change does not touch.
- The real curl (8.23.0) against a local echo server, `issue` under dash and bash: the server received exactly one
  `Authorization` header, equal to the token, for a plain token, one with `%s%%d$HOME#a=b:c'd`, one with spaces and `#`, and
  one of 5,000 characters.

Not run: the other tests of `fleet_http` and the rest of the workspace suite. No Rust production code changed.

## Evidence appendix

`docs/handoffs/0220-token-off-argv/evidence.md`

## Tests that look wrong (for T)

None.

## Known issues

None against the acceptance criteria. For the report (AC5, and A's findings 7 and 8), all left unchanged:

- **Documentation examples:** `docs/fleet-automation.md`, `docs/fleet-agent.md` and `docs/per-run-runners.md` show
  `curl -H "Authorization: Bearer $GRIDOPS_API_TOKEN"`, which puts the token on the reader's own command line.
- **Sibling scripts:** no other script under `scripts/` puts a token in an argument. `scripts/release-preflight.sh` and
  `scripts/pull-tart-image-resumable.sh` write a token into a curl config without refusing a quote, a backslash or a line
  break.
- **Retry in `approve`:** the retry on `revision_conflict` does not happen, because `die` inside `request` ends the script
  with its message hidden. This fault is older than this change and needs its own issue. A comment in
  `cmd_approve` and `docs/fleet-automation.md` still describe the retry.

## Files changed

- `scripts/fleet-enroll-bot.sh`
- `docs/fleet-automation.md`
- `CHANGELOG.md`
