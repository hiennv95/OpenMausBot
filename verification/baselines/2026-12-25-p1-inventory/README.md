# P1 · Kiểm kê độc lập, 25/12/2026

Người đối chiếu không dựa vào trạng thái có sẵn. Mọi kết luận dưới đây được kiểm lại từ code ở commit đã kiểm, từ cây Node đã ghim (đọc bằng `git show`, `git ls-tree`, `git grep`) và từ log đã commit.

| | |
| --- | --- |
| Commit đã kiểm | `b123260e97b7242c6f4bf12e326bda58be544be1` (`origin/codex/rust-backend-replay-baseline` lúc bắt đầu, nhánh `rust/team2-p1-inventory`) |
| Node đối chứng | `7e949472abb5b3d55549423665845e325070de2a` (0.1.213, `verification/upstream.lock`), tree `004bfd646aa7339c0e9b8b7f2262b62ce4c8b2b0` |
| Đã chạy | `node --test verification/upstream.test.mjs` (Node v26.13.0) và các script chỉ đọc trong thư mục này. |
| Không chạy | cargo, build, bộ so với Node, pnpm install (theo ràng buộc của goal). Vì vậy mọi kết luận "khớp" đều dựa trên log đã commit; chỗ nào chỉ đọc code thì ghi **(chỉ đọc code)**. |
| Mục đang có người làm | A2, B3, B4, C2, D3, E3, E4, E6, E8, F1: ghi đúng theo commit đã kiểm và chú thích **[đang có người làm]**. Kết quả có thể đã đổi trên nhánh của họ. |

Không mục nào được đánh dấu đã đóng trong báo cáo này; việc đóng do chủ dự án quyết.

## 1. Tóm tắt và Gap

