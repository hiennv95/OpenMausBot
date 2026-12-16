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

The differences and open items of this first change are superseded by the next section.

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

## Ask-mode auto-verdicts

The candidate is the working tree on `e85d99c3`, against the same pinned upstream, Node 26.13.0 and scripted CLI. Provider usage was zero.

| Binary | SHA-256 |
| --- | --- |
| Contract release | `ba63b27ea667a1c60bd51ee2824c5befe3091192ae89629b640327fe29377ec2` |
| Default release | `2728b81959926fd46ce231d8f906ef486c3957860ffb124b9d8888a916ddb569` |

Before showing a card the opt-in dispatch now takes pinned Node's Ask-mode decisions in Node's order: a sandbox widening and an outbound tool are held on a card with Node's `held` note; a saved command, a saved tool grant or a read of the bot's own files is allowed with a chip and an `auto-approved` decision; with the safety floor on, a never-list command is denied in place of that allow (`auto-denied`, with its rule) and an unreadable one goes to a card (`safety-floor`). Bash cards carry `commandAllowlist`, built-in MCP cards `allowKey`, and `rememberCommand` saves the rule to `command-allowlist.json` after the CLI takes the answer, or answers `403`.

`Claude Ask-mode auto verdicts match pinned Node` drives fifteen asks through both servers and compares events, cards, responses, CLI control responses, chips, activity, decision journal rows and saved rules. `Claude Ask-mode permission cards match pinned Node` now compares `commandAllowlist` too; only the folder and IDs are normalised. The floor unit test compares 1969 lines with pinned `floorReading` for macOS and Linux (`floor_corpus.mjs` regenerates the corpus byte for byte).

| Check | Result | Log |
| --- | --- | --- |
| Both Ask differentials | 2/2 passed | `ask-auto-verdict.log` |
| `conversation-writes` differentials | 22/22 passed | `ask-auto-verdict-conversation-writes.log.gz` |
| `cargo test`, default / `contract-fixture` | 330 / 457 passed | `ask-auto-verdict-unit.log.gz` |
| Clippy, the five CI feature sets, `-D warnings` | clean | not logged |

Each mutant was one edit to a contract release build, run against both Ask differentials. All ten made the auto-verdict test fail. They predate the last change, which only tightens own-file path resolution and has its own unit case.

| Mutant | Failed at | SHA-256 |
| --- | --- | --- |
| Saved command never matches | 90 s timeout, card instead of answer | `6061944c42e462d62b7e1fa5a84e3f5e076016a27a80f5d1926d0f43f8648ae6` |
| Saved tool grant never matches | 90 s timeout | `229b9eb278bd8eabd999919d1e46449322bf0a29c4fcf4ce679395ac30054108` |
| Own-file reads never match | 90 s timeout | `71155fc4ac6c664a26485dfbcf64f40049f5c5f12c7126d7b8d46289bfa15b9d` |
| Floor block ignored | `floor` | `e1a4185938cd07ee7763552101420c4562a84b5d9c6c57f50cbba2b6cb57cd01` |
| Unreadable command not held | missing card frame | `ded1ce773368e4079a66035cd0a724d7571082b46b56422a240276528131c0c5` |
| Outbound guard off | `outbound` | `e4afd258124be310c2fe22f5168363b8cf718770b42566587baacef6402745d5` |
| Sandbox widening not held | missing card frame | `0eb857a6eaf28be1cf1e6371227d465fa74b5f4c98c16eb92ae175d0a0422572` |
| `rememberCommand` not saved | 90 s timeout | `f60a4f829de242f2d0d9f5ea3a26f5680798617ccd2c131e06685a43237aaf9e` |
| `rememberCommand` refusal removed | `unsaved` | `fea2eabdf5e6c7b99965e6053fec4cecf302152d504fb1b2ee88cd1fb8bbea81` |

Where Rust differs from Node, each time by asking more:

- A tool grant for a server named in `config.json`, or for a generic tool name resolved from its summary, is not honoured. Its key hashes a launch description this dispatch does not build.
- An own-file read must stay inside the bot's folders both with `..` resolved by spelling (Node) and by following links. Pinned Node checks only the first, so `cat link/../x` can be approved there while the shell reads outside; worth reporting upstream.

Other differences: saved rules are read per request (Node loads them at startup); a stopped turn reports `cost: null` (Node `0`).

Still open in this path: routes to list or remove saved command rules, the `unattended` flag on decision rows, `AskUserQuestion` and `ask_user` question cards, several open asks, notifications and phone push, the undelivered-answer and refused-approval rows, Node's `full`, `auto` and `custom` modes (Rust dispatch requires Ask), and real-engine acceptance. A failed turn parents its error row on the request, leaving earlier cards and chips off the active branch; this predates the change.
