# Startup refresh and event stream against pinned Node (2026-12-25)

Pinned Node is OpenMausBot v0.1.213 (`verification/upstream.lock`). Everything ran on macOS arm64 with
`node verification/with-upstream.mjs node --test <file>`, each server on its own temporary HOME and data
directory, the Rust server being the default release build (`OMB_RUST_*_BIN`) and the `contract-fixture` build
for the in-process tests. No real account, engine CLI or outside network.

## What changed

| Area | Rust before | Rust now (= Node) |
| --- | --- | --- |
| `since` / `Last-Event-ID` number | own parser (U+0085 accepted, U+FEFF refused) | `Number()` as JavaScript reads it |
| repeated `since`, `frames`, `ticket` | 400 | first value wins |
| `frames=whole` or any other value | 501 | served as the whole stream |
| repeated `Last-Event-ID` lines | first line | lines joined with `, ` (not a cursor, falls to `since`) |
| snapshot `messages`, `tail`, `open`, unknown parameters | 400 on repeats and unknown names | first value wins, unknown ignored |
| event stream clients | 503 on the 17th | no limit |
| replay retention | frame payload not counted (kept about twice Node's frames) | payload counted as a second copy, as Node |
| connected stream may fall behind by | 8,000,000 characters of retained frames | 4 MiB of frame bytes (Node: `SSE_MAX_BUFFERED_BYTES`) |
| profile edit `bot` frames and response | carried `messages`, `hasMore`, `activeLeafId` | without them, as Node |
| Hermes with a hosted default or key | announced, never read: the saved list stayed unconfirmed | `hermes acp` is run (initialize, session/new) and the list is `[config entry, ...announced, ...local servers]`, confirmed |

## Tests (all differential, Node against Rust)

`backend/rust/tests/differential/event-stream.test.mjs` (8 tests) with `event-stream-rig.mjs`:

- 28 cursor forms x 3 positions x header/query, plus 20 combinations (duplicates, `frames` forms): the replayed frames
  and the hello compare equal; startup `config` frames are dropped from the "from the start" cases because
  `startup-catalog-replay.test.mjs` covers them.
- a cursor 500 frames behind and one 8 million characters behind are resumed or refused alike.
- forty clients listen at once and each hears the next change.
- a client that stops reading and then catches up (small and large frames) misses nothing and keeps its connection.
- a client far behind (400 edits of 24 KB) is cut before the latest frame on both, reconnecting with its last id starts
  over (`resumed:false`), a healthy client beside it hears every frame.
- a large snapshot (500 tasks) in 13 query forms, read in two steps, and resumed with its cursor.

`verification/startup-catalog-replay.test.mjs`: five new Hermes tests (hosted model, hosted key, empty announce list,
`hermes acp` refuses `initialize`, `hermes acp` exits at once); the requests Hermes receives are compared byte for byte
(home masked).

`snapshot-resume.test.mjs`: the "all slots are in use while the client is stalled" assertion is replaced (see below).

## Red first

The raw logs are not kept in the repository.

The first runs on the unmodified tip were red (3 of 7 event-stream tests red: matrix, 8M-char
retention, forty clients), then the profile frames and the snapshot query, and Hermes
(3 of 3 red, saved list `fixture-stale-claude` unconfirmed against `hermes-default` plus the announced
models). The byte-budget unit test `a_connected_stream_may_fall_behind_by_as_many_bytes_as_node_buffers` was red on the
old character rule (`can_follow_from(3, 4_000)` false).

## Results (final tree)

| Run | Result |
| --- | --- |
| event-stream.test.mjs x5 | 8/8 pass each time |
| Hermes `hermes acp` tests x5 | 5/5 pass each time |
| snapshot-resume.test.mjs | 3/3 |
| startup-catalog-replay.test.mjs | 84 tests, 83 pass, 1 fail: "Qwen has no settings" died in Node's own fixture start ("did not seed exactly one starter bot"); re-run alone 3 of 3 passes |
| conversation-writes.test.mjs | 112 tests, 107 pass, 0 fail, 3 skipped, 2 todo |
| task-writes.test.mjs | 78/78 |
| mobile-standalone-baseline.test.mjs | 13/15; the two failures (`paired`, typed-code session: capabilities `botLink`, `botMove`, `move` absent) fail identically on the unmodified tip's default build, so they are not from this work |
| `cargo test --locked --no-fail-fast` | 915 passed, 0 failed, 15 ignored in 62 test binaries |
| clippy `--locked --all-targets -D warnings` | clean for default, `--all-features`, `--no-default-features`, `--features data` |
| oxlint `--deny-warnings .`, `cargo fmt --check` | clean |

## Stalled clients (parts 1 and 2)

Node counts bytes in the socket's write queue and destroys the socket past 4 MiB (`SSE_MAX_BUFFERED_BYTES`). Rust keeps
a window of retained frames per connected stream and ends the response when the stream's cursor falls out of it.
The user-visible outcome compared above is the same: a client that catches up gets every frame on the same connection,
a client far behind is cut and a reconnect with its last id starts over.

Cause of the Linux-only failure (reasoned, reproduced on macOS with a raw client whose `SO_RCVBUF` was 8 MiB): the old
test assumed a stalled client occupies one of 16 stream slots and that a 17th gets 503 at once. The slot was freed in
two unrelated ways: when hyper stopped pulling because the kernel buffers were full (then only the 5 s
`NO_WRITE_PROGRESS` deadline freed it, probe at 146 ms saw 503), or, with large autotuned Linux buffers, as soon as the
subscriber was polled behind the replay window (probe saw 200). Which happened depended on the kernel buffer size, so the
test raced it. Node has no slot at all, so the slot cap was removed from Rust and the test no longer asserts it.
**Unverified on Linux**: only reproduced on macOS with a large `SO_RCVBUF`.

## Differences that remain

1. Rust cuts a connection whose write is blocked and has made no progress for 5 s (`write_deadline.rs`, all responses);
   Node holds a stalled event client until 4 MiB are buffered. Measured on macOS with 1.5 KB frames: Node delivered all
   3,000 frames (4.4 MB), Rust cut after 294 frames (557 KB). The client reconnects with its last id and resumes.
   Intended hardening; no test, since it needs a 5 s wait that no observable condition replaces.
2. When a stream falls behind the window, Rust ends the chunked response cleanly (terminator, connection kept alive);
   Node destroys the socket.
3. Retention accounting counts JSON bytes of the frame, Node counts bytes written including per-frame framing (about
   2% for 1 KB frames): the exact frame on which a stalled client is cut can differ by a few frames.
4. No WebSocket upgrade on `/api/events` (Node serves it to web browsers; the client falls back to SSE). Not compared.
5. On macOS the kernel buffers add about 0.5 MB to what Node tolerates; the tests use margins far from the boundary.

## Not done or not verifiable here

- ChatGPT plan models (`ChatGptPlanAuthController.models()`): Node calls `https://api.openai.com/v1/models` with the
  account's stored tokens; the base URL is a constant and the tokens are an account's auth file. Not comparable with a
  fake server and not read here. Rust still announces the read and keeps the saved list.
- Per-instance freshness of native Codex: Rust judges by the shared official cache (`read_official_codex`), Node by
  `providers/engine-models/<id>.json` per instance, read with that instance's own CODEX_HOME and account. Porting it means
  running `codex app-server` under each instance's home, in `src/codex*` which another agent is editing. Not ported.
- Hermes: the bot box path (`bot_box_requested`) and `OMB_CLOUD_ROLE` skip the startup read in Rust as before; Node runs
  `hermes acp` inside the box. A real Hermes account's model list was not read (a fake CLI speaks the protocol).
- `hermes acp` that never answers (15 s default, `HERMES_ACP_MODELS_TIMEOUT_MS`) is not tested: Node's fixture cannot
  receive the variable. The Rust timeout reading is covered by code only.
- Linux: nothing here ran on Linux.
