# Handoff-T-red: Phase 4 - fleet-enroll-bot.sh keeps the API token off curl's command line (#220)

**Date:** 2027-01-01
**Branch:** issue-0220-token-off-argv
**Brief / wireframe reviewed:** `docs/handoffs/0220-token-off-argv/brief.md`, `docs/handoffs/0220-token-off-argv/handoff-A.md`; no wireframe (no UI)

## A precondition

Confirmed: A returned PASS on the plan (Phase 3), no blocking findings. A's findings 1 to 5 are followed: the channel is stdin.

## Tests authored

**`scripts/test-fleet-enroll-bot.sh`** (new): runs the real script with a stand-in `curl` and a made-up token. It needs `jq`,
no server, network or build, and takes about half a second. Pass-through stand-ins for the other programs (jq, sed, tail,
date, sleep, tr, od, uuidgen, and likely new ones such as `env`, `cat`, `mktemp`) record their arguments too.

| Checks | Criterion | Runs |
|---|---|---|
| the token is in no argument of any program | AC2, AC4 | issue, approve, approve --host, activate --pool, recover, a refused call (403), no answer, a token with punctuation |
| every call gets the header from curl's config on stdin | AC1, AC4 | the same |
| the token is not in the output (stdout and stderr); no file is left behind | AC2, AC4 | the same |
| the only `-H` arguments are Content-Type and Idempotency-Key | AC1, AC3 | issue |
| a token with a quote, backslash, line break (inside or last), carriage return, tab or DEL exits 1, names `GRIDOPS_API_TOKEN`, starts no curl, shows no part of the value | AC2 | 7 tokens |
| same stdout, calls, body, exit code and error text | AC3 | each command and the failing calls |

**`the_script_keeps_the_token_off_every_command_line`** in `crates/gridops-api/tests/fleet_http/api_tokens.rs` (new, plain
`#[test]`, no server): runs the script above and prints its output on failure. `test fleet_http` is already in a CI part, so
no workflow or parts-list change is needed.

Any file-based form fails the header check, whether or not the file is left behind or readable, because A ruled for stdin.
Not tested: AC5 (a survey) and AC6 (the changelog line), which T checks by reading in Phase 6.

## RED confirmation

`sh scripts/test-fleet-enroll-bot.sh`: exit 1, 38 checks fail, each on the missing behaviour:

- 8 runs x 2: `FAIL <run>: the token is in no argument of any program` and
  `FAIL <run>: every call gets the header from curl's config on stdin`, for `issue`, `approve`, `approve --host`, `activate`,
  `recover`, `refused call`, `no answer` and `token with punctuation`. The token is in curl's `-H` argument today.
- 1: `FAIL issue: the other headers stay, and only they are arguments`. Authorization is among them today.
- 7 tokens x 3: `FAIL token with <character>: refused, naming the setting`, `... curl is not started` and
  `... no part of the value is shown`. Today the script accepts such a token and sends it.

The other 27 checks pass today on purpose: they guard what must not change (AC3) or must not start (printing the token,
leaving a file).

`sh scripts/check-temp-leaks.sh cargo test -p gridops-api --locked --test fleet_http script`: 3 passed, 1 failed, and no
temporary files were left. The failure is the new test, which prints the same 38 `FAIL` lines:

```
test api_tokens::the_script_refuses_unsafe_urls_and_missing_tokens ... ok
test api_tokens::the_script_keeps_the_token_off_every_command_line ... FAILED
test api_tokens::the_documented_script_onboards_a_host_end_to_end ... ok
test api_tokens::the_documented_script_recovers_a_quarantined_host ... ok
```

The three that pass are the existing tests AC3 names. `cargo fmt --all -- --check` and `cargo clippy` on `fleet_http` are
clean: the tests compile now and wait for no new symbol from F. The rest of the workspace suite was not run in this phase.

Checked against copies in a scratch folder, not in the worktree:

- With a reference repair (config on stdin, `case` refusal) all checks pass, under dash and bash.
- Each of these wrong repairs fails: the header in a temp file, an external `printf` (`env printf`), the token inside
  printf's format string, no refusal, the refusal showing the value, curl's error text shown to the caller.

`shellcheck` is clean on the new script, and the secret scan finds nothing in it.

## Ready for F

Confirmed RED is valid; F may implement against these tests. For F:

- The stand-in accepts `-K -` or `--config -`, and wants the value quoted: `header = "Authorization: Bearer <token>"`.
- Keep the error texts as they are; do not add curl's own output to "request to ... failed".
- The changelog line (AC6) and the script's header comment (A, finding 9) have no test.
