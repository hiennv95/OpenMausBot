#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../../.."
: "${OMB_VERIFY_UPSTREAM_SOURCE:?Run through node verification/with-upstream.mjs}"

export CARGO_TARGET_DIR="$PWD/backend/rust/target"
manifest=backend/rust/Cargo.toml
binary="$CARGO_TARGET_DIR/release/omb-backend"
cargo build --manifest-path "$manifest" --locked --release --features contract-fixture
export OMB_RUST_CONTRACT_BIN="$CARGO_TARGET_DIR/contract-fixture/release/omb-backend"
export OMB_RUST_FIXTURE_BIN="$OMB_RUST_CONTRACT_BIN"
mkdir -p "$(dirname "$OMB_RUST_CONTRACT_BIN")"
install -m 0555 "$binary" "$OMB_RUST_CONTRACT_BIN"

cargo test --manifest-path "$manifest" --locked --release --all-features --no-fail-fast
cargo build --manifest-path "$manifest" --locked --release --features data
data_test=backend/rust/tests/differential/wire-data.test.mjs
OMB_RUST_BIN="$binary" OMB_RUST_DISPATCH_BIN="$binary" node --test "$data_test"

cargo build --manifest-path "$manifest" --locked --release --bins --examples
export OMB_RUST_BIN="$binary" OMB_RUST_SSE_BIN="$binary" OMB_RUST_STARTUP_SSE_BIN="$binary"
export OMB_RUST_JOURNAL_BIN="$binary" OMB_RUST_BOT_API_BIN="$binary" OMB_RUST_TASK_CREATE_BIN="$binary"
export OMB_RUST_MESSAGE_PIN_BIN="$binary" OMB_RUST_ARCHIVE_BIN="$binary" OMB_RUST_LINK_BIN="$binary"
export OMB_RUST_BRANCH_BIN="$binary" OMB_RUST_EDIT_BIN="$binary"
tests=(verification/*.test.mjs)
for file in backend/rust/tests/differential/*.test.mjs; do
  [[ "$file" = "$data_test" ]] || tests+=("$file")
done
OMB_RUN_LEASE_EXPIRY=1 node --test --test-concurrency=3 "${tests[@]}"
