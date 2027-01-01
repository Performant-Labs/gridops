# Evidence: #220 (source facts outside the diff)

- **Fact:** curl's config on stdin, written by the shell's `printf`, is how another script here already passes the same header.
  **Source:** `scripts/release-preflight.sh:154-155`
  **Verbatim excerpt:**
  >   status=$(printf 'header = "Authorization: Bearer %s"\n' "$TOKEN" |
  >     curl -sS -K - -X "$method" --retry 3 $retry_all --connect-timeout 10 --max-time 30 \
- **Fact:** the Rust test program that runs the new script test is already in a CI part, so no workflow or list change is needed.
  **Source:** `scripts/rust-test-parts.mjs:52`
  **Verbatim excerpt:**
  >     "test fleet_http" /* 413 */,
- **Fact:** the token is read from the environment into `TOKEN`, and `request` is the only place that uses it after the settings checks.
  **Source:** `scripts/fleet-enroll-bot.sh:37`
  **Verbatim excerpt:**
  > TOKEN="${GRIDOPS_API_TOKEN:-}"
