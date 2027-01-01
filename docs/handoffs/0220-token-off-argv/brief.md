# [fleet-enroll-bot.sh puts the API token on curl's command line](https://github.com/Performant-Labs/gridops/issues/220)

Title (Conventional Commit): fix(fleet): fleet-enroll-bot.sh keeps the API token off curl's command line (#220)

## Problem

`scripts/fleet-enroll-bot.sh` (`request`, lines 64-70) starts curl with `-H "Authorization: Bearer $TOKEN"`. For as long as
a call runs, the token is in the argument list of that process, which any user of the machine can read from the process
list, and which anything that logs arguments (a `sudo` log, an audit tool) records. The script's header promises that the
token "is never echoed"; the argument list is an echo.

## Wanted

The token reaches curl only through a channel the process list does not show, and appears nowhere else either: not in an
argument of any process the script starts, not in an error text, not in a file other users can read.

## Acceptance criteria

1. In every call the script makes, the `Authorization` header reaches curl through standard input (curl's own config read
   from `-K -`, as `scripts/release-preflight.sh` already does) or through a file only its owner can read (created mode 0600
   before the token is written, removed on every exit of the script: normal end, `die`, and the signals INT, TERM and HUP).
   Standard input is preferred: there is nothing to clean up. No other header, and no part of the token, changes.
2. The token is in no argument of any process the script starts (curl, jq, sed, date, ...), and in no message the script
   prints or lets curl print. A token that a curl config cannot carry exactly (a double quote, a backslash, a line break or
   another control character) is refused with a message that names the setting and not its value.
3. Nothing else changes for a caller: the same commands, the same stdout (the enrollment code stays on stdout only), the same
   exit codes, the same error codes on stderr, the idempotency key and the body as before. The three tests in
   `crates/gridops-api/tests/fleet_http/api_tokens.rs` that run the real script against the real API still pass.
4. Test first, red before the repair and green after: a test with a stand-in `curl` (first on the PATH) that records every
   argument it is given and the standard input it is given, a made-up token (`gat_` and plain letters, no real token, no
   live server), which runs each command of the script (issue, approve, approve --host, activate, recover, and a failing
   call) and checks that the made-up token is in no recorded argument, that the header is in what curl read from its
   configuration, and that the script's own output and error text do not contain it. The test must also fail for the
   file-based form if the file is left behind or readable by others (when the repair uses one). The test runs in CI on every
   pull request with no change to `.github/workflows` (a Rust test of the `fleet_http` group that runs it, or a web test), and
   locally without cargo builds of the server or a network.
5. The same fault in the sibling scripts: the survey found the script above to be the only one under `scripts/` that puts a
   token in a command-line argument (`release-preflight.sh` and `pull-tart-image-resumable.sh` already give it through curl's
   config on stdin). A story that finds another is to fix it in this change when that takes a few lines, and otherwise to
   name it in its report. The documentation pages under `docs/` show `curl -H "Authorization: Bearer $GRIDOPS_API_TOKEN"` in
   examples: that is documentation of the public API and out of this story; name it in the report.
6. CHANGELOG.md has one line under the unreleased section.

## Where to look

- scripts/fleet-enroll-bot.sh: `request`, and the header comment (the promise that the token is never echoed)
- scripts/release-preflight.sh and scripts/test-release-preflight.sh: the same header through curl's config on stdin, and a
  stand-in curl that reads it
- crates/gridops-api/tests/fleet_http/api_tokens.rs (the three runs of the real script), crates/gridops-api/tests/fleet_http/release_preflight.rs
  (a script test run from Rust)
- scripts/rust-test-parts.mjs: every Rust test program must be in exactly one CI part

## Out of scope

- Any change to the API, the server, the token format or its scopes; any live call; any real token (create, read or print none).
- The documentation examples under `docs/`. No deploy, no release.
- Names of machines, people or addresses in the code, the tests, the brief or the handoffs: this repository is public.
