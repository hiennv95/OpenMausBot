# Rollback from the default Rust release to published Node 0.1.213, 22 December 2026

Task R3. A person on Node 0.1.213 moves to the default release Rust binary (`backend/rust/target/release/omb-backend`, built from `eb55db16` with `--release --locked`, SHA-256 prefix `959c0c88`) and goes back. Each run uses its own temporary folder, Node 0.1.213 unpacked from the archive pinned in `verification/packaged-switchback.mjs` (SHA-256 `717b354f…3d9a`, verified, no install scripts, nothing downloaded), `OMB_CLAUDE_DISPATCH=1`, the repository's fake Claude CLI and `OMB_VERIFY_LOOPBACK_ONLY=1`.

The archive ships no `node_modules`. The test links the pinned source's already-installed `node_modules` (same `@anthropic-ai/claude-agent-sdk` 0.3.321 as the archive's `package.json`) beside the unpacked server, because Node needs the SDK to run a fake-CLI turn.

## Formats

Node 0.1.213 writes format 2 itself (`DATA_FORMAT = { writes: 2, reads: 3 }`). No release writes format 3 yet, so the format 3 run takes the folder Node just wrote and flips it with the pinned source's `handFlip` (`backend/rust/tests/fixtures/flip-folder.mjs`, which also writes the empty `groups.json` a flipped folder has and Node's own folder lacks). Node 0.1.213 then reopens that format 3 folder as well.

## Sequence

1. Node 0.1.213 creates a bot and writes: model selection and Ask mode, a setting, a message and its edit (two branches), title, pin and message pin, a pending approval card, a turn cut by shutdown with one message queued behind it, a note in the bot's folder, a paired device, task and message send ids. A second server for the same folder is refused while Node holds it.
2. Node stops (SIGTERM mid-turn, exit 0). Fields no release writes are added to a bot, two threads, a message and `config.json`.
3. Rust opens, replays every send id and task creation, writes (task, message, rename, pin), is cut mid-turn by SIGTERM, and refuses Node on the same folder.
4. Node 0.1.213 opens, replays every id, writes.
5. Rust opens again, replays every id, writes.

After each stop the folder is compared with the stop before: marker, every file and its mode, `config.json`, bots and thread rows, every `messages.db` row, receipts, queued messages, paired sessions, bot notes. Nothing may disappear, change, or lose a field the writer did not know, except edits the step made. Differences are listed in the test, not allowed silently.

## Result

[rollback-green.log](rollback-green.log): 4 pass, 0 fail (`node --test` with `--test-name-pattern="(hand format|outside Ask)"`). The two round-trip tests also passed 16 of 16 runs on a warm binary. Two runs on a freshly built binary failed on the order of the two rows in the cut thread; that comparison was then made order-independent (see below) and a cold-binary copy passed.
[rollback-red.log](rollback-red.log): 2 fail, 0 pass (the defect below).
[contract-fixture-switchback.log](contract-fixture-switchback.log): the earlier contract-fixture test still passes against the same archive.

No data loss was found. On both formats, after Rust and after Node: the data-format marker is byte-equal (`format` 2, or 3 written by `fixture`); no layout upgrade (format 2 gets no `registry.db`; format 3 stays `layout = rows`); no unknown field dropped from `config.json`, `bots.json`, thread rows or message rows; command receipts and every send id are stored once and replay the original message (task creation replays return the original task, status 200); the queued message ends in the transcript once; pins, titles, pinned message, model selection, Ask mode, branches, the bot's note and the paired device's token keep working; `sessions.json`, `config.json` and `hook-tokens/*` stay owner-only; Rust leaves `config.json` byte-identical.

One backend at a time: Node refuses to start while Rust holds the folder (`DataDirLeaseError`) and Rust refuses while Node holds it (`workspace lease owner is still active`); the holder keeps answering `/api/health`.

## Defect, found red and then fixed

