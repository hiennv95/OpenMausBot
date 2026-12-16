# Claude Stop settlement after backend restart

The fixture uses pinned OSS `0674580efe916bd6853dcaa52ec452f4b052f10b`, Node 26.13.0, pnpm 10.33.0 and disposable workspaces on macOS arm64. The candidate is the working tree on `582358324725d9d7c5ed8d90b241ea91cfb52f53`.

| Artifact | SHA-256 |
| --- | --- |
| Contract release before durable Stop | `a523a5be28ecb63ef007e50e9916f13847772511c3152fabfb497fd353db758c` |
| Contract release before the independent review fixes | `9419aaa3773e80d88a656311f11e289f6c4366daa08162cefc2326d829dcce5f` |
| Final contract release | `6167460d22da690c6a83cf2edef7ed05044b7d919f7610482cd961aa748bff3f` |
| Final default release | `12901659dbc9f71ee6001617a786e1bc77aa4873708c58b25450dff45e87f48e` |

The cancellation marker and its internal receipt commit together using the existing `command_receipts` table. A separate commit records that the direct turn runner exited. Settlement and receipt removal commit together. A matching retry after restart can complete that settlement if the same request still owns the active leaf and the reply is unfinished. If pinned Node advances the leaf after exit confirmation, Rust retires the stale receipt and preserves the transcript. With exit unconfirmed, retry returns `503` and fresh sends remain blocked even if the active branch moves. The fixture launches a scripted CLI and uses zero provider tokens. Recovery of the whole engine process tree after a crash remains open.

```sh
export npm_config_offline=true
export npm_config_store_dir=/Users/hiennv/Library/pnpm/store
CARGO_PROFILE_RELEASE_STRIP=none cargo build --locked --offline --release \
  --manifest-path backend/rust/Cargo.toml --bin omb-backend
CARGO_PROFILE_RELEASE_STRIP=none cargo build --locked --offline --release \
  --manifest-path backend/rust/Cargo.toml --features contract-fixture \
  --target-dir backend/rust/target/contract-fixture --bin omb-backend
OMB_RUST_CONTRACT_BIN=/private/tmp/omb-before-durable-stop \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='Claude Stop retries unfinished' \
  backend/rust/tests/differential/conversation-writes.test.mjs
OMB_RUST_CONTRACT_BIN=/private/tmp/omb-before-stop-terminal-guard \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='Claude Stop refuses recovery|Claude Stop preserves a reply already marked terminal' \
  backend/rust/tests/differential/conversation-writes.test.mjs
node verification/with-upstream.mjs bash -c '
  node --test backend/rust/tests/differential/conversation-writes.test.mjs &&
  cargo test --manifest-path backend/rust/Cargo.toml --locked --offline \
    --features contract-fixture --bin omb-backend
'
cargo clippy --locked --offline --all-targets --all-features \
  --manifest-path backend/rust/Cargo.toml -- -D warnings
cargo check --locked --offline --manifest-path backend/rust/Cargo.toml
node verification/with-upstream.mjs node --test verification/upstream.test.mjs
```

The pre-change restart test returned `200` while a fixture trigger still blocked digest insertion. The artifact before the independent review fixes also returned `200` after the active leaf moved with exit still unconfirmed, and attempted to resettle an already-terminal reply. [Pre-change failure](stop-recovery-before.log.gz) · [Review regression failures](stop-recovery-guards-before.log.gz)

The final HTTP run passed 19/19 in 60.36 s. The Rust fixture passed 275 tests with one ignored in 9.05 s. The optimized contract and default builds took 32.56 s and 23.50 s. Strict Clippy took 3.89 s. The inventory checks passed 9/9 in 1.09 s. Release performance and resource budgets need their predefined workloads. [Final HTTP and Rust fixture run](stop-recovery-verified.log.gz) · [Inventory checks](stop-recovery-inventory.log)
