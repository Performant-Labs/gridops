#!/bin/sh
# Tests that fleet-enroll-bot.sh keeps the API token off every command line
# (#220), with a stand-in for curl. Needs jq, no network, no GridOps and no
# build, and touches nothing outside a temp directory.
#
#   sh scripts/test-fleet-enroll-bot.sh
#
# CI runs it from crates/gridops-api/tests/fleet_http/api_tokens.rs.
# Checks are strings run by eval after each run, as in test-install.sh.
# shellcheck disable=SC2016,SC2034
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
command -v jq >/dev/null 2>&1 || { echo "jq is required" >&2; exit 2; }
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
trap 'exit 130' INT TERM HUP
stubs="$tmp/stubs"
mkdir -p "$stubs" "$tmp/log" "$tmp/home" "$tmp/scratch"

# Made up; no such token exists.
token="gat_faketokenfaketokenfaketoken"

# curl: a tiny GridOps that answers by route, whether or not it got a token,
# so that a run goes through every call its command makes. It reads stdin
# only when told that its config is there, as the real one does.
#   FAKE_REFUSE=POST  every call with that method is refused with a 403
#   FAKE_DOWN=1       no answer; the error text quotes the config, as an error
#                     about a config line can
# In $LOG: argv (every argument), headers (the -H ones), requests (one line
# per call), authorized (the same line, when the config on stdin carried the
# exact header) and bodies.
cat > "$stubs/curl" <<'STUB'
#!/bin/sh
printf 'curl: <%s>\n' "$@" >> "$LOG/argv"
method=GET; url=""; config=""; body=""
while [ $# -gt 0 ]; do
  case "$1" in
    -X) method="$2"; shift ;;
    -K|--config) [ "$2" != - ] || config="$(cat)"; shift ;;
    -H|--header) printf '%s\n' "$2" >> "$LOG/headers"; shift ;;
    -d|--data) body="$2"; shift ;;
    -w|--connect-timeout|--max-time) shift ;;
    -*) ;;
    *) url="$1" ;;
  esac
  shift
done
call="$method ${url#https://gridops.example.com/api/v1/fleet}"
printf '%s\n' "$call" >> "$LOG/requests"
[ -z "$body" ] || printf '%s\n' "$body" >> "$LOG/bodies"
case "$config" in
  *"header"*"\"Authorization: Bearer $FAKE_TOKEN\""*) printf '%s\n' "$call" >> "$LOG/authorized" ;;
esac
if [ -n "${FAKE_DOWN:-}" ]; then
  printf 'curl: (7) Failed to connect; config: %s\n' "$config" >&2
  exit 7
fi
# reply <status> <body>: like curl -w '\n%{http_code}'.
reply() { printf '%s\n%s' "$2" "$1"; exit 0; }
[ "${FAKE_REFUSE:-}" != "$method" ] || reply 403 '{"code":"forbidden","message":"Fleet action is not authorized"}'
case "$call" in
  "POST /enrollments") reply 201 '{"code":"one-time-code","enrollmentId":"e-1"}' ;;
  "GET /enrollments/e-1") reply 200 '{"consumedHostId":"h-1"}' ;;
  "GET /hosts/h-1") reply 200 '{"item":{"policyRevision":7,"enrollment":"pending","integrity":"unverified","enrollmentTargetIds":["t-1"],"approvalEvidence":{"state":"available","expectedRevision":7,"expectedInventoryRevision":3,"expectedInventoryDigest":"digest"}}}' ;;
  "POST /hosts/h-1/recover") reply 201 '{"status":"issued","code":"recovery-code","enrollmentId":"e-2"}' ;;
  "POST /hosts/h-1/approve") reply 200 '{}' ;;
  "GET /hosts/h-1/backends") reply 200 '{"items":[{"id":"b-1"}]}' ;;
  "POST /hosts/h-1/backends/b-1/enabled") reply 200 '{}' ;;
  "POST /hosts/h-1/lifecycle") reply 200 '{}' ;;
  "GET /pools/p-1/profile") reply 200 '{"item":{"enabled":false,"placement":"fleet","mode":"ephemeral","cpuMillis":1000,"memoryMiB":1024,"diskBytes":1,"platforms":[]}}' ;;
  "PUT /pools/p-1/profile") reply 200 '{}' ;;
esac
reply 404 '{"code":"not_found"}'
STUB

