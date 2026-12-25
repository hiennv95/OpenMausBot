# A2 — engine gọi qua HTTP API (driver Rust)

Mốc Node: v0.1.213 (7e949472), `server/drivers`. Mã Rust: `backend/rust/src/chat_api/`.

**Trạng thái: đã viết, chưa so với Node.** Đã nối vào hội thoại qua `claude_dispatch`, chỉ khi
`OMB_CLAUDE_DISPATCH=1` và chỉ ở mức Ask; không bật cho người dùng.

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
  không xếp hàng cho máy chủ cục bộ; không theo dõi máy chủ còn sống; không có tệp bàn giao, máy chủ MCP vào muộn,
  lưu kết quả lớn ra tệp.
- Ảnh chụp màn hình từ tool luôn bị bỏ, kèm ghi chú như model không xem được ảnh.
- Tool chỉ đọc chạy lần lượt; Node chạy song song và phát `item.started` trước cả nhóm.
- Câu lỗi giữ nguyên lời nhà cung cấp (Node viết lại một số lỗi qua `plainFailure`, OpenRouter).
- Không lấy danh mục model từ `/models`; model mặc định và cửa sổ ngữ cảnh lấy từ bảng tĩnh.
- Không có log native.
- Máy chủ tool không nhận biến môi trường mà khóa của instance được đọc từ đó (tên `apiKeyEnv`, hoặc biến nào đang
  giữ đúng khóa), trừ khi `env` của chính máy chủ đặt lại. Node vẫn truyền. Biến `apiKeyEnv` của instance khác vẫn
  được truyền như Node.
- Không đổi cache npm sang thư mục ghi được khi cache thừa hưởng không ghi được (`mcp-environment.ts`).

## Trong hội thoại

Gửi, phát lại lịch sử (dạng tin nhắn, không gộp vào lời người dùng), thẻ do người trả lời, Stop, steer (nhận giữa
hai vòng như Node), sửa tin/tua lại (theo nhánh đang mở), lỗi, usage, hàng activity, model của hội thoại và của
bot, `start_automated`. Bot bị tạm dừng hoặc đã chuyển đi bị chặn ở cùng chỗ với engine khác.

- Một `Driver` cho mỗi instance suốt đời tiến trình. Đổi địa chỉ, khóa, cài đặt hoặc biến môi trường của instance
  thì dựng lại, lịch sử đã gửi bị bỏ. Xóa bot thì bỏ lịch sử các hội thoại của bot. Rust chưa có route xóa một hội
  thoại; khi có, route đó phải gọi `engine_link::forget`.
- Thiếu khóa hoặc bị từ chối trước yêu cầu: hàng `error: …` có `unsent`, không có `setup` (Node chỉ đặt `setup`
  cho từ chối đăng nhập và thiếu CLI).
- Engine không có session: lượt ghi `lastInstanceId` (và tiêu cờ `rewound`), để engine khác không nối lại một
  session thiếu phần này. Không lưu resume cursor.
- Khóa và giá trị bí mật của tool server bị che trước khi sự kiện rời driver, kể cả tên và id tool do model đặt.

### Còn thiếu trong hội thoại

- System prompt là prompt của engine có thư mục làm việc: Node bỏ phần vị trí tệp, lệnh chạy lâu và công cụ tệp
  cho ghi nhớ với các engine này. Hai nửa stable/volatile được gửi thành một `system` (Node chuyển phần volatile
  thành ghi chú trong lượt).
- Lịch sử cắt theo giới hạn chung của Rust (40 tin, `rebuildBytes` mặc định 24 000 byte); Node tính theo cửa sổ
  ngữ cảnh của model.
- Ảnh đính kèm không được gửi dạng ảnh.
- Chỉ mount `agents` và `data`; chưa có phone, máy chủ MCP riêng, ứng dụng đã kết nối.
- Không nén ngữ cảnh; `/compact` trả 501. Cửa bot API vẫn chỉ nhận Claude và Codex.
- `variant` trong lựa chọn model do Node ghi được chuyển tiếp; route chọn model của Rust vẫn từ chối `variant`.

## Tệp kiểm cho lượt chạy cuối

Đã chạy trên máy này (không gọi Node, không có dịch vụ thật):

- `cargo check --offline --all-features --all-targets`
- unit test `chat_api::`, `registry::`, `engine::` (lib) và `workspace::claude_dispatch`, `workspace::history`
  (bin), bỏ các tên trong `tests/needs-node.txt`.

Chưa chạy:

- `cargo build --release --example chat_api_driver`, rồi
  `node verification/with-upstream.mjs node --test backend/rust/tests/differential/chat-api-driver.test.mjs`.
- Một hội thoại thật qua `claude_dispatch` với máy chủ giả: gửi, thẻ, Stop, steer, sửa tin, routine, thiếu khóa,
  xóa bot; so hàng tin nhắn với Node.
- Fuzz `chat_api_stream` (mới `cargo check`).
- clippy, e2e.
