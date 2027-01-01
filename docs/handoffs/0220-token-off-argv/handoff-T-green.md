# Handoff-T-green: Phase 6 - fleet-enroll-bot.sh keeps the API token off curl's command line (#220)

**Date:** 2027-01-01
**Branch:** issue-0220-token-off-argv
**Issue:** #220
**Handoff-F reviewed:** `docs/handoffs/0220-token-off-argv/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0220-token-off-argv/handoff-T-red.md`

**Verdict:** PASS. No blocking issue. No test was changed in this phase.

## GREEN confirmation

- `scripts/test-fleet-enroll-bot.sh` under dash: exit 0, 65 `ok`, 0 `FAIL`. With `sh` as bash for the test and the script:
  exit 0, 65 `ok`.
- The four script tests in `fleet_http/api_tokens.rs` pass in the full run, among them
  `the_script_keeps_the_token_off_every_command_line` and the three that run the real script against the real API.
- Full workspace: `sh scripts/check-temp-leaks.sh cargo test --workspace --locked --no-fail-fast` with
  `GRIDOPS_TEST_REQUIRE_TMPFS=1`: 2471 passed, 14 failed, 25 ignored, and no temporary files left. All 14 are in
  `gridops-manager` and all say `path must be shorter than SUN_LEN`: the run's temporary folder plus the leak check's own is
  too long for a Unix socket. `cargo test -p gridops-manager --locked` without the extra folder: 118 passed, 0 failed.
  The change touches no manager code.

The tests pin the behaviour. Each of these changes to a scratch copy of the script makes the test fail:

| Change | `FAIL` lines |
|---|---|
| the script as it was before F | 38 |
| the refusal removed | 14 |
| `-K -` removed | 8 |
| `env printf` (an external program gets the token) | 8 |
| curl's error text added to "request to ... failed" | 2 |
| the refusal shows the value | 7 |
| control characters no longer refused | 10 |

## Tier 1 results

| Check | Expected | Actual | Result |
|---|---|---|---|
| `cargo fmt --all -- --check` | clean | exit 0 | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | clean | exit 0 | PASS |
| workspace tests | pass | see above | PASS |
| `shellcheck` on the script and its test | no new finding | one info note (SC2086) on the `jq` error-code line, also in the script before this change | PASS |
| `git diff --check` from the brief's commit | clean | exit 0 | PASS |
| server and API smoke | the real script works against the real API | the three existing script tests | PASS |

F's reported commands give the same results here. F's real-curl echo-server check was not repeated: the three real-API tests
use the real curl. The web tests and Playwright were not run: no web file changed, and no web test reads a changed file.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage | each criterion mapped below | PASS |
| Test quality | the mutations above; one script of checks and one short Rust runner; no server needed | PASS |
| Type safety | clippy; no Rust production code changed | PASS |
| Error handling | refused call, refused write, no answer, seven bad tokens | PASS |
| API contract | same calls, bodies, headers, stdout and exit codes | PASS |
| Security | the token is read only by the settings checks and the `printf` built into `sh`; curl's output is not shown | PASS |
| Data integrity, migrations | no database or schema change | N/A |
| Evidence appendix | two entries added to `evidence.md` (the `activate` write calls, the CI step) | PASS |

## Acceptance criteria status

| AC | Status | Backed by |
|---|---|---|
| 1 header through stdin | PASS | "every call gets the header from curl's config on stdin"; "the other headers stay, and only they are arguments" |
| 2 no argument, no message; bad token refused | PASS | "the token is in no argument of any program", "the token is not in the output", the seven refused tokens |
| 3 nothing else changes | PASS | stdout, call, body and error checks per command; the three real-API tests |
| 4 test with a stand-in curl, run in CI | PASS | `scripts/test-fleet-enroll-bot.sh`, run by `the_script_keeps_the_token_off_every_command_line` in `test fleet_http` (part 2); no workflow change |
| 5 sibling scripts | PASS | read: searched `scripts/` and `deploy/`; no other script passes a token as an argument |
| 6 changelog line | PASS | read: `CHANGELOG.md`, `## Unreleased`, `### Fixed` |

## Blocking issues

None.

## Advisory notes

- For the report, as F named them: the `curl -H "Authorization: Bearer $GRIDOPS_API_TOKEN"` examples under `docs/`; the two
  sibling scripts that write a token into a curl config without refusing a quote, backslash or line break; and the `approve`
  retry on `revision_conflict`, which does not happen and needs its own issue.
- Build environment, not this change: an sccache server started during an earlier leak-checked run kept that run's temporary
  folder as its `TMPDIR`. Once the folder was removed, compiles failed with `Failed to create temp dir`. This phase recreated
  the empty folder inside the run's own `TMPDIR` and left the server running.
- No UI surface: U is N/A, ready for S.
