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

## 26/12, trên cloud Linux: phần dở của nhánh `rust/e8-media`

**Trạng thái: đã viết, chưa so với Node.** Gộp nhánh vào `codex/rust-backend-replay-baseline`:

- Bỏ `message_file/image_target.rs` và fuzz target `image_target` của nhánh: baseline đã đọc đích ảnh bằng markdown-rs (`markdown_links::image_target_at`), nên hai file này không còn ai dùng. `message_file.rs` và `media.rs` giữ bản của baseline.
- Router cài đặt media (`workspace/wired/media.rs`, đã nối trong `main.rs`): `GET /api/media/models`, `POST /api/images/test`, `POST /api/videos/test` trả lời như Node khi chưa nối khóa; khi có khóa thì trả 501 trước mọi request ra mạng (Node hỏi địa chỉ chính thức cố định). Ba catalogue model (`/api/images/openrouter-models`, `/api/images/modelgo-models`, `/api/videos/models`) trả 501. Quyền: admin, trừ ba route giọng nói mà Node mở cho phiên chat (chưa có route).
- `media_http.rs`: một lần hỏi có giới hạn tới dịch vụ giọng nói, ảnh hoặc clip. https kiểm bằng gốc Mozilla, redirect là lỗi như `redirect: "error"` của Node, khóa chỉ nằm trong header của đúng request đó.
- `speech.rs`: đọc thành tiếng với ElevenLabs, DeepSeek, Gemini, Grok và Fish Audio (các nhà cung cấp có biến `OMB_*_API` để dời địa chỉ), theo `server/tts/*.ts`. Đã sửa cho biên dịch được (một lỗi mượn ở `fish_synthesis`), bỏ dòng thừa, lỗi hết giờ của DeepSeek trả 504 như Node. Chưa có route nào gọi `speak`.

Đã chạy trước commit: `cargo fmt`; `cargo check --locked --all-features --all-targets` trên Linux; `cargo check --locked --all-targets` cho `aarch64-apple-darwin`; 10 unit test (`wired::media` 1 bài về quyền; `media_http::` 6 bài với máy chủ giả trên loopback và khóa giả: khóa chỉ đi trong header, redirect không bị theo, body quá giới hạn, body bị cắt, scheme lạ và cổng đóng, hết giờ; `speech::` 3 bài). Thử bỏ kiểm redirect: test bắt được.

Còn mở (Gap):
- Route `/api/tts/voices`, `/api/tts/prepare`, `/api/tts/speak`, `/api/tts/transcribe`, `/api/tts/voice-memo`, nghe giọng (ASR), danh sách giọng, kiểm khóa giọng nói. Khi làm, Companion mở `GET /api/tts/voices`, `POST /api/tts/prepare`, `POST /api/tts/speak` và `voice-memo` cho điện thoại; `rule()` hiện trả `false` cho điện thoại ở cả ba.
- OpenAI, Cartesia, Chatterbox, giọng có sẵn của máy và relay giọng đi kèm: không có biến dời địa chỉ nên không thử được bằng máy chủ giả; `speak` trả "not served".
- ElevenLabs: Node đọc âm thanh không giới hạn kích thước và trả đoạn đầu trước khi xong (`firstAudio`); Rust đọc hết rồi mới trả, cũng không giới hạn.
- Ảnh, video, công cụ media của bot, cuộc họp: như mục "Inventory" ở trên.

Bài cho lượt cuối:
1. `backend/rust/tests/differential/media-settings.test.mjs` (đã viết từ trước, chưa chạy).
2. So `speak` của từng nhà cung cấp với `server/tts/*.ts` qua máy chủ giả trên loopback: request gửi đi, mã trả lời, câu lỗi, âm thanh trả về, hết giờ, bị cắt, quá lớn.
3. Clippy `--all-features`.

## 26/12, đợt hai: route giọng nói `prepare` và `speak`

**Trạng thái: đã viết, chưa so với Node.**

