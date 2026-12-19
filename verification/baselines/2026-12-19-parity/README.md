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

## Format 2 fields and bytes

Reused `3ed1867c`'s order-preserving serialization, `shift_remove`, unread
aggregation and boxed read grant. The byte test is imported with its memory
folder deletion removed and its send TODO promoted to a required pass.

```sh
OMB_RUST_DISPATCH_BIN="$PWD/backend/rust/target/release/omb-backend" \
  node verification/with-upstream.mjs node --test \
  backend/rust/tests/differential/bots-json-bytes.test.mjs
CARGO_BUILD_JOBS=4 cargo test --manifest-path backend/rust/Cargo.toml \
  --lib inline_turn_records_usage
```

`format2-red.log` records the original serialized mismatch. `format2-green.log`
records the six default-release byte comparisons. `format2-unit-green.log`
pins the send field order, totals across two turns, context retention and
clearing a stale measured model. `format2-mutant-{order,usage,context,asked-position}`
contains behaviour-changing patches and failures. Invocation and prompt goldens
also pass (`format2-compile.log`).

## Lint

Reused the source fix from `5d6e9d6a`: the second response is named `again`,
not a thenable object member, and the unused `rustDataDir` variable is removed.

```sh
pnpm exec oxlint --deny-warnings \
  backend/rust/tests/differential/conversation-writes.test.mjs \
  verification/engine-invocation.mjs
```

`lint-red.log` has the four original warnings. `lint-green.log` exits zero.
`lint-mutant-thenable` and `lint-mutant-unused` contain patches and rejected
lint runs reintroducing each problem. No lint rule or assertion is disabled.

## Phone Stop label

`phone-stop-native2.log` proves the default-release Rust native paired-phone
transport and pinned Node Companion send the same full Stop message object,
live and on refresh. Each also matches its desktop event. Cancellation and
turn ownership are asserted. The backend already matches; no production wire
change is justified by this fixture. Android 3.0.2 visual rendering is still open.

```sh
OMB_RUST_DISPATCH_BIN="$PWD/backend/rust/target/release/omb-backend" \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='phone receives Node' \
  backend/rust/tests/differential/conversation-writes.test.mjs
```

`phone-stop-mutant.diff` changes the server's visible Stop label; its debug
binary is rejected by the same differential (`phone-stop-mutant.log`).
The earlier `phone-stop-probe*`/`phone-stop-native*` failures are fixture setup:
legacy Companion-header sends are refused on Rust, and native Companion needs
its existing host key seeded. The final test uses Node's pairing helper and
Rust's actual native encrypted transport with a disposable seeded key.

The full repository lint command also passes (`lint-repository-green.log`).
