#!/bin/sh
# usage: run-files.sh <log> <files...>; same environment as run.sh
L=$1; shift
W=$(cd "$(dirname "$0")/../../.." && pwd)
export PATH=/Volumes/CORSAIR/projects/omb-rust-build/tool-shims:$PATH
export OMB_RUST_BIN=$W/backend/rust/target/default/release/omb-backend
export OMB_RUST_CONTRACT_BIN=$W/backend/rust/target/fixture/release/omb-backend
for v in ARCHIVE BOT_API BRANCH DEFAULT DISPATCH EDIT JOURNAL LINK MESSAGE_PIN SSE STARTUP_SSE TASK_CREATE; do export OMB_RUST_${v}_BIN=$OMB_RUST_BIN; done
cd "$W" && node verification/with-upstream.mjs node --test "$@" > "$L" 2>&1