- `src/speech_text.rs`: `speakable` và `toUtterances` của `server/tts/speech-text.ts`. Độ dài đếm theo đơn vị UTF-16 như JavaScript; `\s`, `.`, `\b`, `\d`, `\w` viết lại theo nghĩa của JavaScript; dấu nhấn mạnh tìm bằng markdown-rs như `mdast-util-from-markdown`; ranh giới câu (có lookbehind) viết tay. Khác Node có chủ ý: đoạn dài không có dấu cách trong chữ Hán, Hiragana, Katakana, Thái, Lào, Khmer, Myanmar được cắt ở ký tự cuối còn vừa, không bao giờ trước dấu kết hợp (Node cắt theo từ của `Intl.Segmenter`); chữ khác không có dấu cách vẫn giữ nguyên như Node.
- `speech::voice_ready`: `voiceReady` của `server/tts/index.ts` trên cấu hình như `loadConfig` dựng: biến môi trường ghi đè khóa, giọng mặc định `OMB_TTS_DEFAULT_VOICE`, relay giọng đi kèm, khóa Fish lưu cùng cuộc gọi trực tiếp.
- `workspace/wired/media/voice.rs`: `POST /api/tts/prepare` (che bí mật theo dạng, trả `ready` và các khối đọc, khối đầu tối đa 90) và `POST /api/tts/speak` (bỏ trống trả 400, quá 500 ký tự trả 413 với `serverError.voice.utteranceTooLong`, rồi gọi `speech::speak`). `GET /api/tts/voices` theo `listVoices`: chưa có khóa thì danh sách rỗng; Gemini, OpenAI, DeepSeek trả danh sách cố định Node có sẵn; nhà cung cấp mà Node phải hỏi qua mạng hoặc hỏi máy (ElevenLabs, Fish, Cartesia, Grok, Chatterbox, giọng của máy) trả 501. Thêm giọng chia sẻ, `transcribe` và `voice-memo` trả 501.
- Điện thoại qua Companion vào được `prepare`, `speak` và danh sách giọng (`origin.rs` và cờ điện thoại của cổng).

Unit test: `speech_text` 14 bài lấy đúng các ca và kết quả mong đợi của `server/tts/speech-text.test.ts` (code, link, đường dẫn, bảng, nhấn mạnh, ảnh, câu, số thập phân, viết tắt, cắt câu dài, khối đầu, chữ không dấu cách, chữ ngoài BMP, Katakana tách dấu, tiếng Việt dựng sẵn và tách dấu); `wired::media` 5 bài mới (danh sách giọng theo từng nhà cung cấp, che bí mật và tách câu ở `prepare`, đọc `text` và `voiceId` như `String()` của JavaScript, `voice_ready` cho từng nhà cung cấp và biến môi trường, câu trả lời của `speak`).

Gap của phần này:
- Bí mật đang giữ (`scrubHeldSecrets`) chưa được che ở `prepare` vì Rust chưa có nơi giữ chung; chỉ che theo dạng khóa.
- Thân JSON là `null`: Node lỗi 500, Rust coi như không có chữ.
- Danh sách giọng phải hỏi nhà cung cấp, thêm giọng, nghe giọng (ASR), voice memo: 501. `speak` của OpenAI, Cartesia, Chatterbox, giọng của máy và relay giọng đi kèm vẫn trả 501 như trước.
- Node huỷ việc đọc khi người gọi đóng kết nối; Rust dừng khi request bị bỏ, chưa kiểm.

Bài cho lượt cuối: so `prepare` với Node trên các đoạn trả lời thật (gồm chữ Hán, Nhật, Thái dài không dấu cách) và cấu hình từng nhà cung cấp; so `speak` qua máy chủ giả như mục trên.

### Cuộc họp (đối chiếu 26/12)

Giữ Gap. Mọi route của cuộc họp ở Node là `/api/internal/meetings/*` (`server/meetings/routes.ts`), bot gọi bằng quyền của lượt chạy; `meetbot.ts` chạy Chrome có giao diện, PulseAudio và ffmpeg trên máy cloud của bot để vào cuộc gọi. Phần này cần dispatch (đang tắt tới khi #9726 xong) và máy từ xa thật, nên không viết được trong giới hạn hiện tại.

