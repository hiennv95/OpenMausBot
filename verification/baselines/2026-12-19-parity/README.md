# Node parity fixes

Base: `2be111d3`, branch `codex/rust-node-parity-fixes`. Reference:
`verification/upstream.lock` (`0674580efe916bd6853dcaa52ec452f4b052f10b`).
Only isolated temporary workspaces and the pinned fake Claude CLI are used.
Dispatch remains opt-in. Release builds use `CARGO_BUILD_JOBS=4`, one at a time.

## Memory

Commands (run at repository root):

```sh
OMB_RUST_DISPATCH_BIN="$PWD/backend/rust/target/release/omb-backend" \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='Node-captured memory' \
  backend/rust/tests/differential/conversation-writes.test.mjs
CARGO_BUILD_JOBS=4 cargo test --manifest-path backend/rust/Cargo.toml \
  --lib engine::prompt::memory
```

`memory-red.log`: original backend fails before dispatch on Node-created memory.
`memory-green.log`: saved notes, topic metadata and retained Node capture pass.
`memory-expiry-red.log`: extended fixture exposes expired entries being included.
`memory-expiry-green.log`: expired entries and continuations are hidden, struck entries remain.
`memory-unit-green.log`: two unit tests pass.
`memory-mutant.{diff,log}`: computing but omitting the topic index is caught.
`memory-expiry-mutant.{diff,log}`: retaining expired entries is caught.

The first release build failed because Homebrew Rust could not find `rust-objcopy`.
The successful build uses a temporary PATH directory with a `rust-objcopy` symlink
to `/opt/homebrew/opt/llvm/bin/llvm-objcopy`; no repository/toolchain settings changed.

Not established by this fixture: non-ASCII topic collation or the complete
memory-write lifecycle. The bots-json byte fixture will retain Node's memory
capture when brought over for the format 2 task.
