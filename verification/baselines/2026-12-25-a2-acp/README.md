# A2 — các engine ACP và Pi trong Rust

Đối chiếu: OpenMausBot v0.1.213 (7e949472). Trạng thái: **đã viết, chưa so với Node**. Không mục nào được tick.
Chưa nối vào hội thoại: `omb_backend::acp` là một module riêng, không route nào gọi nó.

## Đã chạy

- `cargo check --all-features --all-targets`: sạch.
- `cargo test --all-features --lib acp::`: 17 test, 17 xanh, 0 bị bỏ qua.
- Năm commit đầu (từng engine một nhóm): `cargo check --all-features --lib` chạy được, có cảnh báo mã chưa dùng ở
  bốn commit đầu; test nằm từ commit thứ sáu.
- `cargo check --bin acp_messages` (fuzz target): biên dịch được, chưa chạy fuzz.

## Chưa chạy (lượt cuối phải chạy)

- `backend/rust/tests/differential/acp-driver.test.mjs` (kèm `acp-driver-node.mjs` và `examples/acp_driver.rs`):
  143 ca = 17 engine ACP × 8 kịch bản + 7 kịch bản Pi, dùng `server/testing/fake-acp-cli.ts` và
  `fake-pi-cli.ts` của Node ghim. Phải build release kèm `--examples`.
- Fuzz `acp_messages`.

Harness chưa chạy lần nào, nên có thể còn lỗi của chính nó (biến của fake, cổng đăng nhập của từng driver Node).

## Kiểm kê engine Node ghim đăng ký

Cột "Env": khóa nhà cung cấp được giữ; mọi khóa workspace và nhà cung cấp khác bị gỡ (cả `OMB_CLOUD_*`).
"Ask" là cách engine được đặt ở mức hỏi. Resume mặc định là `session/load`; Stop là `session/cancel`, chờ 5 s rồi
kill cả nhóm tiến trình.

| Engine (kind) | Giao thức, lệnh | Env giữ / gỡ thêm | Kiểm đăng nhập của Node | Ask | Rust |
| --- | --- | --- | --- | --- | --- |
| Gemini (`geminiAgent`) | ACP, `gemini --acp [-m]` | `GEMINI_API_KEY`, `GOOGLE_API_KEY` | khóa hoặc `~/.gemini/oauth_creds.json` | mặc định của CLI | có |
| Grok SuperGrok (`grokAgent`) | ACP, `grok --permission-mode default agent [-m] [--reasoning-effort] stdio` | gỡ `XAI_API_KEY` | `grok models` | cờ lệnh | có |
| Kimi (`kimiAgent`) | ACP, `kimi [-m] acp` | gỡ `KIMI_*`, `MOONSHOT_API_KEY` | file credentials | `session/set_mode` | có |
| Droid (`droidAgent`) | ACP, `droid exec -o acp` | `FACTORY_API_KEY` | file đăng nhập hoặc khóa | `set_mode normal` | có |
| Qwen (`qwenAgent`) | ACP, `qwen --acp --approval-mode default` | — | luôn đúng | cờ lệnh | có |
| Hermes (`hermesAgent`) | ACP, `hermes acp` | gỡ `OPENAI_API_KEY`, `OPENROUTER_API_KEY` | luôn đúng | `set_mode`, không có thì từ chối | có |
| Cline (`clineAgent`) | ACP, `cline --acp --auto-approve false [--thinking]` | `CLINE_API_KEY` | `providers.json` hoặc khóa, trước khi spawn | cờ lệnh | có |
| Copilot (`copilotAgent`) | ACP, `copilot --additional-mcp-config @file --acp --stdio` | gỡ `COPILOT_ALLOW_ALL`, `GH_TOKEN`, `GITHUB_TOKEN` | đăng nhập Copilot | mặc định | có |
| Command Code (`commandCodeAgent`) | ACP, `command-code acp` | `COMMAND_CODE_API_KEY` | file auth hoặc khóa | `set_mode default` | có |
| MiniMax Code (`minimaxCodeAgent`) | ACP, `mcode acp` | — | khóa lưu hoặc thư mục auth | `permissionMode=default`, phải xác nhận | có |
| Qoder (`qoderAgent`) | ACP, `qodercli --acp` | `QODER_PERSONAL_ACCESS_TOKEN` | token hoặc file | `mode=default`, phải xác nhận | có |
| Kiro (`kiroAgent`) | ACP, `kiro-cli acp --agent-engine=v3 --auth-method=cli` | `KIRO_API_KEY` | `data.sqlite3` | `autopilot=off` | có |
| Devin (`devinAgent`) | ACP, `devin acp` | `WINDSURF_API_KEY` | khóa hoặc `credentials.toml` | `mode=accept-edits` (lệnh vẫn hỏi) | có |
| Mistral Vibe (`mistralVibeAgent`) | ACP, `vibe-acp` | `MISTRAL_API_KEY` | khóa, OIDC | `set_mode ask`, không có thì từ chối | có, không mở đăng nhập trình duyệt |
| OMP (`ompAgent`) | ACP, `omp acp` | khóa nhà cung cấp trừ khóa workspace | luôn đúng | **không có: chạy lệnh không hỏi** | có, chỉ khi opt-in |
| OpenCode (`opencodeGo`) | ACP, `opencode acp` | `OPENCODE_API_KEY` | dò riêng | **theo cấu hình của người dùng** | có, chỉ khi opt-in |
| Custom (`customAcp`) | ACP, lệnh người dùng đặt | — | luôn đúng | **không biết** | có, chỉ khi opt-in |
| Pi (`pi`) | RPC riêng + extension MCP | không khóa nào | không | **bash/edit của Pi không bao giờ hỏi** | có, chỉ khi opt-in |
| DeepSeek Harness (`deepseekAgent`) | ACP (`dsh`, `session/resume`) | `OMB_DEEPSEEK_API_KEY` | khóa | plugin/patch do server Node cấp | **chưa** |
| Antigravity (`antigravityAgent`) | ACP qua runtime do app quản lý | — | hồ sơ riêng | — | **chưa** |
| Grok Build (`grokBuild`) | ACP qua cầu nối Node chạy `@cursor/sdk` | — | SDK login | — | **chưa** |
| Muse Code (`museCode`) | giao thức MSP riêng (không phải ACP) | — | `muse login` | — | ngoài phạm vi |
| `grok`, `openaiCompat`, `minimax`, `mistral`, `cerebras`, `groq`, `greenference`, `modelgo`, `meta` | HTTP API | — | khóa | — | ngoài phạm vi |
| Claude, Codex | đã có driver Rust riêng | | | | không đụng |

