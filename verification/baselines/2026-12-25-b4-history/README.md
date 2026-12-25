# B4 history: forks, shared folders and media, fenced exports, replies (2026-12-25)

Branch `rust/team2-b4-history`, from `55457c25` of `codex/rust-backend-replay-baseline`. Code commit `62b1d7564`; merged with `12aebcb46` of `codex/rust-backend-replay-baseline` in `ad84c730e`, the commit every result below was rerun on (the merge kept both sides' changes; only the readiness route list was touched by both, each adding the routine and webhook routes).
Pinned Node: `7e949472` (`verification/upstream.lock`). Only temporary data folders and the fake Claude CLI were used;
Claude dispatch stays opt-in (`OMB_CLAUDE_DISPATCH=1` inside the tests only).

`run.sh <log> [name pattern] [test files...]` runs differential tests against `backend/rust/target/release/omb-backend`
(`OMB_RUST_BIN` overrides it).

## What was missing against pinned Node, and what happened to it

| # | Item | Before | Now |
|---|---|---|---|
| 1 | Fork from a side question (`{side}`) | 501 | Ported. Rust has no side conversations (see Gap 1), so every side ID has ended: 404 `serverError.sideQuestion.ended` after the busy check, as Node answers for a side conversation it no longer holds. Ids follow Node's `^[\w-]{1,100}$`. |
| 2 | Fork of a conversation over the read budget | 500/501 | Ported. The path is walked and copied inside SQLite (`MessageWriter::copy_fork`), so no row is read into memory. |
| 3 | Room forks `POST /api/groups/:id/tasks/:thread/forks` | no route | Ported, with `prepend_forked_room_task` for formats 3 and 2. |
| 4 | Kill between the history write and the roster write | untested | Tested on formats 3 and 2: Rust leaves the orphan rows Node leaves, no roster entry, and Node and Rust read the folder alike; a later fork works. |
| 5 | Words of a failed fork write | fixed text | Ported: the database's words for the history write, Node's `registrySaveFailure` words for the roster write. |
| 6 | Folder listing (`listFolder`) and folder entries (`entry`) of a shared attachment | 501 | Ported, with Node's `localeCompare` order of names. |
| 7 | Media links (`media: true`, `GET ?media=`) of a shared attachment, with ranges | 501 | Ported: per-viewer links, idle and age limits, 8 MiB ranges, 416. |
| 8 | Markdown export of a reply with an unfinished code fence | 501 | Ported for text without block quotes, lists, HTML blocks or tabs before the words; those still answer 501 (Gap 3). |
| 9 | Reply to a card the app posted (`serverCard`, `setupSuggestion`, `settingsCard`) | 501 | Ported with Node's records block (`card_records.rs`); the prompt Claude gets equals Node's. |
| 10 | Reply to a widget or an app | 501 | Worded like Node (unit test pinned to Node's prompts), but see Gap 4. |
| 11 | Replay of a reply in a transcript (`transcriptText`) for cards, widgets and apps | kept `replyToId` | Ported in `quote_replies`. |
| 12 | Edit, retry, rewind, version choice, search, paging | verified earlier | Rerun as related tests (below). |
| 13 | Switching the conversation while a turn runs | untested | Tested (`history-switch.test.mjs`); diverges, see Gap 5. |

## Gaps

1. **A side question itself** (`/api/side-question`): it asks a model for a quick answer (A2). No side conversation can
   be made in Rust, so a fork of a live one cannot be compared.
2. **Files a bot links from its workspace**, their folders, media and `?preview=1` previews: Node finds them with its
   Markdown parser (`mdast-util-from-markdown`); no Markdown crate is in `Cargo.lock`. They answer 501. A user tag
   Node's parser would grant may still be refused.
3. **A fence after a block quote, a list or an HTML block** in a Markdown export answers 501 for the same reason.
4. **A reply to a widget or an app through Claude**: the reply is worded like Node, but a new Claude session refuses a
   conversation that holds widget or app rows ("structured Claude replay" in the Claude replay, A2), so the turn ends
   with "Could not start Claude." The test records Node's prompts and Rust's refusal.
5. **Switching the conversation while a turn runs** diverges inside `claude_dispatch*`, which another session owns: a
   switch before the engine starts fails the turn (launch roster revalidation compares the bot's selected thread); an
   answer sent to the conversation now selected writes no "Couldn't deliver that answer" line; `lastThreadOrderAt`,
   `cwd: null`, the task's `usage` and the approval card's `turnId` differ. A send retried with its sendId and threadId
   gets its first receipt on both. The four tests are marked `todo` with this reason.
6. **Team Cloud**: thread refusals for forks and who started a sign-in member's fork (`threadStarters`) need a hosted
   account.
7. **Fuzzing** the new range and fence readers needs them in the library crate; they live in the binary's `workspace`
   module and have unit tests.
8. Route wiring in `main.rs` and `workspace.rs`: none was needed; the room fork route joins the existing fork router.

## Results

First on `62b1d7564` (logs in this folder), then again on the merge `ad84c730e` (logs in `merged/`), with the same results.

All on macOS, `CARGO_BUILD_JOBS=4`, after `cargo build --locked --release --bins --examples` and the contract-fixture release build.

| Check | Result | Log |
|---|---|---|
| `cargo fmt --check` | 0 errors | `fmt.log` (empty) |
| Clippy `--all-targets -D warnings`: no feature, `data`, `contract-fixture`, `--all-features` | 0 warnings each (exit 0) | `clippy*.log` (the last run, `--all-features`, is `clippy.log`) |
| `test-without-node.sh` | pass | `without-node.log` |
| `test-without-node.sh --features data` | pass | `without-node-data.log` |
| `history.test.mjs` (formats 3 and 2) | 34 pass, 0 fail | `history.log` |
| `history-switch.test.mjs` | 8 todo (Gap 5), 0 fail | `history-switch.log` |
| `desktop-readiness.test.mjs` | 11 pass | `readiness.log` |
| `move-freeze.test.mjs` (a frozen server refuses the room fork too) | 24 pass | `move-freeze.log` |
| `task-writes.test.mjs`: edit, retry, version choice | 6 pass | `task-writes.log` |
| `search-reads.test.mjs`, `snapshot-resume.test.mjs` | 4 pass | `search-snapshot.log` |
| `conversation-writes.test.mjs`: reply quoting while a turn runs, switching on format 2 | 3 pass | `conversation-writes.log` |

`dev-*.log` are runs made while the work was in progress (forks, media, fences, replies), kept as the record of what
Node prints for widget and app replies (`dev-reply-14.log`).

`desktop-readiness.test.mjs` also gained the routine and webhook routes that `55457c25` already served without listing
them (the test was red on that base).
