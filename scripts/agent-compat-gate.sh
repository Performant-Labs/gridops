#!/bin/sh
# Gate an agent rollout on the API that is deployed (#381).
#
# Builds the API at the commit production runs, then runs this checkout's real
# agent against it (`compat::` in crates/gridops-api/tests/fleet_http). Exits
# non-zero, with the API's `fleet request refused` lines, if that API refuses
# any inventory or heartbeat the agent sends. Run it before staging or swapping
# an agent binary built from this checkout.
#
#   scripts/agent-compat-gate.sh --api-url https://gridops.example.com
#   scripts/agent-compat-gate.sh --api-commit bed58b1
#
# --api-url reads the commit from the API's /api/health. The deployed API's
# build is kept under target/compat (GRIDOPS_COMPAT_TARGET_DIR overrides), so a
# second run against the same commit only recompiles what changed.
set -eu

usage() {
    echo "usage: $0 --api-url <deployed API origin> | --api-commit <commit>" >&2
    exit 2
}

api_url=
commit=
while [ $# -gt 0 ]; do
    case $1 in
        --api-url) [ $# -ge 2 ] || usage; api_url=$2; shift 2 ;;
        --api-commit) [ $# -ge 2 ] || usage; commit=$2; shift 2 ;;
        *) usage ;;
    esac
done
if [ -z "$commit" ]; then
    [ -n "$api_url" ] || usage
    commit=$(curl -fsS --max-time 20 "${api_url%/}/api/health" |
        sed -n 's/.*"commit":"\([0-9a-f]\{7,40\}\)".*/\1/p')
    [ -n "$commit" ] || {
        echo "agent-compat-gate: ${api_url%/}/api/health reported no commit" >&2
        exit 1
    }
fi

root=$(git rev-parse --show-toplevel)
cd "$root"
if ! git cat-file -e "$commit^{commit}" 2>/dev/null; then
    git fetch -q origin
    git cat-file -e "$commit^{commit}" 2>/dev/null || {
        echo "agent-compat-gate: commit $commit is not in this repository" >&2
        exit 1
    }
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/agent-compat-gate.XXXXXX")
cleanup() {
    git worktree remove --force "$work/api" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT INT TERM
git worktree add -q --detach "$work/api" "$commit"

target=${GRIDOPS_COMPAT_TARGET_DIR:-$root/target/compat}
echo "agent-compat-gate: building the API at $commit"
CARGO_TARGET_DIR=$target cargo build -q --locked \
    --manifest-path "$work/api/Cargo.toml" -p gridops-api --bin gridops-api
cp "$target/debug/gridops-api" "$work/gridops-api"

agent=$(git rev-parse --short HEAD)
echo "agent-compat-gate: running the agent at $agent against it"
GRIDOPS_COMPAT_API_BIN=$work/gridops-api cargo test -q --locked -p gridops-api \
    --test fleet_http -- --ignored --exact \
    compat::the_agent_holds_its_session_against_the_deployed_api
echo "agent-compat-gate: the agent at $agent holds its session against the API at $commit"