# Every other program the script starts, or could start to handle the token:
# note the arguments, then run the real one.
for tool in jq sed tail head date sleep tr od uuidgen cat env awk grep tee mktemp chmod rm; do
  real="$(command -v "$tool" 2>/dev/null)" || continue
  case "$real" in /*) ;; *) continue ;; esac
  cat > "$stubs/$tool" <<STUB
#!/bin/sh
printf '$tool: <%s>\n' "\$@" >> "\$LOG/argv"
exec "$real" "\$@"
STUB
done
chmod +x "$stubs"/*

failures=0
check() { if eval "$2"; then echo "ok   $1"; else echo "FAIL $1"; failures=$((failures + 1)); fi; }

# run <token> <settings> <command> [argument...]: the script with the
# stand-ins first on PATH. The settings are VAR=value words, or "". Sets
# $status, $out (stdout) and $err (stderr).
run() {
  given=$1 settings=$2
  shift 2
  for log in argv headers requests authorized bodies; do : > "$tmp/log/$log"; done
  # shellcheck disable=SC2086
  if env -i PATH="$stubs:$PATH" HOME="$tmp/home" TMPDIR="$tmp/scratch" LOG="$tmp/log" \
    FAKE_TOKEN="$given" GRIDOPS_URL=https://gridops.example.com GRIDOPS_API_TOKEN="$given" \
    GRIDOPS_POLL_SECONDS=0 GRIDOPS_TIMEOUT_SECONDS=5 $settings \
    sh "$here/fleet-enroll-bot.sh" "$@" > "$tmp/out" 2> "$tmp/err" < /dev/null
  then status=0; else status=$?; fi
  out="$(cat "$tmp/out")"; err="$(cat "$tmp/err")"
}
logged() { cat "$tmp/log/$1"; }

# private <name>: what must hold after any run that got as far as curl.
private() {
  check "$1: the token is in no argument of any program" '[ -s "$tmp/log/argv" ] && ! grep -qF -e "$given" "$tmp/log/argv"'
  check "$1: every call gets the header from curl's config on stdin" '[ -s "$tmp/log/requests" ] && cmp -s "$tmp/log/requests" "$tmp/log/authorized"'
  check "$1: the token is not in the output" '! grep -qF -e "$given" "$tmp/out" "$tmp/err"'
  check "$1: no file is left behind" '[ -z "$(ls -A "$tmp/scratch" "$tmp/home" | grep -v -e ":$" -e "^$")" ]'
}

# 1. Every command: the token stays private, and what the caller and the API
# see is what it always was.
run "$token" GRIDOPS_IDEMPOTENCY_KEY=key-1 issue t-1 t-2
private "issue"
check "issue: the code and the enrollment id on stdout" '[ $status = 0 ] && [ "$out" = "code=one-time-code
enrollment_id=e-1" ]'
check "issue: the code is on stdout only" '! grep -q "one-time-code" "$tmp/err"'
check "issue: the same call and body" '[ "$(logged requests)" = "POST /enrollments" ] && [ "$(logged bodies | jq -c .)" = "{\"targetIds\":[\"t-1\",\"t-2\"]}" ]'
check "issue: the other headers stay, and only they are arguments" '[ "$(logged headers | sort)" = "Content-Type: application/json
Idempotency-Key: key-1" ]'

run "$token" "" approve e-1
private "approve"
check "approve: waits, approves and prints the host id" '[ $status = 0 ] && [ "$out" = "host_id=h-1" ] && [ "$(logged requests)" = "GET /enrollments/e-1
GET /hosts/h-1
POST /hosts/h-1/approve" ]'

run "$token" "" approve --host h-1
private "approve --host"
check "approve --host: waits, approves and prints the host id" '[ $status = 0 ] && [ "$out" = "host_id=h-1" ] && [ "$(logged requests)" = "GET /hosts/h-1
GET /hosts/h-1
POST /hosts/h-1/approve" ]'

run "$token" "" activate h-1 --pool p-1
private "activate"
check "activate: enables the runtime, the host and the pool" '[ $status = 0 ] && [ "$out" = "host_id=h-1" ] && [ "$(logged requests)" = "GET /hosts/h-1/backends
POST /hosts/h-1/backends/b-1/enabled
GET /hosts/h-1
POST /hosts/h-1/lifecycle
GET /pools/p-1/profile
PUT /pools/p-1/profile" ]'

run "$token" "" recover h-1
private "recover"
check "recover: the code and the ids on stdout" '[ $status = 0 ] && [ "$out" = "code=recovery-code
enrollment_id=e-2
host_id=h-1" ]'

# 2. Failing calls keep their exit code and message.
run "$token" FAKE_REFUSE=POST issue t-1
private "refused call"
check "refused call: exits 1 with the error code on stderr only" '[ $status = 1 ] && [ -z "$out" ] && [ "$err" = "fleet-enroll-bot: POST /enrollments -> 403 forbidden" ]'
# This write is not in a command substitution: the refusal itself must end
# the script, or it would go on to activate the host.
run "$token" FAKE_REFUSE=POST activate h-1
check "refused write: ends the script at that call" '[ $status = 1 ] && [ -z "$out" ] && [ "$err" = "fleet-enroll-bot: POST /hosts/h-1/backends/b-1/enabled -> 403 forbidden" ] && [ "$(logged requests | tail -n 1)" = "POST /hosts/h-1/backends/b-1/enabled" ]'
run "$token" FAKE_DOWN=1 issue t-1
private "no answer"
check "no answer: exits 1 and says which request failed" '[ $status = 1 ] && [ -z "$out" ] && [ "$err" = "fleet-enroll-bot: request to /enrollments failed" ]'

# 3. A token with characters that mean something to printf, the shell or a
# config comment, but that a quoted config value carries as they are.
run 'gat_fake%s%%fake$HOME#fake=fake:fake' "" issue t-1
private "token with punctuation"
check "token with punctuation: is accepted" '[ $status = 0 ]'

# 4. A token that a config cannot carry exactly is refused before any call.
refused() { # <name> <token>
  run "$2" "" issue t-1
  check "token with $1: refused, naming the setting" '[ $status = 1 ] && [ -z "$out" ] && grep -q "GRIDOPS_API_TOKEN" "$tmp/err"'
  check "token with $1: curl is not started" '[ ! -s "$tmp/log/requests" ]'
  check "token with $1: no part of the value is shown" '! grep -q -e "gat_" -e "fakestart" -e "fakeend" "$tmp/err" "$tmp/log/argv"'
}
nl='
'
refused "a double quote" 'gat_fakestart"fakeend'
refused "a backslash" 'gat_fakestart\fakeend'
refused "a line break" "gat_fakestart${nl}fakeend"
refused "a line break at the end" "gat_fakestart$nl"
refused "a carriage return at the end" "$(printf 'gat_fakestart\r')"
refused "a tab" "$(printf 'gat_fakestart\tfakeend')"
refused "a delete character" "$(printf 'gat_fakestart\177fakeend')"

[ "$failures" = 0 ] || { echo "$failures failed"; exit 1; }
echo "all passed"
