#!/bin/bash
# Every command behind state-invariants.md. Raw output goes to verification/logs/state-invariants/.
# Run from the repository root with OMB_VERIFY_UPSTREAM_SOURCE set and z3 on PATH.
# CARGO_SLOT, if set, is a wrapper each command runs under.
: "${OMB_VERIFY_UPSTREAM_SOURCE:?}"
export CARGO_PROFILE_RELEASE_STRIP=false
ROOT=$PWD
LOGS=$ROOT/verification/logs/state-invariants-2
mkdir -p "$LOGS"
: > "$LOGS/summary.log"

run() {
  local name=$1 dir=$2 command=$3
  (cd "$ROOT/$dir" && echo "\$ (cd $dir && $command)" && ${CARGO_SLOT:-} bash -c "$command") > "$LOGS/$name.log" 2>&1
  printf '%s exit=%s :: (cd %s && %s)\n' "$name" $? "$dir" "$command" | tee -a "$LOGS/summary.log"
}

R=backend/rust
run 01-test-default $R "cargo test --locked --no-fail-fast"
run 02-test-contract $R "cargo test --locked --features contract-fixture --no-fail-fast"
run 03-clippy-default $R "cargo clippy --locked --all-targets -- -D warnings"
run 04-clippy-contract $R "cargo clippy --locked --all-targets --features contract-fixture -- -D warnings"
run 05-fmt-check $R "cargo fmt --check"
run 06-lease-model-500 $R "OMB_MODEL_SEQUENCES=500 cargo test --locked --test lease_model"
run 07-turn-queue-model-3000 $R "OMB_MODEL_SEQUENCES=3000 cargo test --locked --features contract-fixture --bin omb-backend model_tests"
run 08-smt-conformance $R "cargo test --locked --features contract-fixture --no-fail-fast smt -- --include-ignored"
run 09-smt-theorems verification/formal/smt 'for m in lease_claim lease_delegation settlement; do echo "== $m"; cat $m.smt2 ${m}_theorems.smt2 | z3 -in; done'
run 10-build-release $R "cargo build --release --locked"
run 11-build-contract $R "cargo build --release --locked --features contract-fixture --target-dir target/contract-fixture"
run 12-differential-sequences-30 $R "OMB_MODEL_SEQUENCES=30 node --test --test-timeout=900000 --test-force-exit --test-concurrency=1 tests/differential/state-sequences.test.mjs"
run 13-differential-other $R "node --test --test-timeout=900000 --test-force-exit --test-concurrency=1 \$(ls tests/differential/*.test.mjs | grep -v state-sequences)"
run 14-mutations . "python3 verification/state-mutations.py"
echo DONE >> "$LOGS/summary.log"
