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

The candidate is the worktree on top of `cd49d7ef`, against the same pinned upstream, Node 26.13.0, cargo 1.99.1 and scripted CLI. Provider usage was zero. `ask-auto-verdict-commands.log` lists every command of the final run with its exit code.

| Binary | SHA-256 |
| --- | --- |
| Contract release | `e54eacda1f79209395a1353ad7f0a4d0c47d17952c34fa7ecb587f66a36b15e3` |
| Default release | `9f69b9b89a8c2576042a7031f6cff155fb05ce66aff8d2eb4fac328762802398` |

Before showing a card the opt-in dispatch now takes pinned Node's Ask-mode decisions in Node's order: a sandbox widening and an outbound tool are held on a card with Node's `held` note; a saved command, a saved tool grant or a read of the bot's own files is allowed with a chip and an `auto-approved` decision; with the safety floor on, a never-list command is denied in place of that allow (`auto-denied`, with its rule) and an unreadable one goes to a card (`safety-floor`). Bash cards carry `commandAllowlist`, built-in MCP cards `allowKey`, and `rememberCommand` saves the rule to `command-allowlist.json` after the CLI takes the answer, or answers `403`.

`Claude Ask-mode auto verdicts match pinned Node` drives fifteen asks through both servers and compares events, cards, responses, CLI control responses, chips, activity, decision journal rows and saved rules. `Claude Ask-mode permission cards match pinned Node` now compares `commandAllowlist` too; only the folder and IDs are normalised. The floor unit test compares 1969 lines with pinned `floorReading` for macOS and Linux (`floor_corpus.mjs` regenerates the corpus byte for byte).

| Check | Result | Log |
| --- | --- | --- |
| Three Ask differentials | 3/3 passed | `ask-auto-verdict.log` |
| All differentials, `--test-concurrency=1` | 107/109 passed | `ask-auto-verdict-differentials.log.gz` |
| `cargo test --locked`, default / `contract-fixture` | 330 / 461 passed, 8 ignored in each | `ask-auto-verdict-unit.log.gz` |
| Clippy `-D warnings`: default, `--no-default-features`, `companion-direct`, `contract-fixture`, all features | clean | `ask-auto-verdict-clippy.log.gz` |
| `cargo fmt --check` | fails in `workspace_lease.rs` and `claude_dispatch/prepare.rs`, both untouched | `ask-auto-verdict-commands.log` |

The two differential failures are in `desktop-readiness.test.mjs` (snapshot surface answers `503` to a message post; the write-route allowlist lacks the message and push routes). A default release built from `e85d99c3`, before this work, fails the same two (`ask-auto-verdict-base-desktop-readiness.log`). They were not changed here.

Each mutant was one edit to the final code, built as a contract release and run against the three Ask differentials. All seventeen were killed (`ask-auto-verdict-mutants.log` has the exact edit, SHA-256 and first error; full output in the `-full.log.gz`). "Verdicts" is `Claude Ask-mode auto verdicts match pinned Node`; "stricter" is `Claude Ask-mode stays stricter than pinned Node where Node is wrong`.

| Mutant | Killed by | First failure |
| --- | --- | --- |
| Saved command never matches | verdicts | 90 s timeout, card instead of answer |
| Saved tool grant never matches | verdicts | 90 s timeout |
| Own-file reads never match | verdicts | 90 s timeout |
| Floor block ignored | verdicts | `floor` |
| Unreadable command not held | verdicts | missing frame |
| Outbound guard off | verdicts | `outbound` |
| Sandbox widening not held | verdicts | `sandbox` |
| `rememberCommand` not saved | verdicts | 90 s timeout |
| `rememberCommand` refusal removed | verdicts, stricter | `unsaved` |
| Suggestion keeps its destination | stricter | rule destination |
| `ya29.` pattern removed | stricter | token in card |
| `..` checked by spelling only | stricter, unit | approved instead of card |
| `words()` back to `str::trim` | verdicts, stricter, `a_reading_command_keeps_every_character_the_shell_reads` | approved instead of card |
| Summary trim takes U+0085 again | verdicts | `next-line` |
| `always` honoured on an explicit-approval card | verdicts | `sandbox-always` |
| `..name` counted as inside | verdicts, `a_name_beginning_with_two_dots_is_outside_as_node_reads_it` | approved instead of card |
| Home read from `HOME` only | `the_floor_knows_the_home_directory_without_the_variable` | no home |

## Review findings

Tests were added first and failed on the unchanged code (`ask-review-red.log`, `ask-review-red-differential.log`).

