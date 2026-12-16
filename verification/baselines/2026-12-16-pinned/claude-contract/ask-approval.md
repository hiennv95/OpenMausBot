# Claude Ask-mode permission cards

The candidate is the uncommitted working tree on `d67133d5`. The comparison uses pinned OSS `0674580efe916bd6853dcaa52ec452f4b052f10b` prepared by `verification/with-upstream.mjs`, Node 26.13.0, disposable workspaces on macOS arm64, loopback, and the pinned scripted Claude CLI. Provider usage was zero.

| Binary | SHA-256 |
| --- | --- |
| Contract release | `ecdc4b9b23635cfdc3a115410fa7831a6d9682b46539344c9dd0416fb2662dc9` |
| Default release | `a8604c8f8b805de071015337cf0cf7c96c177ff71b557f2a199cc638940d1228` |
| Mutant: always-allow drops `updatedPermissions` | `9850d3ed08b362e10ee0f0e4f74565009c365f72181f7cacce60b8a4a390d18f` |
| Mutant: respond skips desktop authorization | `4b5999c9759cdd633978acc33e49d6d905f028e1fd1e3e9ef09ca5dcab855406` |

Release builds used `CARGO_PROFILE_RELEASE_STRIP=false` because the Homebrew Rust 1.99.1 `rust-objcopy` link points to a missing LLVM.

The opt-in Claude dispatch (`OMB_CONTRACT_CLAUDE_DISPATCH=1`) now answers `can_use_tool` with a permission card instead of failing the turn. The differential `Claude Ask-mode permission cards match pinned Node` drives one allow with `always`, one deny and one card closed by Stop through the fake CLI ask socket. It compares the stored card, `request.opened` and `request.resolved`, bot and task activity while waiting and after, an unauthenticated respond (`403`), the respond outcome, the control response sent to the CLI, the settled card patch, the Stop card, the late respond (`unavailable`) and the decision log.

| Check | Result | Log |
| --- | --- | --- |
| Approval differential | 1/1 passed | `ask-approval.log` |
| Mutant: `updatedPermissions` dropped | failed as expected | `ask-approval-mutant-permissions.log` |
| Mutant: authorization skipped | failed as expected (`200` instead of `403`) | `ask-approval-mutant-auth.log` |
| `conversation-writes` differentials | 21/21 passed | `ask-approval-conversation-writes.log.gz` |
| Fixture phone approval differential | 1/1 passed | `ask-approval-fixture-phone.log` |
| `cargo test`, default and `contract-fixture` | all passed | `ask-approval-unit.log.gz` |
| Clippy, the four CI feature sets, `-D warnings` | clean | not logged |

The 21-test run preceded the unauthenticated respond check, which the approval run includes.

Differences the test pins explicitly:

- Node adds `commandAllowlist` to a Bash card. Rust does not offer a saved command grant yet.
- A stopped turn reports `cost: 0` in Node and `cost: null` in Rust.

Open in this path compared with Node: saved command and tool grants, own-file reads, safety floor and outbound guard in Ask mode (Rust asks instead), `AskUserQuestion` and `ask_user` question cards (Rust denies with Node's fallback text), several asks open at once, notifications and phone push, the undelivered-answer row, Node's `full` default approval mode (Rust dispatch requires Ask), and real-engine acceptance.

```sh
export OMB_VERIFY_UPSTREAM_SOURCE=<prepared pinned checkout>
CARGO_PROFILE_RELEASE_STRIP=false cargo build --locked --release \
  --manifest-path backend/rust/Cargo.toml --features contract-fixture \
  --target-dir backend/rust/target/contract-fixture
node --test --test-name-pattern='Ask-mode permission cards' \
  backend/rust/tests/differential/conversation-writes.test.mjs
OMB_RUST_CONTRACT_BIN=<mutant> node --test --test-name-pattern='Ask-mode permission cards' \
  backend/rust/tests/differential/conversation-writes.test.mjs
node --test --test-concurrency=1 backend/rust/tests/differential/conversation-writes.test.mjs
```
