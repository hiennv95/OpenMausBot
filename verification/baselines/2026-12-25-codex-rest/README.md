# Codex chat, the rest (slices 1 to 7 of task A2)

Status: **đã viết, chưa so với Node** (owner's rule of 25/12: comparisons run in the final pass). No item is ticked.

One run of 32 cases happened before that rule, on a release binary of slices 1 to 3: 10 matched (signed-out and several
errors), 22 did not (the picture cases and "error that arrives after the person's Stop"). Both causes were fixed afterwards
and **not rerun**: the rig's data folder now carries "openmausbot" in its name as Node's does (the attachment path is part
of the message, and Node picks the docs skill from those words), and a stopped turn now keeps Codex's own stop reason.

## Slice 1: signed-out
- Node (probed on the fake `logged-out` mode): the failed turn's `turn.completed` carries `unsent: true`; a `notice:` row
  (`setup: true`, "Codex is signed out on this computer. Sign in again in Settings → AI to keep using it. Until then <bots on the
  engine> can't run: it has/they have no backup.") sits between the error row and the digest; it is written once per
  bot and engine for 30 days (`limit-notices.json`) and again at most every 24 hours across bots; a second send runs the driver
  again and writes no second notice.
- Rust: `codex_notice.rs` (text, `signedOutStop` words, the stretch memory in `limit-notices.json` under the lease, same keys as
  Node), `unsent` carried through the turn's reason facts, the notice inserted by `fail_running_bot_turn` before the digest.
- Tests: `codex-chat.test.mjs` "signed-out", "signed-out twice in one stretch", "signed-out with a second bot on the same engine"
  (the `todo` is gone). Not run.
- Not ported: carrying the conversation on with a chosen backup, the auto-resend once signed in again (`sign-in-resume`),
  the desktop notification, `limit-takeover-holds.json`. A bot or engine with a backup chosen gets no notice at all (Node would
  move the conversation); the usage-limit stretch memory is not written either.

## Slice 2: pictures
- Node (probed): a standalone `<attached-image>` tag naming a store file becomes native input and the tag is rewritten to
  `<attached-file path=…>`; a gone file or a file over 10 MB stays words; more than 10 pictures answers 413 "Send no more than
  10 images at a time", more than 40 MB total 413 "Attached images exceed 40 MB total", nothing stored.
- Rust: `codex_images.rs` (a line scanner for the tags, not a Markdown parser: tag alone on its line, after words in a paragraph,
  or opening a block that ends at a blank line; code fences hold none), used by `prepare.rs` for Codex turns and by a 413
  check in `fixture_turn.rs` `send` that applies to every engine, as in Node.
- Tests: "image attachment" and nine variants (two, after words, words on the next line, code fence, file gone, over one
  picture, not a store file, eleven, over forty MB). Not run.
- Not ported: replayed earlier pictures on a cold start (`extractReplayImages`), video clips and frames, pictures in a steer or
  queued follow-up (`blockedBy images`).

## Slice 3: several errors
- Node (probed with a stdio proxy in front of the fake): one `error:` row per `runtime.error`, written as it arrives, even
  when the turn then completes; a failed turn with the fake's own error plus two more writes four rows; an error after the
  person's Stop is quiet.
- Rust: each `runtime.error` writes its row at once (`failure_tool`, no turn id); the settle writes only the notice and digest
  (`facts.written`); after the Stop signal the error is only a frame. The new fake mode is `codex-fake-errors.mjs`
  (`FAKE_CODEX_ERRORS_BEFORE_COMPLETED`), because the fake belongs to the pinned source.
- Tests: "turn that completes after two errors", "failed turn with two errors more", "error that arrives after the person's
  Stop". Not run.
- Not covered: Node's quiet end also for an error whose words classify as "stopped" without a Stop press.

## Slice 4: model of one conversation
- Rust: `writable/model_pick.rs` serves `modelSelection` (with `requireAvailableModel`) on
  `PATCH /api/bots/:id/tasks/:thread` as Node's `switchTaskModel` without a default change: the thread keeps its own pick or
  follows the bot, `newThreadModel` follows it, 409 while the thread works or an approval change waits. Claude and Codex alike.
- Answers 501 with nothing written: a paired phone, any other setting in the same body (`updateBotDefault`,
  `resetApprovalToAsk`, title...), a bot or thread not at Ask, a model `variant`.
- Not ported: `PATCH /api/bots/:id/model` (it rewrites the approval fields of every thread), the notice Node adds on a Cloud.
- Hand-over between Claude and Codex relies on the existing replay rules; nothing was added for it.
- Tests: "model changed for one conversation", "model changed and changed back to the bot's", six "model change ..." refusals,
  "Claude, then Codex, then Claude again in one conversation" (compares rows, events, fake Codex calls, Claude prompts).
  The seeded Claude cursor with a null task folder stays as the chat README says: not compared.

## Slice 5: deltas merged (the rest: see the second round)
- Rust joins a reply's deltas of one stream arriving within 50 ms, as Node's event bus does (Codex turns only).
## Slice 6: Stop before the app-server answers
Measured on both servers (fake with a 60 s start delay, Stop after `initialize` reached the fake): the conversation settles
5 ms after the press on Node and 40 ms on Rust (debug binary of the chat branch); shutting the server down took 34 ms and 11 ms.
The 20 s in the earlier README did not reproduce; the rows were already equal. No change made.

## Slice 7: see the second round

## Files touched outside the new code, first round
- `workspace/claude_dispatch.rs`: mod lines, `picture_refusal`, `unsent` and the stop reason on the failed or stopped event,
  notice row published, failure row optional.
- `claude_dispatch/prepare.rs`: Check accessors, picture extraction for Codex.
- `workspace/history.rs`: `fail_running_bot_turn` returns an optional failure row and a notice row; `failure_tool` visible to
  the workspace.
- `workspace/fixture_turn.rs`: the 413 check in `send`.
- `workspace/writable.rs` (mod line), `writable/thread_metadata.rs` (hand a `modelSelection` body to `model_pick`),
  `workspace/projection/startup.rs` (`reproject_bot` visibility), `bot_profile.rs` and `bot_profile/arrive.rs` (visibility of
  `offered` and the effort list), `registry.rs`, `registry/write.rs`, `registry/write/bots.rs` (exports),
  `registry/write/bots/fields.rs` (`pick_bot_thread_model` and its test).

## What ran, first round
- `cargo fmt --check` and `cargo check --all-features --all-targets`: clean.
- Unit tests, `--all-features`: `codex_notice`, `codex_images`, `workspace::history` 67 passed, 1 ignored (before slice 4);
  `registry::write::bots` 30 passed, 1 ignored (through `with-upstream`); `merge_tests` 1 passed.
- Not run: Clippy for the final code, release build, test-without-node, every differential after the run named above.

# Second round

Status: **đã viết, chưa so với Node**. No differential test in this section has run; `codex-chat.test.mjs` only passed
`node --check`. Where a line above says one of these was not ported, this section replaces it.

## A. Warm app-server
- `codex/warm.rs`: the process is kept for the conversation's next turn only when the CLI's identity, `config.toml`,
  arguments, environment, folder, the thread's model/approval/config and the login stamp all match; else a new one starts.
  Idle end and a cap; drain and Stop-bot close kept processes.
- Differences: the login stamp is `auth.json`'s (Rust restarts after a token refresh where Node keeps a ChatGPT account);
  Node's shortening under memory pressure, the 30 s unwatched end and its "watched" order are not ported; task deletion
  and a provider settings change do not close at once (the next turn's contract does).

## B. Compaction and the live step tail
- `codex/compact.rs`, `claude_dispatch/compact.rs`: `POST /api/bots/:id/compact` through a kept process only, and Codex's
  own compaction writes its row. `claude_dispatch/codex_live.rs`: the masked two-line tail.
- 501 where Node would write a summary record instead (Claude, no kept process, `context.compactAt`, a changed setting,
  another model, a paired phone), and where Node answers 409 (busy) or 202 with nothing to do. A compaction that fails
  after 202 leaves a log line only. No usage row. Node's socket and CPU reading of a quiet command is not ported.

## C. Pictures
- Earlier pictures are sent again on a rebuilt turn; a picture sent mid-turn is queued with `blockedBy: "images"`.
- Differences: a drained queue applies the 10-picture and 40 MB limits to the joined text (Node: per message); the queue
  row does not store `blockedBy`; video clips and frames are not ported.

## D. A bot's model
- `PATCH /api/bots/:id/model`, `updateBotDefault`, `resetApprovalToAsk`, and Node's words for a bad `variant`.
- Nothing raises a level. 501 with nothing written: a paired phone, another setting in the same body, a bot or thread
  above Ask without the reset, any Custom thread on the bot route, a new default while a thread lacks its own stored
  level, a bot busy in a room.

## E. Model lists
- `provider_startup/codex_lists.rs`: a ChatGPT plan's list from `https://api.openai.com/v1/models` (constant; no setting
  or variable changes it) with a token that still holds; each native instance's own list from its CLI.
- A token that needs renewing is not renewed (the saved list stays; Node would renew, and shows none if that fails). A
  signed-out plan keeps its saved list (Node: none). A native instance whose Codex home names a model, provider or
  catalogue, or whose saved list holds custom rows, is left to Node. Models served on this computer are not asked for, so
  a native list is saved unconfirmed (`checkedAt` 0). Lists are read at start only. Plan turns stay refused.
- The plan request is covered by unit tests against a loopback server only: pinned Node cannot be pointed at one.

## F. Backup takeover: not done
- A bot with a backup that could take over stays on its engine; nothing is switched, resent or held, and no notice is
  written. Moving it needs, together: limit detection and the limit clock, `limit-takeover-holds.json`,
  `limit-failovers.json` with the return to the first engine, engine readiness and the capability check, the resend, and
  for Claude a sign-out detection. A move without the return would leave a conversation on another provider for good.
- Added: the signed-out notice is now written when no chosen backup can take over (same engine, removed or switched off).

## Files touched outside the new code, second round
- `codex.rs`, `codex/{core,core/events,mcp,run}.rs`; `workspace/claude_dispatch.rs` and its `codex_images`, `codex_notice`,
  `codex_turn`, `prepare`, `steer`; `writable/model_pick.rs`; `workspace/provider_startup.rs` (mod line, one call).
- Shared: `bot_link/dial.rs` (`get`), `workspace/writable.rs` (route), `registry.rs`, `registry/write.rs`,
  `registry/write/bots.rs` (exports), `registry/write/bots/fields.rs` (writer), `tests/fixtures/write-routes.txt`.

## What ran, second round
- `cargo fmt --check` and `cargo check --all-features --all-targets`: clean.
- Unit tests, `--all-features`, filtered to `codex claude_dispatch forget_ registry::write::bots writable
  provider_startup bot_link`: lib 95 passed, 1 ignored; server binary 66 passed; `write_routes` 1 passed.
- Not run: the rest of `cargo test`, Clippy, release build, test-without-node, every differential.

## For the final run
- `tests/differential/codex-chat.test.mjs`, `codex-chat-lifetime.test.mjs`, `codex-chat-tools.test.mjs`, `codex-driver.test.mjs`
- `tests/differential/task-writes.test.mjs`, `conversation-writes.test.mjs` (thread PATCH, failure rows)
- `tests/differential/move-freeze.test.mjs`, `event-stream.test.mjs`, `projection-corpus.test.mjs` (new routes, new saved lists)
- the handoff-run files (`fail_running_bot_turn` changed)
- `cargo test --all-features` through `with-upstream`, clippy for all three feature sets, test-without-node