Fixed after this run: when a turn on the thread is answered or stopped, Rust ends Node's record of the cut turn the way Node ends one that newer work overtook (`workspace/history/coordinator_record.rs`). A turn that failed or was cut leaves the record for Node, and so does a record that handed out work to other bots. [rollback-fixed.log](rollback-fixed.log): 6 pass, 0 fail. The round trip no longer waits for a second answer and checks that the thread stays as Rust left it. The text below describes the state before the fix.

**R3-1. After Rust answers a turn Node had cut, Node answers it again.** `Published Node 0.1.213 does not answer a request again after Rust finished it` fails on formats 2 and 3. Node's shutdown leaves its coordinator record in `runtime.db` as `running`; Rust answers the cut turn and its queued message once and never closes that record (the log prints `[{"status":"running","finished_at":null}]` after Rust has answered). When Node reopens it resumes the record and runs the turn again, so the same user message gets a second bot reply and its `requestPending` flips back to `true`. No row or receipt is duplicated or lost, but the engine runs a second time. Fixing it means Rust settling Node's `assignments` row, which is in `backend/rust/src/workspace/claude_dispatch/*`, out of scope here. Deviation registry row "Node resumes a turn cut by a restart; Rust does not" covers the other direction.

The round-trip test waits for that second run and states it (the comment "Known open risk"), so it stays green until someone fixes it; the red test then goes green and the comment should go.

## Real differences, asserted

- **Node-cut turn, Rust opens.** The pending approval card is settled as denied and dismissed, the user message stays `requestPending: true`, and Rust does not resume the turn. Node, restarted on a copy of the same folder, settles the card the same way and then answers the turn; it also adds a restart notice row to the cut thread. For the cut turn with a queued message Rust answers both messages with one reply; which of the two rows lands first, and an extra partial reply block, depends on engine speed (seen on a cold binary), so the test removes partial reply blocks before comparing. This is the registered "Node resumes a turn cut by a restart; Rust does not".
- **Rust-cut turn, Node opens.** Rust settled it with a failed digest; Node does not resume it; the user message stays `requestPending: true`. Same registered row.
- **Bot outside Ask** (Node's default `full`). Rust shows "Could not start Claude." for the cut turn and for each new send, answers none, and loses none of them (queued message moved into the transcript, once). Node answers all of it with one reply after switching back. This is the registered "Ask-required approval vs Node `full` default" (undecided). Test: `Rust cannot start a bot outside Ask …`.
- `providers/engine-models/claudeApi.json` and `grokBuild.json` flip between mode 644 (Node) and 600 (Rust) at each switch. Contents are not secret; the test lists the pattern as permitted.
- Format 3: Rust bumps `threadsIn.generation` in `bots.json`; permitted.
- A flipped folder without `groups.json` is unreadable to Rust (`cannot read registry`). Node's own folder has no `groups.json`, so a real flip must write one.

## Tests broken on purpose

Both were temporary edits to `backend/rust/src/registry/write.rs`, rebuilt, run, then reverted (`git diff` is empty for `backend/rust/src`; rebuilt binary has the same SHA-256 as before).

- [mutant-drop-unknown-field](mutant-drop-unknown-field.log), [diff](mutant-drop-unknown-field.diff): thread edits drop fields starting `future`. Both formats fail with `…futureThread: dropped`.
- [mutant-change-receipt](mutant-change-receipt.log), [diff](mutant-change-receipt.diff): the task-creation receipt key is derived from an extra input. Both formats fail with `rust created Needs approval again` (201 !== 200).

## Not covered

The Electron package and updater, Linux, any real provider or engine CLI, `approvalMode` other than Ask on the Rust side beyond the visible refusal, the Companion fleet (`OMB_COMPANION_DIR`) beyond the paired browser sessions in `sessions.json`, rooms and groups, routines, the community catalog, SIGKILL (hard crash) at each step, a rehearsal on a person's real folder copy, and upgrade from older Node releases. The evidence comes from one Mac (arm64, macOS 27.2.1, Node 26.13.0).
