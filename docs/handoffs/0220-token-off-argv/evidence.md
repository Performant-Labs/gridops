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
- **Fact:** the "refused write" check relies on `activate` calling `request` outside a command substitution, so a refusal inside `request` must end the script itself.
  **Source:** `scripts/fleet-enroll-bot.sh:249-250`
  **Verbatim excerpt:**
  >   for backend in $backends; do
  >     request POST "/hosts/$host/backends/$backend/enabled" '' '{"enabled":true}' >/dev/null
- **Fact:** CI runs each Rust part through this line, so the Rust runner of the script test runs on every pull request that runs the Rust jobs.
  **Source:** `.github/workflows/ci.yml:311`
  **Verbatim excerpt:**
  >         run: sh scripts/check-temp-leaks.sh node scripts/rust-test-parts.mjs run ${{ matrix.part }}
