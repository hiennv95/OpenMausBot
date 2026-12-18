#!/bin/bash
# Re-runs every check behind verification/bug-properties.md and keeps the raw logs beside this file.
# Needs pnpm on PATH (verification/with-upstream.mjs installs the pinned source with it).
set -u
cd "$(dirname "$0")/../.." || exit 1
logs=verification/bug-properties
summary=$logs/summary.log
: >"$summary"
export CARGO_PROFILE_RELEASE_STRIP=false
slot=${OMB_CARGO_SLOT:-}
run() {
  name=$1
  shift
  { echo "\$ $*"; $slot "$@"; echo "exit=$?"; } >"$logs/$name.log" 2>&1
  echo "$name $(tail -1 "$logs/$name.log") :: $*" | tee -a "$summary"
}
manifest=backend/rust/Cargo.toml
upstream="node verification/with-upstream.mjs"
run test-default $upstream cargo test --locked --no-fail-fast --manifest-path $manifest
run test-contract-fixture $upstream cargo test --locked --no-fail-fast --manifest-path $manifest --features contract-fixture
run clippy-default cargo clippy --locked --manifest-path $manifest --all-targets -- -D warnings
run clippy-contract-fixture cargo clippy --locked --manifest-path $manifest --all-targets --features contract-fixture -- -D warnings
run clippy-no-default-features cargo clippy --locked --manifest-path $manifest --all-targets --no-default-features -- -D warnings
run clippy-all-features cargo clippy --locked --manifest-path $manifest --all-targets --all-features -- -D warnings
run fmt cargo fmt --manifest-path $manifest --check
run deny cargo deny --offline --manifest-path $manifest check
run kills $upstream python3 $logs/kill.py
run build-release cargo build --locked --release --manifest-path $manifest
run build-release-contract-fixture cargo build --locked --release --manifest-path $manifest --features contract-fixture --target-dir backend/rust/target/contract-fixture
default_bin=${OMB_RUST_BIN:-$PWD/backend/rust/target/release/omb-backend}
contract_bin=${OMB_RUST_CONTRACT_BIN:-$PWD/backend/rust/target/contract-fixture/release/omb-backend}
echo "differential binaries: default=$default_bin dispatch=$default_bin contract-fixture=$contract_bin" | tee -a "$summary"
run differential env OMB_RUST_DISPATCH_BIN="$default_bin" $upstream node --test --test-concurrency=1 backend/rust/tests/differential/*.test.mjs
if [ -n "${OMB_BASE_BIN:-}" ]; then
  echo "differential-desktop-readiness-base binaries: default=$OMB_BASE_BIN" | tee -a "$summary"
  run differential-desktop-readiness-base env OMB_RUST_BIN="$OMB_BASE_BIN" $upstream node --test --test-concurrency=1 backend/rust/tests/differential/desktop-readiness.test.mjs
fi
for name in test-default test-contract-fixture; do
  awk -v n=$name '/^test result/ {p+=$4; f+=$6; i+=$8} END {print n": passed="p" failed="f" ignored="i}' "$logs/$name.log" | tee -a "$summary"
done
for name in differential differential-desktop-readiness-base; do
  [ -f "$logs/$name.log" ] && echo "$name: $(grep -E '^ℹ (tests|pass|fail|skipped)' "$logs/$name.log" | tr '\n' ' ')" | tee -a "$summary"
done
grep -E "KILLED|SURVIVED" "$logs/kills.log" | tee -a "$summary" >/dev/null
