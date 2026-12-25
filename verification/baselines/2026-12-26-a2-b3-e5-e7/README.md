# A2, B3, E5, E7: phần code còn lại

Trạng thái: **đã biên dịch, chưa so với Node.** Không mục nào của kế hoạch được đóng.

Sau khi gộp `codex/rust-backend-replay-baseline` (26/12/2026, macOS arm64, Rust 1.100.1): `cargo fmt` và
`cargo check --all-features --all-targets` qua, không cảnh báo. Unit test với `--all-features` (thư viện, binary và các bài tích hợp về
quyền, đường dẫn, dữ liệu, khóa) qua hết. Không chạy các test trong `tests/needs-node.txt`; test
`an_engine_process_never_sees_the_sign_in_key` cần Node để dựng dữ liệu nên được thêm vào danh sách đó và **chưa chạy**.

`cargo check` trong `backend/rust/fuzz`: ba target mới biên dịch được. `manifest_frontmatter` và `cloud_send_bodies` hỏng từ trước
trên codex, và `fuzz/Cargo.lock` thiếu `markdown`; chưa sửa. Chưa chạy fuzz.

Test `limit_takeover` về một lần từ chối đã sửa thời điểm: Node bỏ một lượt giữ đúng lúc nó hết hạn, còn bài cũ gọi đúng lúc đó
rồi vẫn chờ thấy nó.

## Đã viết

- **E5:** gói bot có ảnh hoặc mascot cài được từ link và file. Bài `task-writes` gửi yêu cầu sau khi đã tắt Rust; đã sửa thứ tự
  trong bài, không nới phép so.
- **E7:** quyền điện thoại và admin cho Connectors, iCloud, Postiz, X và 23 dòng của Companion; kết nối iCloud, kiểm khóa và đăng
  xuất Postiz, app triggers, thẻ trong hội thoại, `/api/draft-block`; một bản `gcm.rs` chung; test tiến trình con không thấy
  `OMB_MCP_SIGN_IN_KEY`; ba fuzz target `mcp_sign_ins`, `icloud_answers`, `service_settings`.
- **A2:** 14 engine ACP chạy lượt trong hội thoại, nhận ảnh khi runtime báo nhận. `src/limit_takeover.rs` giữ hạn mức, đăng xuất và
  chọn engine dự phòng, nhưng **chưa nối vào lượt nào**.
- **B3:** `GET` và `POST /api/paused`, `POST /api/turns/stop`; bot bị xóa được bỏ khỏi `paused-bots.json`; giao việc kèm ảnh cho bot
  chạy Codex hoặc ACP.

## Gap

- **E5:** brief của gói, playbook, `tools.off`, `recordBrowserSteps` và cron vẫn trả 422.
- **E7:** đăng xuất MCP cần danh sách máy chủ của D3, còn 501. `/api/email-draft` tắt cùng Composio. Phiên chỉ chat nhận quyền của
  admin trên thẻ và 501 ở `draft-block`. Không có frame `app-trigger`; file phụ và lượt chờ của app trigger trả 501. `composio-users`
  không trả 403 của máy dùng chung. Kiểm lại khóa Postiz coi mọi 401 là khóa bị từ chối; bước dò MCP không theo redirect và dừng ở
  4 MB. Câu báo lỗi mạng của iCloud khác Node. `mcp_probe` và `app_triggers` chưa có fuzz target.
- **A2:** engine dự phòng chưa chuyển hội thoại hay gửi lại tin; chưa có engine gọi API qua HTTP (Grok API, OpenAI-compatible,
  MiniMax, Mistral, Cerebras, Groq, Greenference, ModelGo, Meta). OMP, OpenCode, engine tự đặt và Pi vẫn bị từ chối vì chạy lệnh mà
  không hỏi. Chưa có DeepSeek Harness, Antigravity, Grok Build. Với ACP: system text là phần cố định rồi phần thay đổi (Node giữ thứ
  tự mục), không có mount điện thoại, không chen lời, ảnh của tin cũ không gửi lại, ảnh engine vẽ không được lưu.
- **B3:** giao việc trong phòng (Rust chưa chạy lượt bot trong phòng), giao việc cho bot ở máy đã liên kết, giao việc kèm ảnh cho bot
  chạy Claude, các dạng app event và webhook còn bị từ chối khi chuyển máy. Đổi tên hoặc xóa phòng ban chưa cập nhật
  `paused-bots.json`. Pause chưa ghi vào nhật ký hoạt động của admin trên máy chủ riêng.

## Unit test cần chạy

`botmrr`, `workspace::share`, `registry::write`, `workspace::{app_triggers, connectors, conversation_cards, mcp_probe, integration_http,
postiz, icloud_calendar, bot_pause, provider_settings}`, `workspace::writable::draft_block`, `workspace::claude_dispatch`,
`workspace::history::coordinator_wake`, `acp`, `codex`, `icloud_calendar`, `mcp_oauth`, `workspace_backup`, `limit_takeover`,
`companion::direct::origin`, và các test `write_routes`, `outside_json`, `unsafe_sites`, `hermes_startup`.

Phần dùng Keychain chỉ kiểm được trên macOS.

## Tình huống cho lượt cuối

`github-link-import`, `task-writes`, `community-packages`, `community-packages-rest`, `connectors-mcp-sign-in`,
`google-github-sign-in`, `icloud-postiz-x`, `published-pages`, `email`, `companion-c1`, `phone-routes-e2-hooks`, `desktop-readiness`,
`move-freeze`, `acp-driver`, `codex-chat`, `coordinate-handoff`, `conversation-writes`.

Chưa có bài: pause một bot, một phòng ban và tất cả rồi chạy lại; dừng tất cả lượt; liệt kê, sửa và xóa app trigger trên store do Node
tạo; quyền điện thoại và admin ở từng route E7; lưu `draft-block`; kiểm, kiểm lại và đăng xuất Postiz; kết nối iCloud với máy chủ giả;
lượt ACP với CLI giả (duyệt, dừng, nối lại, chưa đăng nhập, có ảnh); giao việc kèm ảnh cho bot Codex.