| Finding | Fix | Against pinned Node |
| --- | --- | --- |
| `words()` trimmed U+0085, approving a read of another file | trim space and tab only | parity for U+0085; stricter for U+00A0 |
| The card summary also trimmed U+0085 (`ask-review-red-summary.log`) | `js_trim` keeps it | parity |
| `always` returned session rules for a sandbox-widening card | ignored when the card offers no session grant | parity |
| `<root>/..name` counted as inside | Node's `..` prefix test | parity |
| With `HOME` unset the floor knew no home | `HOME`, else the password database | parity |

The last one cannot be reached through this dispatch today, because `prepare.rs` refuses to launch without `HOME`; its test is a unit test in a child process.

## Where Rust deliberately differs

Each asks more, or grants less, than pinned Node. The differential asserts Node's value first, then Rust's.

| Pinned Node | Rust | Upstream |
| --- | --- | --- |
| "Allow for this session" returns the CLI's rule suggestions unchanged, so `localSettings` writes a settings file | every suggestion goes back with destination `session` | fixed upstream after the pin: [#9564](https://github.com/milind-soni/OpenMausBot/pull/9564) |
| a Google `ya29.` access token is shown on the card and can be saved in `command-allowlist.json` | masked, not saveable | fixed upstream after the pin: [#9706](https://github.com/milind-soni/OpenMausBot/pull/9706) |
| own-file reads resolve `..` by spelling, so `cat link/../x` is approved while the shell reads outside | must stay inside by spelling and by following links | no issue or fix found |
| `command.trim()` drops Unicode space such as U+00A0, so `cat note.md<U+00A0>` is approved while the shell opens the name ending in it | only space and tab are trimmed | no issue or fix found |

| Deviation | Decision |
| --- | --- |
| [330bb2d4b](https://github.com/milind-soni/OpenMausBot/commit/330bb2d4b66bb43275ef39adef9e63adc9f96330) ([#9544](https://github.com/milind-soni/OpenMausBot/pull/9544)): "Allow for this session" adds a whole-tool rule for non-shell tools | upstream post-pin change 330bb2d4b not adopted; revisit on re-pin |

Also asking more, without a dedicated case: a tool grant for a server named in `config.json`, or for a generic tool name resolved from its summary, is not honoured, because its key hashes a launch description this dispatch does not build.

Normalised or loosened in the tests: per-side workspace roots and bot/thread IDs; runtime `eventId`, `createdAt`, `turnId`, `threadId`; message `id`, `at`, `parentId`, `turnId`, `requestMessageId`; decision `at`, `threadId`, `botId`; saved rule `id` and `botId`. The older permission-card test keeps its `cost` exception (Node `0`, Rust `null`, both asserted). Its `commandAllowlist` removal is gone; only `cwd` is normalised. No assertion was removed otherwise.

Upstream issues checked: [#9865](https://github.com/milind-soni/OpenMausBot/issues/9865) concerns skill proposal cards and their continuation, and [#9659](https://github.com/milind-soni/OpenMausBot/issues/9659) concerns routine results copying a card; neither path is ported. An auto-verdict here creates no card. Upstream changes after the pin that were not taken: [#9544](https://github.com/milind-soni/OpenMausBot/pull/9544) widens "Allow for this session" to a whole non-shell tool; pinned Node returns only the CLI's suggestions, so it has no shell-wide grant to deviate from, and `Claude Ask-mode stays stricter than pinned Node where Node is wrong` holds Bash with no suggestion to no rule (`ask-auto-verdict-mutant-shell-rule.log` adds one and fails); [#9527](https://github.com/milind-soni/OpenMausBot/pull/9527) lets a bot read its conversation's uploads without asking; [#9440](https://github.com/milind-soni/OpenMausBot/pull/9440), [#9830](https://github.com/milind-soni/OpenMausBot/pull/9830) and [#9832](https://github.com/milind-soni/OpenMausBot/pull/9832) change connected-app code and file-link approval in the app relay, which Rust lacks and must port with it.

Other differences: saved rules are read per request (Node loads them at startup); a stopped turn reports `cost: null` (Node `0`).

Still open in this path: routes to list or remove saved command rules, the `unattended` flag on decision rows, `AskUserQuestion` and `ask_user` question cards, several open asks, notifications and phone push, the undelivered-answer and refused-approval rows, Node's `full`, `auto` and `custom` modes (Rust dispatch requires Ask), and real-engine acceptance. A failed turn parents its error row on the request, leaving earlier cards and chips off the active branch; this predates the change.
