# E8 media: message file previews and media links

Scope done: `GET /api/threads/{t}/messages/{m}/file` with `preview=1&ref=N`, with `media=<id>` (Range), and
`POST` with `{"media": true}` (issues the link). Test: `backend/rust/tests/differential/media-file.test.mjs`
(pinned Node 0.1.213 against Rust, formats 2 and 3, restart).

Compared on both servers, answer by answer (status, kept headers, body bytes or hash): owner, admin phone, chat
phone, revoked phone, no credentials, unknown token; links issued by one caller and used by another (owner,
admin, second admin, chat phone, nobody); a link used on another message, an unknown or empty id, `preview=1`
beside `media=`, repeated query keys, `%31`; ranges (none, `a-b`, `a-`, `-n`, `-0`, past the end, reversed,
multi-range, wrong unit, huge numbers, the 8 MiB per-answer cap on a 9 MiB file, an empty file); a file that is a
link out of the folder; images/sound/video through a user's attachment tag, a bot's `attachments`, a card with and
without attachments; non-image previews (415) and non-media links (415); other conversation, room, missing
thread/message, `bad.id` (admin scope for a chat phone); restart of both servers (old link answers 404
`media_link_expired`, a new one works). All files are made at run time.

Result: 3 tests pass, no divergence. Not run: windows; the link's 15-minute idle and 4-hour limits (unit-tested in
`media.rs` with a clock, not differentially); the companion-direct origin (`origin.rs`, left unchanged: GET `/file`
is still unrouted there).

## Differences kept (Rust answers 501, nothing written)
- A bot message whose link names a workspace file with no `attachments` entry (preview and media): bot-linked
  files, registry row 42.
- `entry` (folder entries) on a media link: Node 400 for a file, Rust 501.
- `preview` of Markdown with code spans, HTML, escapes, entities, titles, reference definitions, nested brackets,
  indented code: Rust has no CommonMark parser, so only plain `![alt](dest)` is read (`media.rs::image_target`).

## Fixed on the way
- `attachment_name` refused a user's tag after a closed `![x](y)` or `[x](y)` on the previous line (403 where Node
  grants); now only a `](` with no `)`, a title or an open `[` counts as open.
- `x-openmausbot-kept-original` was never sent; it is now.

## Not ported (no Rust handler; not probed on a running server)
Image, video, speech and live-call routes and tools (`/api/tts/*`, `/api/images/*`, `/api/videos/*`,
`/api/media/models`, `image-tools`, `video-tools`, `speech-tools`, call route), the outside-service requests and
the fake loopback service for them, and the whole `meetings` group (`/api/internal/meetings/*`, the manager, the
`meetings/` store). No ffmpeg, whisper or other program was started.

## Inventory for the rest of E8 (nothing ported)
- Meetings run only when a Boat (cloud computer) account is configured; Node's `OMB_BOAT_API` sets its address, so a
  fake loopback Boat is possible. The manager drives a meet bot script on that computer, writes `meetings/`, and its
  five routes (`/api/internal/meetings/{join,status,chat,leave,notes}`) are called by the agents tool process on a live
  turn with an internal capability. Rust's agents tool bridge answers these tools as not ported and reports
  `OMB_MEETINGS` off, which matches Node on a server with no Boat account.
- `/api/media/models`, `/api/images/*`, `/api/videos/*` ask OpenRouter, ModelGo and key-check endpoints at fixed
  addresses; only keys connected make requests (none connected: an empty list, no network). `OMB_ELEVENLABS_API`,
  `OMB_DEEPSEEK_SPEECH_API`, `OMB_GEMINI_TTS_API`, `OMB_XAI_TTS_API`, `OMB_FISH_AUDIO_API` move the speech hosts.
- `image_target` has a fuzz target (`fuzz/fuzz_targets/image_target.rs`), not run: no nightly toolchain or
  cargo-fuzz on this machine. A proptest with the same invariants runs in `cargo test`.