- 55 nhóm: **2** khớp có bằng chứng trong phạm vi standalone (`cache-administration`, `announcements` theo quyết định 22/12), **38** một phần, **13** thiếu, **2** ngoài phạm vi (`enterprise-adapter`, phần hosted của `hosted-sign-in-and-cloud`). Không nhóm nào có `disposition` khác `unverified`/`enterprise-excluded`.
- Bộ kiểm kê cũ chỉ nhìn phía Node. Bỏ một module Rust, đổi tên một route Rust hay bỏ lệnh CLI Rust đều **không bị bắt** (mục 6, log `mutants/*-old.log`). Đã bổ sung hai test và trường `rust` cùng `contracts.networkHosts` trong `upstream-features.json`; sau đó cả 9 thay đổi thử đều bị bắt (`mutants/*-new.log`).
- **Gap lớn nhất** (chi tiết ở mục 2, 3, 7):
  1. Cưỡng chế sandbox (#9726) chưa nối vào dispatch: `engine/seatbelt.rs` chỉ được khai báo ở `backend/rust/src/engine.rs:31`, không nơi nào gọi. Dispatch Claude vẫn opt-in (`backend/rust/src/workspace/claude_dispatch.rs:249`). Mọi nhóm cần chạy lượt bot (E2 runner, E3, E4 `run_workflow`, E6–E8, `paired`) đều chờ điểm này.
  2. CLI: Node có 19 lệnh trong `server/cli.ts:125`, thêm `sentinel`, `config`, `account` và 40 động từ headless. Rust `main.rs:29-46` chỉ có `claude-hook`, `sqlite-version`, `sentinel`, `mcp`. Với quyết định "không thành phần nào chạy bằng Node", CLI chưa có mục riêng trong 35 mục.
  3. Windows: `mod workspace` (toàn bộ route) chỉ biên dịch trên Unix (`backend/rust/src/main.rs:15-16`); `standalone_sessions`, `sentinel`, `webhooks`, `workspace_lease`, `workspace_backup`… cũng `#[cfg(unix)]` (`backend/rust/src/lib.rs`). Bản Windows hiện không phục vụ route nào.
  4. 13 nhóm không có code Rust thật (một số chỉ có câu trả lời cố định): media, meetings, email, Netlify, board, chia sẻ hội thoại, trình duyệt, extension, app cục bộ, connector, org-library, community-publishing, relay/push…
  5. Tài liệu lệch bằng chứng theo cả hai chiều (mục 5): ít nhất 10 dòng `status` trong inventory ghi "chưa có Rust" trong khi Rust và log đã có; ngược lại F3 đã đóng và vài dòng registry "Verified" chỉ dựa trên README tóm tắt, không có log thô.

## 2. 55 nhóm

Cột "Bề mặt" lấy từ `matrix.json` (sinh bởi `matrix.mjs`): số route Node của nhóm mà chuỗi route xuất hiện nguyên văn trong `backend/rust/src`, số biến `OMB_`, file dữ liệu, lệnh CLI. Đây là đối chiếu chuỗi, không chứng minh route được phục vụ. Route Node viết bằng regex có tham số (`/api/bots/:id/...`) thường bị đếm thiếu. Nhóm trích `server/index.ts` có chung tập route lớn nên con số bị nhiễu. Kết luận dựa trên log, không dựa trên con số này.

Ký hiệu: **K** khớp có bằng chứng · **P** một phần · **T** thiếu · **N** ngoài phạm vi.

| # | Nhóm (gói) | KL | Node đã ghim | Rust | Test hoặc log đã commit | Ghi chú |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | desktop-bootstrap (F4) | P | `electron/boot.mjs:1`, `electron/server-supervisor.mjs`, 17 namespace trong `electron/bridge-contract.json` | `backend/rust/src/desktop.rs`, `workspace_lease.rs` | `backend/rust/tests/workspace_lease.rs`, `backend/rust/tests/electron-desktop-session.mjs`; `2026-12-23-f4-packaging/` (3/0) | 17 bridge còn Gap (registry dòng 104–121, test sinh từ `electron/rust-server-child.mjs` `RUST_MISSING_BRIDGES`). Chưa mở app đã đóng gói; Windows không biên dịch route. Bridge thuộc kế hoạch desktop. |
| 2 | workspace-access (B2) | P | `server/request-auth.ts:66` | `standalone_sessions.rs`, `devices.rs`, `workspace/read_grant.rs` | `verification/mobile-standalone-baseline.test.mjs` (13/15 theo `2026-12-25-startup-stream/README.md:63`); `2026-12-22-lease-crash/green-integration.log` (17/0, `repeat5` 19/1 có một lần lỗi chập chờn) | CLI `sessions/devices/login/logout/access` 0/5 trong Rust. Quyền thành viên hosted, `bot-access-bulk.ts` chưa kiểm. Bề mặt: route 36/113. |
| 3 | workspace-storage (B2) | P | `server/data-format.ts:15` | `workspace/projection.rs`, `registry.rs` | `2026-12-22-b2-release-reruns/registry-recovery-release.log`; `backend/rust/tests/registry.rs`; `verification/formal/RESULTS.md` | Khởi động và phục hồi production mọi layout còn mở; Windows chưa có khóa thư mục. |
| 4 | bot-registry (B3) [đang có người làm] | P | `server/routes/bot-defaults.ts:30` | `workspace/bot_lifecycle.rs`, `bot_profile.rs`, `first_bot.rs` | `2026-12-19-bot-registry/final-release-green.log` (8/0); `2026-12-20-create-*` | Tạo bot thông minh, preset, `OMB_MAX_WORKSPACE_BOTS` chưa có. Headless `bots …` 0/11. |
| 5 | chat-turns (D2) | P | `server/routes/bot-messages.ts`, `server/index.ts:1631` | `workspace/claude_dispatch.rs:249` (opt-in), `claude_turn.rs` | `2026-12-22-steer-gaps/final-conversation-writes.log` (34/0), `final-unit-workspace.log` (144/0) | Production tắt vì registry dòng 13 (#9726). Headless `send/run/stop…` 0/7. |
| 6 | conversation-branch (B4) [đang có người làm] | P | `server/routes/bot-messages.ts:691` | `workspace/history.rs` | `2026-12-19-branch/`; `2026-12-22-history/history-full.log` (22/0) | Fork từ câu hỏi phụ, fork trong phòng trả 501 (registry dòng 42). |
| 7 | conversation-edit-and-retry (B4) [đang có người làm] | P | `server/routes/bot-messages.ts`, `server/routes/put-back-files.ts` | `workspace/edit_request.rs` | `2026-12-19-edit-retry/`, `2026-12-20-companion-edit/` | Retry qua Bot API, Companion format 2, `put-back-files.ts` chưa kiểm. |
| 8 | bot-api (D3) [đang có người làm] | P | `server/routes/bot-api*.ts` | `workspace/bot_api.rs` | `2026-12-20-bot-api/`, `-body/`, `-limit/` | Không có cổng nhận Bot API từ ngoài (registry dòng 145: receiver không phục vụ "bot API door"). |
| 9 | tasks-and-threads (B1) | P | `server/routes/threads.ts:412` | `workspace/task_writes.rs`, `writable.rs`, `thread_link.rs` | `2026-12-22-task-select/green.log` (TAP: 303 pass, 0 fail) | `prepare` luôn `{prepared:null}`, model đã lưu của driver khác trả 409 (registry dòng 130). Headless `threads …` 0/6. |
| 10 | live-events (A1) | P | `server/index.ts` (SSE), `server/routes/events*.ts` | `events.rs`, `write_deadline.rs`, `workspace/snapshot_cache.rs` | `backend/rust/tests/differential/event-stream.test.mjs`; `2026-12-25-event-socket/logs/green-hermes-never-answers.log` | Bằng chứng 25/12 cho reconnect, client chậm, WebSocket chỉ là tóm tắt trong README (`2026-12-25-startup-stream/README.md:57`, `2026-12-25-event-socket/README.md:20`), không có log xanh thô. Linux chưa chạy. |
| 11 | mobile-direct (C1) | P | `server/routes/phone-gate.ts:46` | `companion.rs`, `companion_host.rs` | `2026-12-22-companion-revoke-reconnect/green-run1.log`, `green-run2.log` (2/0 mỗi lần); `2026-12-24-phone-android/` | `/api/phones/self`, `/api/phones/self/jobs` không có trong Rust. Đổi mạng thật, iOS còn mở. |
| 12 | mobile-hosted-delivery (C2) [đang có người làm] | T | `server/phone-relay.ts:324` | không có module relay/push | không có | Upstream có `relay/rust` (11 file `.rs`) và `connector/rust`; inventory không nhắc (mục 3). APNs/FCM của app phát hành cần quyền nhà cung cấp. |
| 13 | engine-adapters (A2) [đang có người làm] | P | `server/drivers/builtIn.ts:36` (33 driver) | `engine.rs`, `codex.rs`, `workspace/provider_startup.rs` | `2026-12-25-codex-driver/differential-run.txt`, `2026-12-25-codex-driver-2/` (145 tình huống, không có `.log`); `2026-12-22-droid-hermes-models/` | Chỉ Claude chạy lượt (opt-in); Codex chưa nối hội thoại (registry dòng 86). 33 driver đều `unverified`. |
| 14 | model-catalog-feeds (A2) [đang có người làm] | P | `server/model-manifest/manifest.ts:15` (tải từ raw.githubusercontent.com) | `engine/startup_catalog.rs` | `backend/rust/tests/startup_catalog.rs` | Rust dùng manifest đóng gói, không tải **(chỉ đọc code)**. Đề xuất trong inventory chưa được duyệt. |
| 15 | skills-and-tools (E4) [đang có người làm] | P | `server/routes/mcp-servers.ts:103` | `skills.rs`, `skills/bot.rs:452`, `workspace/wired.rs` | `2026-12-24-wiring/skills-green.log` (12/0); `2026-12-25-skills-wiring/README.md` (tóm tắt, không log) | `/api/mcp/servers*` không có. MCP lệnh không được thử nền (registry dòng 41). `status` trong inventory đã cũ (mục 5). |
| 16 | community-packages (E5) | P | `server/routes/share.ts:117` | `botmrr.rs`, `community_catalog.rs`, `workspace/share.rs:38` | `2026-12-23-e5-community-packages/c1…c3-differential.log` (3/0 mỗi đợt), `merge-2026-12-24.log` (106/0) | `/api/teams/import`, `/api/share/library`, `/api/share/github` không có. `final-gate.log` có 10 test cargo lỗi vì thiếu `OMB_VERIFY_UPSTREAM_SOURCE` (`src/test_upstream.rs:5`), README không giải thích. |
| 17 | workspace-backup (F2) | P | `server/workspace-backup-http.ts:26` | `workspace_backup.rs`, `workspace/backup_routes.rs` | `2026-12-23-workspace-restore/12-green-routes.log` (10/0), `20-green-hold-jobs-parts.log` (13/0), `05-lib-unit.log` (286/0) | Hồ sơ trình duyệt bị từ chối, fuzz dài, thử bằng app desktop còn mở. `status` inventory cũ. |
| 18 | routines (E2) | P | `server/routes/routines.ts:59` | `routines.rs`, `workspace/routines.rs:38` | `2026-12-25-e2-automation/final-routines-crud.log` (3/0), `final-routine-schedule.log` (2/0) | Không có bộ hẹn giờ (registry dòng 144). `status` inventory cũ. |
| 19 | credentials-and-sandbox (D1) | P | `server/routes/secret-cards.ts:177`, `server/bot-box/` | `engine/seatbelt.rs` (chưa gọi), `settings_credentials.rs`, `template_privacy.rs` | `2026-12-22-seatbelt-launcher/green.log` (cargo 9/0), hai mutant bị bắt | Chặn bật dispatch (registry dòng 13). `/api/vault*`, `/api/logins/*` không có. |
| 20 | browser-and-computer (E6) [đang có người làm] | T | `server/routes/computers.ts:132` | không có (chuỗi trùng ở `workspace/history/move_freeze.rs:182` chỉ là danh sách chặn) | không có | Bridge "browser pane", "local computer grant" còn Gap. **(chỉ đọc code)** |
| 21 | enterprise-adapter (F3) | N | `server/routes/status.ts:78`, `enterprise/` | không có | `2026-12-24-f3-enterprise/README.md` (tóm tắt, không log) | F3 đã đóng 24/12; xem mục 5. |
| 22 | cli-and-packaging (F4) | P | `server/cli.ts:125`, `server/headless/args.ts`, `scripts/mcp-server.ts` | `main.rs:29-46` (4 lệnh) | `2026-12-23-f4-packaging/` (3/0); `2026-12-22-mcp-stdio-7e949472/upstream-mcp-stdio.log` (2/0, phía Node) | Lệnh Node có trong Rust: 1/13 (`sentinel`). Headless `doctor` không có. Xem Gap 2. |
| 23 | connected-apps (E7) | T | `server/routes/connectors.ts:48`, `server/composio-*.ts` | `workspace/shell_reads.rs:32-36` (trả lời rỗng cố định) | `the chat UI's shell reads answer like pinned Node` (`conversation-writes.test.mjs`) | Không có kết nối, iCloud, Google MCP, Postiz. |
| 24 | hosted-sign-in-and-cloud (F1) [đang có người làm] | N | `server/routes/cloud-connections.ts:19` | `main.rs:47-58` từ chối `OMB_ADMIN_*` | `2026-12-22-standalone-network/green.log` (9/0) | Phần hosted ngoài phạm vi (quyết định kiến trúc). SMTP thay thế của quản trị viên chưa có. |
| 25 | automatic-service-requests (F1) [đang có người làm] | P | `server/routes/update-check.ts:70`, `shared/privacy.ts:60` | không có route `/api/updates*`, `/api/bug-reports*` | `2026-12-22-standalone-network/green.log` (9/0, macOS) | Rust không tự gửi gì; đường opt-in theo quyết định 14/12 chưa có. Linux, updater còn mở. |
| 26 | mobile-standalone-pairing (C1) | P | `server/routes/standalone*.ts` | `standalone_sessions.rs` | `verification/mobile-standalone-baseline.test.mjs` (13/15) | 2 lỗi do thiếu `botLink`, `botMove`, `move` (registry dòng 85). |
| 27 | community-publishing (E5) | T | `server/share-publish.ts:1` (Admin GitHub App của bản gốc) | không có | không có | Xung đột phụ thuộc hosted; cần quyết định. |
| 28 | webhooks (E2) | P | `server/routes/webhooks.ts:29` | `webhooks.rs`, `workspace/webhooks.rs:67` | `2026-12-25-e2-automation/final-webhooks.log` (3/0) | Không chạy lượt (registry dòng 145). `status` inventory cũ. |
| 29 | notifications (E2) | P | `server/routes/notifications.ts:58` | `workspace/inbox.rs:1038` | `backend/rust/tests/differential/inbox-reads.test.mjs`; `2026-12-20-notification-time/`, `-id/` | Mục có hành động, thông báo khi chạy lịch còn mở. |
| 30 | media-and-voice (E8) [đang có người làm] | T | `server/routes/image-tools.ts:270`, `server/routes/tts.ts:23` | không có | `2026-12-24-e1-e8/README.md` (bảng Gap) | 18 route, `server/tts/` (17 file) không có. |
| 31 | cache-administration (E1) | K (standalone) | `server/routes/caches.ts:8` | `caches.rs:4-5` | `2026-12-22-admin-routes/caches-green.log` (3/0), mutant bị bắt | Node chỉ gắn trên Cloud home; phần đó ngoài phạm vi. |
| 32 | performance-diagnostics (E1) | P | `server/routes/perf-diagnostics.ts:15` | `workspace/diagnostics.rs:71`, `perf_diagnostics.rs`, `launch_timings.rs` | `2026-12-24-e1-e8/diagnostics-rerun.log` (2/0) | `/performance` không gắn; không có bộ lấy mẫu tiến trình; `server/perf/` (28 file) không được trích. |
| 33 | announcements (E1) | K (theo quyết định 22/12) | `server/routes/announcements.ts:8` | `announcements.rs:5` | `2026-12-22-admin-routes/announcements-green.log` (1/0) | Khớp Node khi `OMB_DISABLE_ANNOUNCEMENTS=1`; không bật thì khác có chủ ý (không tải). |
| 34 | workspace-appearance (E10) | P | `server/themes/routes.ts:10` | `themes.rs`, `brand.rs`, `workspace/themes.rs:37` | `2026-12-24-e10-usage/differential.log` (27/0); `backend/rust/tests/brand_theme_assets.rs` | `add_theme_asset` chờ lượt bot. |
| 35 | conversation-assets-and-search (B4) [đang có người làm] | P | `server/routes/threads.ts:412` | `workspace/attachments.rs` | `2026-12-22-history/history-full.log` (22/0), `unit-attachments.log` (24/0) | `/api/attachment-storage`, xem trước, file bot liên kết trả 501. |
| 36 | agent-memory (E4) [đang có người làm] | P | `server/routes/bot-memory.ts:228` | `memory.rs` | `2026-12-24-wiring/memory-green-final.log` (10/0) | Dọn bộ nhớ trả 501 (registry dòng 165); `internal-memory.ts`, Hindsight chưa kiểm. |
| 37 | netlify-publishing (E7) | T | `server/routes/published-pages.ts:40` | không có | không có | **(chỉ đọc code)** |
| 38 | standalone-network-exposure (F1) [đang có người làm] | P | `server/routes/share-computer.ts:11` | `main.rs:66` chỉ nghe `127.0.0.1` | `2026-12-22-standalone-network/green.log` (9/0) | Tên miền riêng, Tailscale, `--domain` không có. |
| 39 | workspace-configuration (A1) | P | `server/routes/config.ts:214` | `settings_status.rs`, `workspace/provider_settings.rs` | `backend/rust/tests/settings_status.rs`, `settings_credentials.rs`; `2026-12-20-*-status/` | 73/77 tên trường config có trong Rust (đối chiếu chuỗi). Ghi config, `/api/config/reload` không có. |
| 40 | rooms-teams-and-delegation (E3) [đang có người làm] | P | `server/routes/group-order.ts:19` | `workspace/harness_handoffs.rs` (`coordinate_bots`, mức Ask) | `2026-12-24-handoff-many/`, `2026-12-24-handoff-rest/` | Phòng bị từ chối; route 4/42. |
| 41 | conversation-sharing (E3) [đang có người làm] | T | `server/routes/conversation-share.ts:26` | không tìm thấy `/tasks/{id}/share` | không có | **(chỉ đọc code)** |
| 42 | compute-placement-and-moves (B3) [đang có người làm] | P | `server/routes/bot-computers.ts:19` | `bot_link.rs`, `cloud_send.rs`, `bot_move_files.rs` | `2026-12-24-move-routes/` (các log `*-green.log` đều 0 fail), `2026-12-23-bot-link-work/` | `paired` còn đỏ; `/api/computers/*`, VPS, máy cục bộ không có. |
| 43 | browser-extension-access (E6) [đang có người làm] | T | `server/routes/extension-login.ts:32` | `workspace/shell_reads.rs:49` (trả lời cố định) | shell reads test | |
| 44 | chat-and-local-apps (E6) [đang có người làm] | T | `server/routes/app-hosting.ts:26` | `workspace/shell_reads.rs:42` (trả lời cố định) | shell reads test | `home-widgets.ts` chưa kiểm. |
| 45 | collaboration-board-and-undo (E3) [đang có người làm] | T | `server/routes/board.ts:21` | không có | không có | **(chỉ đọc code)** |
| 46 | usage-accounting (E10) | P | `server/routes/bot-usage.ts:49` | `usage.rs`, `workspace/usage.rs`, `limit_resets.rs` | `2026-12-24-e10-usage/differential.log` (27/0), `test-without-node.log` (cargo 676/0) | Traces, `engine-limits`, chặn lượt theo giới hạn còn Gap. |
| 47 | email-integrations (E7) | T | `server/routes/email.ts:25` | không có | không có | `server/email/` (7 file) không được trích. |
| 48 | internal-agent-contracts (D3) [đang có người làm] | P | `server/routes/internal-mcp.ts:24` | `harness_mcp/routes.rs:311-315`, `claude_hook.rs` | `2026-12-22-agents-tools/` (44 log) | Phần lớn công cụ agents trả 501 (registry dòng 40). |
| 49 | mobile-data-boundary (C1) | P | `companion/src/harness-notice.ts:30` | `companion.rs` | `verification/mobile-direct-baseline.test.mjs` | Allowlist đầy đủ và client phát hành còn mở; route 39/90. |
| 50 | remote-storage-flag (F1) [đang có người làm] | P | `server/thread-rows/flag.ts:19` (tải cờ từ raw.githubusercontent.com) | không có mã tải cờ | `verification/hosted-dependencies.md` | Rust không tải cờ **(chỉ đọc code)**; đề xuất chưa duyệt. |
| 51 | meetings (E8) [đang có người làm] | T | `server/meetings/routes.ts:56` | không có | `2026-12-24-e1-e8/README.md` | |
| 52 | data-workspace (E9) | P | `server/data/routes.ts:21` | `data.rs`, `data/tools.rs:188` | `2026-12-24-wiring/data-green.log` (12/0); `2026-12-24-e9-charts/checks.txt` | Chỉ có trong bản `--features data` (`Cargo.toml:13`). Excel, SQLite, URL tạm chặn (quyết định 24/12). `status` inventory cũ (vẫn ghi `data_load` trả lỗi). |
| 53 | skill-burgers (E4) [đang có người làm] | P | `server/skill-burger/routes.ts:22` | `skill_burger/runner.rs`, `edit.rs`; `harness_mcp/agents_call.rs:2124-2321` | `2026-12-24-e4-skills-memory/skill-burger-*-node.json` (oracle, không log) | `run_workflow` bị từ chối (registry dòng 168); `/api/skill-burgers*` không có. `status` inventory cũ. |
| 54 | sentinel (E2) | P | `server/cli.ts:975`, `server/sentinel/store.ts:9-10` | `sentinel.rs`, `main.rs:38` | `2026-12-25-e2-automation/final-sentinel.log` (4/0) | `--check-install` báo lỗi vì Rust không cài lịch. `status` inventory cũ ("No Rust implementation"). |
| 55 | org-library (E5) | T | `electron/org-library.mjs:11` | không có | không có | Bridge "organization library" còn Gap. |

## 3. Có trong Node đã ghim mà không nhóm nào nhắc

Bộ kiểm kê ép phủ route, handler, bridge (mức namespace), CLI, MCP stdio, config, biến `OMB_`, file dữ liệu ghép bằng tên hằng chuỗi, driver. Những thứ sau lọt qua:

| Thứ | Bằng chứng | Đề xuất |
| --- | --- | --- |
| `relay/` (27 file, có `relay/rust`) và `connector/` (40 file, có `connector/rust`) | `git ls-tree 7e949472 -- relay connector`; 0 lần xuất hiện trong inventory | Thêm nhóm hoặc trường cho `omb-relay`, `omb-connector` theo quyết định kiến trúc (dùng crate upstream sau khi kiểm parity), gắn vào C2. |
| Thư mục `server/` không file nào được trích và không được nhắc: `doctor` (18), `decider` (17), `tts` (17), `bot-link` (12), `phones` (10), `app-settings`, `cloud-browser`, `pages`, `icloud-calendar`, `board`, `engine-homes`, `phone-screen`, `usage-trace`, `burst`, `extractor`, `platform`, `skill-ownership`, `local-apps` | đếm bằng `git ls-tree` so với `sources`/`callers`/`acceptanceTests` | Gắn vào nhóm tương ứng (`decider`→chat-turns, `usage-trace`→usage-accounting, `phone-screen`→mobile-direct, `engine-homes`→engine-adapters, `doctor`→cli-and-packaging, `bot-link`→compute-placement-and-moves…). |
| `packages/mausbot-sdk` (gói SDK phát hành), `skills/` (13 skill đóng gói), `native/` (43), `apps/docs` | như trên | `skills/` cần có chủ trong E4; `native/` thuộc kế hoạch desktop; `mausbot-sdk` cần quyết định. |
| File dữ liệu ghép qua hằng hoặc biến, test không thấy: `issues.jsonl`, `state.json` (`server/sentinel/store.ts:9-10`), `doctor-state.json`, `icloud-calendar.json.enc`, `usage-traces` | test chỉ tìm `join(DATA_DIR, "literal"` | Ghi các tên này vào `durableFiles`; mở rộng test cho `join(…, CONST)` khi cần. |
| Đích mạng | 510 host `https://` trong mã sản phẩm, chỉ 11 có tên trong `hosted-dependencies.md` hay inventory. Host nhà cung cấp chưa có tên trong `hosted-dependencies.md`: `docs/dashboard/backend/connect.composio.dev`, `docs.openmausbot.com`, `omb-cloud-staging.fly.dev`, `omb-u-1.fly.dev`, `test.checkout.dodopayments.com`; `raw.githubusercontent.com` chỉ được tả chung ("GitHub repo", mục D) dù 10 file dùng nó, gồm `server/thread-rows/flag.ts` và `server/model-manifest/manifest.ts` | Đã thêm `contracts.networkHosts` cho 21 host nhà cung cấp và test bắt thiếu. Host API của provider người dùng chọn (`api.openai.com`…) chưa phân loại. |
| Bridge desktop chỉ kiểm theo namespace | test so `paths.map(p => p.split(".")[0])` | Một phương thức mới trong namespace cũ không bị bắt; cân nhắc so cả `paths`. |
| Công cụ MCP của agents (`list_bots`, `coordinate_bots`…) | test chỉ đọc `scripts/mcp-server.ts` | Thêm danh sách công cụ agents từ nguồn Node vào inventory. |

## 4. Các dòng còn mở trong `deviation-registry.md`

Đã kiểm bằng `registry.mjs` (tên test có tồn tại không, kết quả ở `registry-check.json`) và `latest.mjs` (log mới nhất được trích, `registry-latest.txt`). Dòng "Fixed/Verified/Closed/Deliberate" chỉ kiểm tên test; mọi tên test được trích đều tìm thấy, trừ các chỗ ghi dưới đây.

| Dòng | Mục | Còn đúng? | Test nêu tên | Log mới nhất |
| --- | --- | --- | --- | --- |
| 13 | #9726 đọc `.env` dự án khác | Đúng: `engine/seatbelt.rs` không được gọi (`engine.rs:31` chỉ khai báo) | `engine::seatbelt` có 9 test (`backend/rust/src/engine/seatbelt.rs:112-205`) | `2026-12-22-seatbelt-launcher/green.log` cargo 9/0; mutant 4/5 và 8/1 bị bắt |
| 17 | EPERM tính là đã mất | Đúng (giống Node) | `a_group_nobody_here_can_signal_counts_as_gone` có trong `engine/probe_process.rs` | không trích log |
| 18 | Rollback sau khi tắt giữa lượt | Loại "Gate" mâu thuẫn với ghi chú "no longer blocks release" | có trong `state-sequences.test.mjs` | không trích log |
| 19 | PID tái dùng trên macOS | Đúng (giới hạn đã biết) | `verification/state-invariants.md` | — |
| 22 | Token Google dính sau shape khác | Có thể đã cũ: `upstream_redaction_gaps.rs:187` `a_google_access_token_behind_another_key_is_masked` phủ `glpat-`, `xai-`, nhưng không phủ `sk-proj-` của ví dụ **(chỉ đọc code)** | ghi "none" | `2026-12-20-redaction-mutation/` không có dòng tổng kết test |
| 32 | Nhãn Stop trên Android 3.0.2 | Đúng (chưa thử lại máy thật) | có | `2026-12-19-parity/phone-stop-native2.log` 1/0 |
| 36 | Tạo bot desktop | Đúng | có | `2026-12-20-create-search/combined-release.log` 5/0 |
| 40 | Công cụ agents chưa port | Đúng | 19 tên file `coordinate-*` đều có | `2026-12-25-handoff-files/repeat-new-tests.log` 95/0; `existing-suites.log` 276/5 (README cùng thư mục giải thích) |
| 41 | MCP lệnh không thử nền | Đúng **(chỉ đọc code)** | `a bot that arrives…` có | — |
| 42 | Lịch sử: fork phụ, fork phòng, xem trước | Đúng | `history` có | `2026-12-22-history/history-full.log` 22/0 |
| 47, 66 | MCP phone/data, tích hợp dispatch | Đúng | có | `2026-12-22-startup-writes-full-run/full-after.log` 316/6 (6 lỗi đã giải thích ở R1) |
| 49 | Steer: tính năng Node chưa port | Đúng | "none"; các tên trong ô là định danh Node | — |
| 54, 56, 63 | Engine ấm, deny list, `commandAllowlist` | Đúng **(chỉ đọc code)** | 54: hai test so một phần; 56: `a_deny_rule_that_may_cover_ask_user_keeps_ask_user_question` có (`tests/claude_invocation.rs`); 63: không có | — |
| 77, 78 | `google-token`, `own-files-dotdot` | Hành vi đúng nhưng **tên ca không tồn tại**: trong `conversation-writes.test.mjs:339-389` ca tên `token` và `climb` | xem cột trước | — |
| 82, 85 | Chuyển bot, `botLink`/`botMove`/`move` | Đúng; `paired` còn đỏ | 84/86 tên có (2 tên còn lại là biến môi trường) | `2026-12-24-move-routes/*-green.log` đều 0 fail |
| 84 | Room steer #10156 | Đúng | có | — |
| 86–88 | Codex | Đúng | `codex-driver` có | `2026-12-25-codex-driver/` chỉ có `.txt`/`.json`, không có `.log` |
| 89, 93, 136 | Frame khởi động của engine khác | Đúng | tên test dạng mẫu có trong `verification/startup-catalog-replay.test.mjs:368,414,462,953` | `2026-12-22-startup-frames-every-refresh/cargo-test.log` 504/0, `green-startup-file.log` 45/0 |
| 94, 95, 96 | Khả năng settings, memory gate, iCloud | Đúng | có | `2026-12-22-linux-thread-default/` |
| 104–121 | 17 bridge desktop và yêu cầu từ server | Đúng | sinh từ `RUST_MISSING_BRIDGES` trong `electron/rust-server-child.mjs`; đủ 17 khóa | `2026-12-17-p0/` |
| 122, 123 | Thư mục dữ liệu mới, điền model | Đúng; ghi chú tự nhận danh sách file cần kiểm lại với `src/workspace/projection/startup.rs` | có | `full-after.log` 316/6 |
| 124, 127, 128, 130, 138–140 | Format 2, read mark, metadata, tạo task, snapshot | Đúng | có | log `2026-12-20-*` đều xanh ở bản phát hành |
| 131 | Sao lưu mã hóa | Loại "Gap" trong khi nội dung gần như đã port; còn hồ sơ trình duyệt và 128 MiB | có | `2026-12-23-workspace-restore/20-green-hold-jobs-parts.log` 13/0 |
| 141, 143 | `/api/instances` Claude, shell route cố định | Đúng | có | — |
| 144, 145 | Routines, webhooks: giữ nhưng không chạy | Đúng | có (`routines-crud`, `webhooks`) | `2026-12-25-e2-automation/final-*.log` đều 0 fail |
| 150 | Lưu giới hạn trên config hỏng | Đúng | `a_settings_file_that_cannot_be_read_is_left_as_it_is` có (`workspace/usage.rs`) | — |
| 151, 153, 154 | Admin routes, xóa bot, journal | Đúng | có | `2026-12-24-e1-e8/differential.log` 33/2 (README giải thích lần đầu lỗi), `diagnostics-rerun.log` 2/0 |
| 156, 159–162, 165, 167, 168, 170, 172 | Phòng ban, Data, bộ nhớ, skill, Skill Burger, move memory | Đúng | có hoặc ghi rõ không có | `2026-12-24-wiring/` xanh; `2026-12-25-skills-wiring/` và `2026-12-24-move-memory/` không có `.log` |

## 5. Tài liệu và bằng chứng lệch nhau

**Ghi đã xong hoặc đã kiểm nhưng bằng chứng chưa đủ**

- F3 `[x]` (`tasks/rust-execution-2026-12-21.md:181-185`): `2026-12-24-f3-enterprise/` chỉ có README tóm tắt ("3 pass", "19 pass", "30 pass"), không có log thô.
- Registry dòng 90 "Verified on macOS" và dòng 91: dựa trên `2026-12-25-startup-stream/README.md`, thư mục không có log.
- Registry dòng 92: log xanh WebSocket "7 of 7, five runs" không được commit; chỉ có log đỏ và `green-hermes-never-answers.log`.
- Registry dòng 132 "Verified" nhưng ô test ghi "audit, not a committed test".
- Kế hoạch P1 dòng 38 ghi bộ kiểm kê "báo lỗi khi đổi tên một module": chỉ đúng cho module phía Node; phía Rust không được kiểm trước bản này (mục 6).
- `verification/inventory-audit.md` dòng 7: "Outbound destinations are already covered by `verification/hosted-dependencies.md`" không còn đúng (mục 3).
- `2026-12-23-e5-community-packages/final-gate.log`: 10 test cargo lỗi do thiếu nguồn Node, README không nhắc.

**Có bằng chứng nhưng tài liệu ghi chưa có** (`status` trong `upstream-features.json`):

| Nhóm | `status` hiện ghi | Bằng chứng có ở commit đã kiểm |
| --- | --- | --- |
| sentinel | "No Rust implementation, and no committed tests or baselines." | `backend/rust/src/sentinel.rs`, `tests/differential/sentinel.test.mjs`, `final-sentinel.log` 4/0 |
| routines | "/api/routines is a fixed-answer shell route" | `workspace/routines.rs:38`, `final-routines-crud.log` 3/0 |
| webhooks | "Pinned entry points and tests identified" | `webhooks.rs`, `final-webhooks.log` 3/0 |
| workspace-backup | "Upstream evidence identified" | `2026-12-23-workspace-restore/` |
| skills-and-tools, agent-memory | chỉ nhắc `OMB_MCP_SIGN_IN_KEY` / "Production acceptance evidence is open" | `2026-12-24-wiring/` skills 12/0, memory 10/0 |
| skill-burgers | "No Rust implementation" | `backend/rust/src/skill_burger/runner.rs` (52 KB), `edit.rs`, harness routes |
| cache-administration, performance-diagnostics, announcements | "Worktree prototype preserved" | gắn vào server, `2026-12-22-admin-routes/`, `2026-12-24-e1-e8/` |
| workspace-appearance, usage-accounting | "Production acceptance evidence is open" | `2026-12-24-e10-usage/differential.log` 27/0 |
| community-packages | không trích `2026-12-23-e5-community-packages/` | c1–c3 xanh |
| data-workspace | "`data_load`, `data_show`, `data_export` return a tool error" | `data/tools.rs:95-188` có ba công cụ; registry dòng 157 coi `data_load` đã port |

Kế hoạch thực thi cũng không trích bằng chứng của E5 (`2026-12-23-e5-community-packages/`), E8 (`2026-12-24-e1-e8/`) và E10 (`2026-12-24-e10-themes/`, `2026-12-24-e10-usage/`).

## 6. Thử thay đổi để xem bộ kiểm kê có bắt được không

Chạy trong worktree tạm `.worktrees/p1-mutants` (detached ở commit đã kiểm), mỗi thay đổi một lần rồi hoàn lại; worktree đã được xóa. Script: `mutate.sh`. Log: `mutants/`. "old" là test ở commit đã kiểm, "new" là test của commit này.

| Thay đổi | old | new |
| --- | --- | --- |
| Không đổi gì (`none-*.log`) | 0 fail | 0 fail |
| Bỏ `server/routes/routines.ts` khỏi `sources` của routines | bắt (1 fail) | bắt (1) |
| Đổi tên đường dẫn đó thành `server/routes/routine.ts` trong inventory | bắt (2) | bắt (2) |
| Bỏ lệnh `sentinel` khỏi `serverCommands` của inventory | bắt (1) | bắt (1) |
| Bỏ module Rust: xóa `pub mod sentinel;` trong `lib.rs` | **không bắt** (0) | bắt (1) |
| Bỏ module Rust: xóa file `workspace/routines.rs` | **không bắt** (0) | bắt (1) |
| Đổi tên route Rust `/api/routines` → `/api/routine` | **không bắt** (0) | bắt (1) |
| Đổi tên route Rust `/api/caches/clear` → `/api/caches/wipe` | **không bắt** (0) | bắt (1) |
| Bỏ lệnh CLI Rust: `OsStr::new("sentinel")` → `"sentinal"` trong `main.rs` | **không bắt** (0) | bắt (1) |
| Bỏ host `us.i.posthog.com` khỏi inventory (chỉ có ở new) | — | bắt (1) |

Đã bổ sung:

- `upstream-features.json`: trường `rust` cho 46 nhóm (`routes`: 289 cặp route và file Rust khai báo nó; `modules`: module Rust của nhóm; `commands`: lệnh `omb-backend`), sinh bởi `annotate.mjs` từ `matrix.json`; `contracts.networkHosts` cho 21 host nhà cung cấp ở 6 nhóm. Không đổi `status`, `disposition` hay dòng nào khác.
- `upstream.test.mjs`: test "the Rust routes, commands and modules the inventory names are still in the Rust product code" (chỉ đọc phần code ngoài `#[cfg(test)] mod … {}`) và test "every vendor-run host in pinned product code is named by one inventory row".
- Giới hạn: `rust.routes` chứng minh file đó còn nêu chuỗi route, không chứng minh route được phục vụ. Route Rust mới không thuộc nhóm nào chưa bị bắt. Host ghép bằng template (`relay${n}.openmausbot.com`) không được thấy.

Kết quả trên commit cuối (`upstream-test-final.log`): `node --test verification/upstream.test.mjs` 12 pass, 0 fail, 1 skip (test MCP stdio cần `verification/with-upstream.mjs`, chạy lần cuối 22/12: `2026-12-22-mcp-stdio-7e949472/upstream-mcp-stdio.log`).

## 7. Việc còn lại để đóng 35 mục

Ở commit đã kiểm, 34/35 mục còn mở; chỉ F3 đã đóng. Xếp theo phụ thuộc; **‖** là làm song song được; **[chủ dự án]** là chỉ chủ dự án làm được hoặc quyết được.

**Tầng 0: quyết định và tài nguyên [chủ dự án]**

1. Duyệt và đóng P1 dựa trên báo cáo này; quyết các đề xuất ở mục 8.
2. Review độc lập các dòng "Blocks enabling" của registry (cột "Reviewed by").
3. Tài khoản Claude thử, allowlist mạng và Keychain cho D1; tài khoản thử từng provider cho R4.
4. Điện thoại thật (P2, phần máy thật của C1), máy Windows, chứng chỉ ký Apple (F4).
5. Quyết định còn chờ: nội dung báo cáo hiệu năng Rust (E1), mức quyền sau #9726, Composio broker, `model-catalog-feeds`, `remote-storage-flag`, `community-publishing`, đường push cho app phát hành (C2), `packages/mausbot-sdk`, P3 (workload, ngưỡng, số mẫu).

**Tầng 1: không phụ thuộc lượt bot ‖ (làm song song ngay)**

- P0 phần fixture HTTP/SSE/SQLite còn thiếu; P1 bổ sung inventory theo mục 3.
- A1 Linux, model gói ChatGPT, Codex theo instance.
- B2 Windows: bỏ `#[cfg(unix)]` cho `workspace`, `workspace_lease`, `standalone_sessions`… (điều kiện của mọi phần Windows ở F4, R3, R4).
- E1 (sau quyết định ở tầng 0), E5, E9 (nối bản mặc định hay giữ cờ `data`), E10, F2 phần còn lại.
- F4: port CLI (`setup/start/serve/pair/sessions/devices/status/login/logout/access/service/browser/fleet/config/account` và động từ headless) vì không còn chạy Node; rà engine, MCP, helper gọi node/npm/npx.
- C2 [đang có người làm] relay tự quản, F1 [đang có người làm] Linux, cài đặt, nâng cấp.
- Cập nhật `status` inventory và tài liệu theo mục 5 (P1).

**Tầng 2: điểm vào chạy lượt và sandbox (tuần tự)**

1. D1: nối `engine/seatbelt.rs` vào dispatch, broker credential, 12 tình huống #9726 (cần tài nguyên tầng 0 mục 3).
2. Điểm vào chạy lượt production dùng chung (B3, A1, A2 cùng cần), rồi D2 production.
3. A2 [đang có người làm]: nối Codex vào hội thoại, các provider tiếp theo bằng CLI giả.

**Tầng 3: sau tầng 2 ‖**

- B3 [đang có người làm] `botLink` gọi đi, `botMove` có lịch, `move` → `paired` xanh.
- B1 phần model khác Claude, B4 [đang có người làm] phần còn lại, D3 [đang có người làm] công cụ đọc ghi, cổng Bot API.
- E2 bộ hẹn giờ và chạy webhook, E3 [đang có người làm], E4 [đang có người làm] `run_workflow`, E6 [đang có người làm], E7, E8 [đang có người làm].
- C1 phần máy thật cần P2.

**Tầng 4: tích hợp và phát hành (tuần tự)**

R1 chạy liên tục suốt các tầng → R2 ứng viên tích hợp (cần mọi gói A–F) → R3 rollback trên gói cuối → P2, P3 trên ứng viên [chủ dự án: thiết bị, workload] → R4 nghiệm thu macOS rồi Windows [chủ dự án: máy, tài khoản] → R5 34 bot → R6 desktop [chủ dự án ủy quyền].

## 8. Đề xuất sửa ở file goal này không được sửa

- `verification/deviation-registry.md` dòng 18: đổi loại "Gate" thành "Accepted (was Gate)" và chuyển xuống "Gaps to close" hoặc "Deliberate deviations", vì ghi chú nói không còn chặn phát hành.
- Dòng 77: đổi "same test (`google-token`)" thành "same test (case `token`)"; dòng 78: đổi `own-files-dotdot` thành "case `climb`" (`conversation-writes.test.mjs:339-389`).
- Dòng 22: ghi `a_google_access_token_behind_another_key_is_masked` (`upstream_redaction_gaps.rs:187`) làm test liên quan và nói rõ `sk-proj-` chưa được phủ, hoặc thêm `sk-proj-…` vào tập `behind` nếu đã sửa.
- Dòng 131: cân nhắc đổi loại "Gap" thành "Partial".
- Dòng 90–92: commit log thô của các lần chạy xanh, hoặc ghi rõ "chỉ có tóm tắt".
- `tasks/rust-execution-2026-12-21.md` dòng 38: thêm "phía Rust: bắt từ `2026-12-25-p1-inventory`"; mục E5, E8, E10: trích `2026-12-23-e5-community-packages/`, `2026-12-24-e1-e8/`, `2026-12-24-e10-usage/`.
- F4 hoặc một mục mới: ghi rõ việc port CLI và động từ headless sang Rust.
- `verification/inventory-audit.md` dòng 7: bỏ câu nói đích mạng đã được phủ hết, trỏ tới mục 3 của báo cáo này.
- `verification/hosted-dependencies.md`: thêm tên các host ở mục 3.

## 9. Tái tạo

Từ gốc repo ở commit đã kiểm (thư mục này dùng đường dẫn tương đối):

```sh
D=verification/baselines/2026-12-25-p1-inventory
node $D/matrix.mjs . > $D/matrix.json          # Node đã ghim so với chuỗi trong backend/rust/src
node $D/registry.mjs . > $D/registry-check.json # tên test trong registry có tồn tại không
node $D/latest.mjs . > $D/registry-latest.txt   # log mới nhất của từng dòng còn mở
node $D/annotate.mjs . $D/matrix.json           # sinh trường rust và networkHosts
node --test verification/upstream.test.mjs
# Thử thay đổi: worktree tạm ở commit đã kiểm, thư mục chứa upstream.test.mjs và upstream-features.json mới
$D/mutate.sh <worktree tạm> $D/mutants <thư mục chứa hai file mới>
```
