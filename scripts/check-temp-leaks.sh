#!/bin/sh
# Runs a test command with TMPDIR pointed at a fresh, empty directory, and
# fails if the command leaves anything behind there (#370). Tests that create
# temporary folders and never remove them filled a CI host's /tmp; this
# catches a new one in the run that adds it.
#   sh scripts/check-temp-leaks.sh cargo test --workspace --locked
# Exits with the command's status when it fails, 1 when it passed but left
# entries, and 2 when it cannot set up. The directory is removed afterwards,
# leftovers included, so a failing run does not leak either.
set -u

if [ "$#" -eq 0 ]; then
  echo "usage: $0 <command> [argument...]" >&2
  exit 2
fi

# Outside the working tree: some tests run cargo inside TMPDIR, and cargo
# refuses a package that sits under another workspace.
scratch="$(mktemp -d "${TMPDIR:-/tmp}/temp-leak-check.XXXXXX")" || exit 2
cleanup() {
  chmod -R u+w "$scratch" 2>/dev/null
  rm -rf "$scratch" 2>/dev/null
}
trap cleanup EXIT
trap 'exit 130' INT TERM

TMPDIR="$scratch" "$@"
status=$?

left="$(find "$scratch" -mindepth 1 -maxdepth 1 | wc -l | tr -d " ")"
if [ "$left" -ne 0 ]; then
  echo "error: the run left $left entries in its temporary directory; each test must remove what it creates:" >&2
  find "$scratch" -mindepth 1 -maxdepth 1 | sed "s|^$scratch/|  |" | sort | head -n 50 >&2
  [ "$left" -gt 50 ] && echo "  ... and $((left - 50)) more" >&2
  [ "$status" -eq 0 ] && status=1
else
  echo "the run left no entries in its temporary directory"
fi
exit "$status"
