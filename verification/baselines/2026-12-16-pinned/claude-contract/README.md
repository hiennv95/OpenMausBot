# Claude contract verification, December 16, 2026

The candidate is the working-tree patch on `582358324725d9d7c5ed8d90b241ea91cfb52f53`. The comparison uses a fresh standalone OSS archive of `0674580efe916bd6853dcaa52ec452f4b052f10b` prepared by `verification/with-upstream.mjs` with Node 26.13.0 and pnpm 10.33.0. Tests use disposable workspaces on macOS arm64, loopback, and the pinned scripted Claude CLI. Provider usage was zero.

| Binary | SHA-256 |
| --- | --- |
| Before, contract release | `b13ea45952c18be868e2003793de99f251506a6f926c37e66ecf7a180ee99550` |
| Patched contract release | `a523a5be28ecb63ef007e50e9916f13847772511c3152fabfb497fd353db758c` |
| Patched default release | `06e5e0ad4dbedfd5e79bcdc6ce0826aa4ff6fd91093dd110252de80303b0cce3` |

```sh
export npm_config_offline=true
export npm_config_store_dir=/Users/hiennv/Library/pnpm/store
CARGO_PROFILE_RELEASE_STRIP=none cargo build --locked --offline --release \
  --manifest-path backend/rust/Cargo.toml --bin omb-backend
CARGO_PROFILE_RELEASE_STRIP=none cargo build --locked --offline --release \
  --manifest-path backend/rust/Cargo.toml --features contract-fixture \
  --target-dir backend/rust/target/contract-fixture --bin omb-backend
OMB_RUST_CONTRACT_BIN=/private/tmp/omb-contract-582358324 \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='desktop HTTP dispatches and resumes plain Claude|Claude Stop persists cancellation|Claude discovery allows another thread' \
  backend/rust/tests/differential/conversation-writes.test.mjs
node verification/with-upstream.mjs node --test \
  backend/rust/tests/differential/conversation-writes.test.mjs
node verification/with-upstream.mjs cargo test --locked --offline \
  --manifest-path backend/rust/Cargo.toml --features contract-fixture --bin omb-backend
cargo clippy --locked --offline --manifest-path backend/rust/Cargo.toml \
  --all-targets --all-features -- -D warnings
```

The pre-change artifact failed four cases covering missing streaming IDs, failed Stop settlement and overlapping launch. The full HTTP suite passed 15/15 in 43.23 s after both release binaries were rebuilt. An earlier mixed-artifact run passed 14/15 and the older default binary returned `405` on desktop selection. Patched unit tests passed 275 with one ignored in 7.06 s. Fixture and default optimized builds took 21.67 s and 25.74 s respectively. Strict Clippy took 10.97 s. The latency and memory release gates still need their predefined workloads. [Before](before.log.gz) · [HTTP suite](http.log.gz) · [Encrypted wire and default release smoke](release-wire.log) · [Rust fixture tests](unit.log.gz)

The standalone Android device check returned an empty ADB device list. The encrypted test uses the pinned protocol client and holds the scripted engine open while checking the pending request. Physical rendering of partial text, Stop during physical streaming, real-engine execution, restart settlement recovery, and the remaining release qualifications are still open.
