# A2 — engine gọi qua HTTP API (driver Rust)

Mốc Node: v0.1.213 (7e949472), `server/drivers`. Mã Rust: `backend/rust/src/chat_api/`.

**Trạng thái: đã viết, chưa so với Node.** Chưa nối vào hội thoại; bot không dùng được driver này.

## Kiểm kê

Giao thức chung: `POST {url}/chat/completions`, luồng SSE; header `authorization: Bearer <key>` và
`content-type: application/json`. Tool: MCP `agents`, `data`, máy chủ stdio riêng của người dùng (`custom`) và
`ask_user`. Duyệt: tool của `agents` chạy không hỏi (như Node); mọi tool khác mở thẻ và chờ.

| Engine (driverKind) | Địa chỉ mặc định | Khóa | Khác biệt giao thức | Rust |
| --- | --- | --- | --- | --- |
| `openai-compat` | openrouter.ai/api/v1; `url`, `OPENAI_COMPAT_URL` | `key`, `apiKeyEnv`, `OPENAI_COMPAT_API_KEY` | `stream_options`; OpenRouter: ghim provider, cache Claude; máy trong mạng: `chat_template_kwargs`; địa chỉ OpenAI: chuyển sang `/responses` khi bị từ chối | có; trừ Ollama, header tự đặt, mức suy luận |
| `grok` | api.x.ai/v1 | `XAI_API_KEY` | | có |
| `groq` | api.groq.com/openai/v1 | `GROQ_API_KEY` | phát lại `reasoning` | có |
| `cerebras` | api.cerebras.ai/v1 | `CEREBRAS_API_KEY` | phát lại `reasoning`, `stream_options` | có |
| `mistral` | api.mistral.ai/v1 | `MISTRAL_API_KEY` | `content` có thể là danh sách khối | có |
| `minimax` | api.minimax.io/v1; `~/.mmx/config.json` | `MINIMAX_API_KEY`, tệp mmx | `reasoning_split`, `reasoning_effort`/`thinking`; không computer use | có |
| `meta` | api.meta.ai/v1 | `META_API_KEY` | `stream_options`, chờ 600 giây | có |
| `modelgo` | api.modelgo.ai/v1 | `MODELGO_API_KEY` | câu từ chối riêng 402/403/400 | có |
| `greenference` | llm.eu.greenference.com/v1 | `GREENFERENCE_API_KEY` | | có |
| Muse Code | giao thức MSP qua CLI riêng | | không phải HTTP API | chưa |

`claudeApi` không có đường riêng trong `builtIn.ts`. `native.ts` chỉ ghi log; `ollama*.ts` là phần phụ của
`openai-compat`.

## Bị từ chối (không gửi yêu cầu nào)

- Mức duyệt khác `ask` (kể cả không ghi).
- `customHeaders`, `managed`, `authMode`, `endpoint`; Ollama (`catalog`, hoặc cổng 11434).
- Ảnh, `systemStable`, `systemVolatile`, `ephemeral`, `toolScope`; tích hợp ngoài `agents`/`data`/`custom`; MCP từ xa.
- Model Moonshot/Kimi (Node sửa schema tool).
- `variant` với `openai-compat`.
- `NODE_USE_ENV_PROXY` kèm biến proxy; `NODE_EXTRA_CA_CERTS`.
- Nhiều tool hơn 127, hoặc tool ngoài `agents` vượt phần ngữ cảnh: Node tìm tool, Rust từ chối lượt.

## Khác Node, biết trước

- `http` thường: `openai-compat`, `grok`, `minimax` chỉ nhận loopback, mạng riêng, `.local` (Node nhận mọi nơi).
- Không tự duyệt "luôn cho phép trong phiên"; thẻ có `allowSession: false`.
- Không kiểm tham số tool theo schema trước khi gọi (máy chủ MCP tự kiểm).
- Không cắt ngắn lịch sử rồi gửi lại khi quá lớn; không học giới hạn số tool; không đọc tool viết dạng chữ;
  không xếp hàng cho máy chủ cục bộ; không theo dõi máy chủ còn sống; không có steer, tệp bàn giao, máy chủ MCP
  vào muộn, lưu kết quả lớn ra tệp.
- Ảnh chụp màn hình từ tool luôn bị bỏ, kèm ghi chú như model không xem được ảnh.
- Tool chỉ đọc chạy lần lượt; Node chạy song song và phát `item.started` trước cả nhóm.
- Câu lỗi giữ nguyên lời nhà cung cấp (Node viết lại một số lỗi qua `plainFailure`, OpenRouter).
- Không lấy danh mục model từ `/models`; model mặc định và cửa sổ ngữ cảnh lấy từ bảng tĩnh.
- Không có log native.

## Tệp kiểm cho lượt chạy cuối

- `cargo test --all-features --lib chat_api::`
- `cargo build --release --example chat_api_driver`, rồi
  `node verification/with-upstream.mjs node --test backend/rust/tests/differential/chat-api-driver.test.mjs` (chưa chạy).
- Fuzz `chat_api_stream` (mới `cargo check`, chưa chạy).

## Bước nối còn lại

`claude_dispatch` cần: dựng `Host` và `Config` từ bản ghi instance; đổi lượt đã chuẩn bị thành JSON của `Turn`
(kèm `transcript`, `botId`, `integrations`); giữ một `Driver` cho mỗi instance suốt đời tiến trình (lịch sử phát
lại nằm trong đó); chuyển sự kiện của `Sink` như với `codex`/`acp`; nối `respond` và `interrupt` qua `Handle`.
Bật theo cờ opt-in, mặc định tắt.
