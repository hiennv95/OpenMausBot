#!/bin/sh
# usage: run.sh <log> [test name pattern] [test files...]; runs from the worktree root against target/release
W=$(cd "$(dirname "$0")/../../.." && pwd)
log=$1; pattern=$2; shift 2 2>/dev/null
export OMB_RUST_BIN=${OMB_RUST_BIN:-$W/backend/rust/target/release/omb-backend}
export OMB_RUST_MARKDOWN_BIN=${OMB_RUST_MARKDOWN_BIN:-$W/backend/rust/target/release/examples/markdown_links}
[ $# -gt 0 ] || set -- backend/rust/tests/differential/markdown-links.test.mjs backend/rust/tests/differential/history.test.mjs
cd "$W" && node verification/with-upstream.mjs node --test ${pattern:+--test-name-pattern="$pattern"} "$@" > "$log" 2>&1
