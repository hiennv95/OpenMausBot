# Native CLI process-group cleanup

Candidate changes are in the working tree on `582358324725d9d7c5ed8d90b241ea91cfb52f53`. The integration tests use pinned OSS `0674580efe916bd6853dcaa52ec452f4b052f10b`, Node 26.13.0, pnpm 10.33.0 and disposable workspaces on macOS arm64.

| Release binary | SHA-256 |
| --- | --- |
| Default | `675071dac12f301d45fe495f6afd1ace9dcb24d56c2a4a98f7ca9e25edd341cc` |
| Contract fixture | `cfe839db283c303e69ac31d5573371fd9d6c863138623b370bc283c78f073e63` |

The process owner observes exit with `waitid(WNOWAIT)` and retains the child PID through group signaling. Output can drain while group cleanup runs. The macOS path accepts `EPERM` for an exited leader only if `proc_listpgrppids` identifies that unreaped leader as the sole member. On a permission or missing-group error during shutdown, cleanup waits for exit and retries with the same unreaped PID within the existing one-second bound. Genuine group failures are surfaced. The fixture demonstrates cleanup of a same-group descendant holding stdout. Recovery after backend `SIGKILL` and containment of descendants outside the group remain open. [waitid semantics](https://man7.org/linux/man-pages/man2/waitpid.2.html) · [XNU group signaling](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_sig.c#L1599-L1622) · [Apple group inventory API](https://github.com/apple-oss-distributions/xnu/blob/main/libsyscall/wrappers/libproc/libproc.c#L69-L78)

```sh
export npm_config_offline=true
export npm_config_store_dir=/Users/hiennv/Library/pnpm/store
CARGO_PROFILE_RELEASE_STRIP=none cargo build --locked --offline --release \
  --manifest-path backend/rust/Cargo.toml --bin omb-backend
CARGO_PROFILE_RELEASE_STRIP=none cargo build --locked --offline --release \
  --manifest-path backend/rust/Cargo.toml --features contract-fixture \
  --target-dir backend/rust/target/contract-fixture --bin omb-backend
node verification/with-upstream.mjs cargo test --locked --offline \
  --manifest-path backend/rust/Cargo.toml --features contract-fixture \
  --lib --bin omb-backend --test claude_invocation --test codex_catalog --test codex_login
node verification/with-upstream.mjs node --test \
  backend/rust/tests/differential/conversation-writes.test.mjs verification/codex-startup.test.mjs
OMB_TEST_CODEX_CLI=/opt/homebrew/bin/codex sandbox-exec \
  -p '(version 1)(allow default)(deny network-outbound)(allow network-outbound (remote ip "localhost:*"))(allow network-outbound (remote unix-socket))' \
  node --test verification/codex-login-startup.test.mjs
cargo clippy --manifest-path backend/rust/Cargo.toml --locked --offline \
  --all-targets --all-features -- -D warnings
```

A source copy in `/private/tmp/omb-probe-reap.UrwbRx` inserted `self.child.wait().await?` directly after the `waitid` observation. The focused Rust test failed with `ECHILD` when it checked that the leader remained waitable. The intermediate build before the Darwin correction also reproduced account startup and Claude failures on macOS when `killpg` returned `EPERM` for the sole zombie leader. [Premature-reap mutation](process-group-mutation.log) · [Intermediate failed account checks](process-group-darwin-before.log)

Final verification passed 20 HTTP cases, 385 Rust cases across five suites with four ignored, and both Codex startup cases with outbound connections denied. The normal-exit and contract builds took 44.53 s and 77 s. Strict Clippy took 3.86 s. The HTTP run took 92.34 s. The existing department stage-limit test took long enough for the library suite to report a 143 s run. These are suite and build timings. The predefined release benchmark workloads remain open. ADB returned an empty device list. [HTTP suite](process-group-http.log.gz) · [Rust suites](process-group-rust.log.gz) · [Codex accounts](process-group-codex-http.log)
