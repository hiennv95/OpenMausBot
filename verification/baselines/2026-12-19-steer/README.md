# Steer, tool activity, CPU and replay checks

Base a3948983. Reused completed implementation from
feature/rust-default-dispatch-c13235 (288ddf25 through 1d27ff55): bounded frame
reader, CPU watchdog renewal, large mandatory frames, skipped replay acknowledgement.
No real Claude, tokens or user data. All HTTP mutations use isolated fixtures.
Default release features, OMB_CLAUDE_DISPATCH=1; jobs capped at 4.

New failure: steer-200-red.log, missing Bash row and shifted ancestry.
Intermediate ordering failure: steer-order-red.log and tool-12m-order-red.log.
Node writes the text before tool blocks from the same assistant message.
Green: steer-200-green.log and tool-12m-green.log include activity rows in the
comparison. No assertions were weakened. unit-green.log: 19 runner tests pass,
including CPU watchdog, Stop, output bounds and replay acknowledgement.

Build target: /Volumes/CORSAIR/projects/openmuse/backend/rust/target/steer-parity.
Commands use Node 26 from /Volumes/CORSAIR/Cellar/node/26.13.0/bin, plus the
root's temporary rust-objcopy PATH shim for Homebrew Rust.

```sh
OMB_RUST_DISPATCH_BIN="$TARGET/release/omb-backend" OMB_BIG_BYTES=200 \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='steers a turn while a 12 MiB' \
  backend/rust/tests/differential/conversation-writes.test.mjs
OMB_RUST_DISPATCH_BIN="$TARGET/release/omb-backend" \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='tool result is 12 MiB|steers a turn while a 12 MiB' \
  backend/rust/tests/differential/conversation-writes.test.mjs
CARGO_TARGET_DIR="$TARGET" CARGO_BUILD_JOBS=4 node verification/with-upstream.mjs \
  cargo test --release --manifest-path backend/rust/Cargo.toml \
  --bin omb-backend claude_turn::tests
```

The skipped-replay helper test and original mutant evidence are reused from
6493cd96/1d27ff55 (reused-ack-mutant.*), and its passing test is rerun here.
Activity emission is independently mutated and caught by the 200-byte differential.
Remaining gaps: complete tool output patches, runtime tool events, Node's detail
preview/summary bounds, 

Full-runner replay: `replay-runner-green.log` uses fake CLI version 2.1.321
(the default 2.1.232 does not echo replay frames). A local stdout wrapper adds
6 MiB to replay content, so both initial and steer echoes exceed their allowance.
The fixture requires completion within 1800 ms of the finish gate, below the
runner's 2 s pending-steer grace, then reads the persisted terminal row after
backend shutdown. `replay-runner-mutant.diff` drops the runner acknowledgement
call; its debug binary times out in `replay-runner-mutant.log`. This uses a real
clock and has a 200 ms scheduling margin; it is not a paused-clock unit test.
The final three default-release differentials pass in final-differential-green.log.
