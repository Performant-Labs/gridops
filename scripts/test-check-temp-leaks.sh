#!/bin/sh
# Tests scripts/check-temp-leaks.sh against commands that leave nothing, leave
# entries behind, or fail:
#   sh scripts/test-check-temp-leaks.sh
set -u

here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0

pass() { printf 'ok   %s\n' "$1"; }
fail() { printf 'FAIL %s\n' "$1"; failures=$((failures + 1)); }

check() {
  TMPDIR="$work" sh "$here/check-temp-leaks.sh" "$@" > "$work/out" 2>&1
}

# The scratch directories the script made under $work, once it is done.
scratches() {
  find "$work" -mindepth 1 -maxdepth 1 -name 'temp-leak-check.*' | wc -l | tr -d ' '
}

if check sh -c 'mkdir "$TMPDIR/made" && rmdir "$TMPDIR/made"'; then
  pass "a command that removes what it makes passes"
else
  fail "a command that removes what it makes passes: $(cat "$work/out")"
fi

check sh -c 'case "$TMPDIR" in '"$work"'/temp-leak-check.*) exit 0 ;; *) exit 1 ;; esac'
[ $? -eq 0 ] && pass "the command runs with TMPDIR set to a fresh directory" \
  || fail "the command runs with TMPDIR set to a fresh directory"

check sh -c 'mkdir "$TMPDIR/gridops-left-1" && touch "$TMPDIR/stray-file"'
status=$?
[ "$status" -eq 1 ] && pass "a passing command that leaves entries fails" \
  || fail "a passing command that leaves entries fails (status $status)"
grep -q 'left 2 entries' "$work/out" && grep -q '  gridops-left-1' "$work/out" && grep -q '  stray-file' "$work/out" \
  && pass "the leftover entries are listed" || fail "the leftover entries are listed: $(cat "$work/out")"

check sh -c 'mkdir "$TMPDIR/ro" && touch "$TMPDIR/ro/f" && chmod 0555 "$TMPDIR/ro"'
[ "$(scratches)" -eq 0 ] && pass "the scratch directory is removed, read-only leftovers included" \
  || fail "the scratch directory is removed, read-only leftovers included"

check sh -c 'exit 3'
status=$?
[ "$status" -eq 3 ] && pass "a failing command's status is kept" || fail "a failing command's status is kept (status $status)"

check sh -c 'touch "$TMPDIR/x"; exit 4'
status=$?
[ "$status" -eq 4 ] && grep -q 'left 1 entries' "$work/out" \
  && pass "a failing command that leaves entries keeps its status and lists them" \
  || fail "a failing command that leaves entries keeps its status and lists them (status $status)"

TMPDIR="$work" sh "$here/check-temp-leaks.sh" > /dev/null 2>&1
status=$?
[ "$status" -eq 2 ] && pass "no command is a usage error" || fail "no command is a usage error (status $status)"

[ "$(scratches)" -eq 0 ] && pass "no scratch directory is left behind" || fail "no scratch directory is left behind"

[ "$failures" -eq 0 ] || { echo "$failures failure(s)"; exit 1; }