Node ghim không đăng ký engine nào tên "Cursor"; `@cursor/sdk` là thứ Grok Build chạy.

## Cái được so (khi harness chạy)

Sự kiện runtime theo thứ tự (bỏ id, thời gian), kết quả `respond`, chuỗi method agent nhận, argv, và **tên** các biến
env giống khóa bí mật mà tiến trình engine giữ. Pi chỉ so sự kiện và kết quả `respond`.

## Ranh giới an toàn (khác Node theo hướng chặt hơn)

- Mức duyệt không phải đúng `ask` (kể cả thiếu) bị từ chối trước khi có tiến trình.
- Rust không tự trả lời yêu cầu quyền nào; không có "cho phép cả phiên". Chỉ chọn `allow_once`; yêu cầu chỉ có
  `allow_always` bị hủy (Node chọn nó).
- Engine không tự hỏi (OMP, OpenCode, Custom, Pi) bị từ chối trừ khi `Host.unasked_commands` bật. **Chờ chủ quyết**:
  quyết định "bot luôn hỏi trước khi chạy lệnh" không cho bật.
- Kimi và Mistral Vibe không nhận được `session/set_mode` thì lượt bị từ chối; Node bỏ qua lỗi -32601 và để engine giữ mức của
  chính nó, mức đó có thể chạy lệnh không hỏi.
- Devin ở mức Ask vẫn tự sửa file không hỏi, như Node (`accept-edits`); lệnh thì hỏi.
- `fs/*` bị trả "Client file access is disabled." (mọi engine được port đều vậy ở Node), `terminal/*` và mọi method lạ
  trả -32601.
- OpenCode: gỡ mọi `*_API_KEY` không do chính instance đặt (trừ `OPENCODE_API_KEY`), luôn tắt project config, không cấp
  `OPENCODE_PERMISSION`.

## Khác Node còn lại

- Từ chối, chưa làm: ảnh; `systemStable`/`systemVolatile` (split prompt + receipt); model cục bộ `host::model`;
  integrations ngoài `agents`, `data` (browser, computer, custom, composio, email, calendar, device: cần gate/proxy);
  `ephemeral`, `mentionTurn`, `noEngineImages`, `deniedNativeSkills`; steer; variant model; cấu hình `profileHome`.
- Không làm: chuyển MCP nội bộ sang HTTP; câu hỏi vendor `_x.ai/ask_user_question` (bị trả method not found);
  `turn.progress`; thông báo "đang im lâu"; retry/`turn.retrying`; phân loại lỗi tài khoản/hạn mức của từng engine và
  `engineFailure`; câu trả lời là chuỗi lỗi HTTP (`errorReply`); fallback model khi tài khoản hết cung cấp; chọn model
  Qwen qua `settings.json`; lọc replay của Hermes; `NODE_OPTIONS` guard của Qwen; đăng nhập Vibe (Rust không gọi `authenticate` cho Vibe).
- Resume: lỗi `session/load` nào không phải lỗi đăng nhập đều mở phiên mới nếu có `recoveryText` (Node ném một số lỗi
  -32602); Pi không nhận tool menu trong cấu hình MCP.
- Grok: khi có `prompt_complete`, chờ 2 s rồi kết thúc, không so `promptId`.
- Trạng thái đăng nhập để hiển thị (snapshot) và danh mục model không thuộc lát này.

## Nối vào hội thoại (bước của chủ `claude_dispatch*`)

1. `Engine::from_kind(driver)`; `None` thì giữ 501.
2. `Config::parse(cấu hình đã lưu)`, dựng `acp::Host` (như `codex::Host`, thêm `usage_data` theo cấu hình riêng tư,
   `pi_extension`, `unasked_commands = false`).
3. `Turn::parse` cùng JSON đang đưa cho Codex, nhưng gửi `system` (không tách stable/volatile), chỉ `agents`/`data`,
   thêm `botId` cho Pi.
4. `Driver::new(host, engine, config).send_turn(turn, sink)`; `Handle::interrupt/respond/join` cùng kiểu với Codex
   (`Decision`, `Respond` là của `codex`).
5. Lưu `sessionId` trong `session.started` làm resume cursor.

## Dòng đề xuất cho deviation registry

- A2-ACP-1: chỉ Ask; không `allow_always`, không cho phép cả phiên.
- A2-ACP-2: OMP, OpenCode, Custom, Pi tắt vì không tự hỏi trước khi chạy lệnh.
- A2-ACP-3: DeepSeek Harness, Antigravity, Grok Build chưa port.
- A2-ACP-4: OpenCode chỉ nhận khóa nhà cung cấp do instance đặt.
