# C1 · Allowlist route và lọc trường cho điện thoại

So Companion của Rust (`backend/rust/src/companion/direct/origin.rs`, hàm `authorize_locked` và `host_only`) với Companion Node mốc 0.1.213 (commit `7e949472`: `companion/src/routes.ts`, `proxy.ts`, `wire.ts`, `json-scrub.ts`, `harness-notice.ts`). Quy tắc: Rust không bao giờ cho điện thoại tới chỗ Node từ chối. Route Node cho mà Rust chưa phục vụ là Gap, ghi theo mục đang giữ nó.

Bài Rust giữ bảng này: `every_pinned_companion_route_is_open_refused_or_a_recorded_gap` trong `origin.rs` (398 request sau khi gộp phone-routes với D1: mẫu cho đủ 246 mục `ALLOWED` cùng các request Node từ chối). Phán quyết Node của từng request đã chạy lại bằng chính `denyReason` của `routes.ts` mốc 0.1.213: 0 lệch (110 mở, 157 Gap, 131 bị từ chối).

Phần phone-routes (2026-12-25, nhánh `rust/team2-phone-routes`) mở thêm cho điện thoại các mục B4, E2, E10, E1; chi tiết và Gap ở [`../2026-12-25-phone-routes/README.md`](../2026-12-25-phone-routes/README.md). Code đã viết, **chưa so với Node**.

## Tóm tắt

| Nhóm | Số mục `ALLOWED` |
|---|---|
| same (Rust mở như Node) | 46 |
| added (C1: 9, phone-routes: 27, D1: 13) | 49 |
| một phần (Rust hẹp hơn ở một nửa mẫu) | 2 |
| Gap (Rust chưa có route) | 149 |
| **Tổng** | **246** |
| Rust mở mà Node không có | **0** |

Gap theo mục (gồm 2 mục một phần): A2 10, B1 7, B3 18, B4 2, D2 10, D3 10, E2 7, E3 8, E4 23, E5 7, E6 15, E7 19, E8 12, E9 3. D1, E1 và E10 không còn Gap ở cửa Companion.

## Sửa trong C1

| Sửa | Node | Trước | Sau |
|---|---|---|---|
| `PATCH /api/config` | không có trong `ALLOWED`; `EXPLAINED` `^\/api\/config$` → 403 "this setting is changed on your computer" (`routes.ts` dòng 88–90, 508) | Rust mở (`Route::Compat`), handler nhận khóa API và ảnh hồ sơ | 403 cùng câu Node. **Rust rộng hơn Node: đã thu hẹp.** |
| Câu từ chối `/api/config` (method khác GET, PUT), họ `/api/connectors`, `/api/routines` | `EXPLAINED` (`routes.ts` dòng 508, 515, 517–520) | 404 "no route" | 403 cùng câu Node, cùng thứ tự `EXPLAINED` |
| `GET/PUT/DELETE /api/push/device`, `PUT /api/push/presence` | `routes.ts` dòng 402–405 | 404 dù handler Rust đã có (`workspace/phone_push.rs`) | `Route::Compat`, mang `CompanionRead` + `CompanionDevice` như `/api/push/activity` |
| `PUT/GET/DELETE /api/phones/self`, `GET /api/phones/self/jobs`, `POST /api/phones/self/jobs/[\w-]+/(lease\|result)` | `routes.ts` dòng 396–400 | 404 | `Route::Compat` như trên; handler do phần `/api/phones/self*` của C1 thêm |
| Lọc trường ở cửa Companion | `proxy.ts` lọc mọi trả lời JSON và từng `data:` của SSE (`wire.ts` `scrub`, `createSseScrubber`) | Rust chỉ lọc trong từng handler | Lọc thêm ở cửa (`origin/withheld.rs`), xem phần dưới |

## Bảng đủ 246 mục `ALLOWED`

Cột Rust ghi nhánh `Route` trong `authorize_locked`. "404/403 (no arm)": Rust không có nhánh, trả 404, hoặc 403 nếu đường dẫn thuộc một họ `EXPLAINED`.

| # | Method | Node pattern | Rust | Status |
|---|---|---|---|---|
| 1 | GET | `/^\/api\/config$/` | open: `Route::Compat` | same |
| 2 | PUT | `/^\/api\/config$/` | open: `Route::Compat` | same |
| 3 | POST | `/^\/api\/keys\/test$/` | 404/403 (no arm) | Gap (A2) |
| 4 | GET | `/^\/api\/events$/` | open: `Route::Read` | same |
| 5 | GET | `/^\/api\/instances$/` | open: `Route::Compat` | same |
| 6 | POST | `/^\/api\/instances\/(?!\.+\/)[\w.-]+\/claude-update$/` | 404/403 (no arm) | Gap (A2) |
| 7 | POST | `/^\/api\/instances\/(?!\.+\/)[\w.-]+\/install$/` | 404/403 (no arm) | Gap (A2) |
| 8 | POST | `/^\/api\/instances\/(?!\.+\/)[\w.-]+\/auth\/(?:start\|complete\|cancel\|sign-out)$/` | 404/403 (no arm) | Gap (A2) |
| 9 | GET | `/^\/api\/instances\/(?!\.+\/)[\w.-]+\/auth\/status$/` | 404/403 (no arm) | Gap (A2) |
| 10 | GET | `/^\/api\/instances\/(?:hidden\|ollama)$/` | Compat (partial) | same for `hidden`; `ollama` Gap (A2) |
| 11 | POST | `/^\/api\/instances\/(?:claude-accounts\|chatgpt-accounts\|antigravity-accounts\|openai-compat\|claude-endpoint\|codex-endpoint\|claude-bedrock)$/` | 404/403 (no arm) | Gap (A2) |
| 12 | PATCH | `/^\/api\/instances\/(?!\.+\/)[\w.-]+\/(?:claude-endpoint\|codex-endpoint\|claude-bedrock)$/` | 404/403 (no arm) | Gap (A2) |
| 13 | PATCH | `/^\/api\/instances\/(?!\.+$)[\w.-]+$/` | 404/403 (no arm) | Gap (A2) |
| 14 | DELETE | `/^\/api\/instances\/(?!\.+$)[\w.-]+$/` | 404/403 (no arm) | Gap (A2) |
| 15 | GET | `/^\/api\/team-map$/` | 404/403 (no arm) | Gap (E3) |
| 16 | GET | `/^\/api\/companion\/endpoints$/` | open: `Route::Endpoints` | same |
| 17 | GET | `/^\/api\/bots$/` | open: `Route::Read` | same |
| 18 | POST | `/^\/api\/bots$/` | 404/403 (no arm) | Gap (B3) |
| 19 | GET | `/^\/api\/bot-presets$/` | 404/403 (no arm) | Gap (B3) |
| 20 | PATCH | `/^\/api\/bots\/[\w-]+$/` | 404/403 (no arm) | Gap (B3) |
| 21 | DELETE | `/^\/api\/bots\/[\w-]+$/` | 404/403 (no arm) | Gap (B3) |
| 22 | PUT | `/^\/api\/bots\/order$/` | 404/403 (no arm) | Gap (B3) |
| 23 | POST | `/^\/api\/sidebar-sections$/` | 404/403 (no arm) | Gap (B3) |
| 24 | PATCH | `/^\/api\/sidebar-sections$/` | 404/403 (no arm) | Gap (B3) |
| 25 | PUT | `/^\/api\/sidebar-sections\/order$/` | 404/403 (no arm) | Gap (B3) |
| 26 | POST | `/^\/api\/bots\/[\w-]+\/messages$/` | open: `Route::Send` | same |
| 27 | POST | `/^\/api\/suggested-reply$/` | 404/403 (no arm) | Gap (D2) |
| 28 | GET | `/^\/api\/suggested-reply$/` | 404/403 (no arm) | Gap (D2) |
| 29 | PATCH | `/^\/api\/bots\/[\w-]+\/cards\/[\w-]+$/` | 404/403 (no arm) | Gap (D2) |
| 30 | POST | `/^\/api\/bots\/[\w-]+\/respond$/` | open: `Route::Approval` | same |
| 31 | POST | `/^\/api\/bots\/[\w-]+\/interrupt$/` | open: `Route::Stop` | same |
| 32 | GET | `/^\/api\/bursts\/[\w-]+$/` | 404/403 (no arm) | Gap (D2) |
| 33 | POST | `/^\/api\/bursts\/[\w-]+\/(?:run\|cancel\|retry\|edit)$/` | 404/403 (no arm) | Gap (D2) |
| 34 | POST | `/^\/api\/check-backs\/[\w-]+\/cancel$/` | 404/403 (no arm) | Gap (D2) |
| 35 | DELETE | `/^\/api\/bots\/[\w-]+\/saved-steps\/[\w-]+$/` | 404/403 (no arm) | Gap (E4) |
| 36 | POST | `/^\/api\/email-draft$/` | 404/403 (no arm) | Gap (E7) |
| 37 | POST | `/^\/api\/draft-block$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 38 | POST | `/^\/api\/bots\/[\w-]+\/turns\/[\w-]+\/put-back-files$/` | 404/403 (no arm) | Gap (D2) |
| 39 | DELETE | `/^\/api\/bots\/[\w-]+\/queue\/[\w-]+$/` | open: `Route::Queue` | same |
| 40 | POST | `/^\/api\/bots\/[\w-]+\/queue\/[\w-]+\/steer$/` | open: `Route::Queue` | same |
| 41 | POST | `/^\/api\/bots\/[\w-]+\/read$/` | open: `Route::ThreadRead` | same |
| 42 | POST | `/^\/api\/bots\/[\w-]+\/always-allow$/` | 404/403 (no arm) | Gap (D2) |
| 43 | POST | `/^\/api\/bots\/[\w-]+\/messages\/[\w-]+\/edit$/` | open: `Route::Edit` | same |
| 44 | POST | `/^\/api\/bots\/[\w-]+\/secret-cards\/[\w-]+\/provide$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 45 | POST | `/^\/api\/bots\/[\w-]+\/secret-cards\/[\w-]+\/save$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 46 | POST | `/^\/api\/bots\/[\w-]+\/active-branch$/` | open: `Route::Branch` | same |
| 47 | POST | `/^\/api\/bots\/[\w-]+\/compact$/` | 404/403 (no arm) | Gap (D2) |
| 48 | POST | `/^\/api\/bots\/[\w-]+\/context$/` | 404/403 (no arm) | Gap (D2) |
| 49 | POST | `/^\/api\/bots\/[\w-]+\/start-fresh$/` | 404/403 (no arm) | Gap (B1) |
| 50 | POST | `/^\/api\/bots\/[\w-]+\/projects$/` | 404/403 (no arm) | Gap (B1) |
| 51 | PATCH | `/^\/api\/bots\/[\w-]+\/projects\/[\w-]+$/` | 404/403 (no arm) | Gap (B1) |
| 52 | DELETE | `/^\/api\/bots\/[\w-]+\/projects\/[\w-]+$/` | 404/403 (no arm) | Gap (B1) |
| 53 | POST | `/^\/api\/bots\/[\w-]+\/setup-request$/` | 404/403 (no arm) | Gap (B3) |
| 54 | DELETE | `/^\/api\/bots\/[\w-]+\/setup-request$/` | 404/403 (no arm) | Gap (B3) |
| 55 | POST | `/^\/api\/bots\/[\w-]+\/tasks$/` | open: `Route::RoomTask` | same |
| 56 | POST | `/^\/api\/bots\/[\w-]+\/tasks\/[\w-]+$/` | 404/403 (no arm) | Gap (B1) |
| 57 | PATCH | `/^\/api\/bots\/[\w-]+\/tasks\/[\w-]+$/` | open: `Route::ThreadMetadata` | same |
| 58 | DELETE | `/^\/api\/bots\/[\w-]+\/tasks\/[\w-]+$/` | 404/403 (no arm) | Gap (B1) |
| 59 | POST | `/^\/api\/bots\/[\w-]+\/tasks\/[\w-]+\/forks$/` | open: `Route::Compat` | added (phone-routes) |
| 60 | POST | `/^\/api\/bots\/[\w-]+\/tasks\/[\w-]+\/title$/` | open: `Route::Compat`; handler trả 404 như Node, bước sinh tên cần model nên 501 | added (phone-routes), sinh tên: Gap (A2) |
| 61 | POST | `/^\/api\/side-question$/` | 404/403 (no arm) | Gap (B4) |
| 62 | DELETE | `/^\/api\/side-question\/[\w-]+$/` | 404/403 (no arm) | Gap (B4) |
| 63 | GET | `/^\/api\/bots\/[\w-]+\/overview$/` | 404/403 (no arm) | Gap (B3) |
| 64 | GET | `/^\/api\/bots\/[\w-]+\/memory\/capacity$/` | 404/403 (no arm) | Gap (E4) |
| 65 | GET | `/^\/api\/bots\/[\w-]+\/memory\/upkeep$/` | 404/403 (no arm) | Gap (E4) |
| 66 | GET | `/^\/api\/bots\/[\w-]+\/memory$/` | 404/403 (no arm) | Gap (E4) |
| 67 | GET | `/^\/api\/bots\/[\w-]+\/memory\/file$/` | 404/403 (no arm) | Gap (E4) |
| 68 | PUT | `/^\/api\/bots\/[\w-]+\/memory\/file$/` | 404/403 (no arm) | Gap (E4) |
| 69 | GET | `/^\/api\/bots\/[\w-]+\/memory\/journal$/` | 404/403 (no arm) | Gap (E4) |
| 70 | POST | `/^\/api\/bots\/[\w-]+\/memory\/journal\/[\w-]+\/revert$/` | 404/403 (no arm) | Gap (E4) |
| 71 | GET | `/^\/api\/bots\/[\w-]+\/command-allowlist$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 72 | POST | `/^\/api\/bots\/[\w-]+\/command-allowlist$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 73 | DELETE | `/^\/api\/bots\/[\w-]+\/command-allowlist\/[\w-]+$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 74 | GET | `/^\/api\/bots\/[\w-]+\/activity$/` | 404/403 (no arm) | Gap (B3) |
| 75 | GET | `/^\/api\/bots\/[\w-]+\/mcp-servers$/` | 404/403 (no arm) | Gap (D3) |
| 76 | GET | `/^\/api\/mcp\/servers$/` | 404/403 (no arm) | Gap (D3) |
| 77 | POST | `/^\/api\/mcp\/servers$/` | 404/403 (no arm) | Gap (D3) |
| 78 | PATCH | `/^\/api\/mcp\/servers\/[a-z][a-z0-9_-]{0,31}$/` | 404/403 (no arm) | Gap (D3) |
| 79 | POST | `/^\/api\/mcp\/servers\/[a-z][a-z0-9_-]{0,31}\/(?:test\|sign-in)$/` | 404/403 (no arm) | Gap (D3) |
| 80 | GET | `/^\/api\/mcp\/servers\/[a-z][a-z0-9_-]{0,31}\/sign-in\/[0-9a-f-]{36}$/` | 404/403 (no arm) | Gap (D3) |
| 81 | POST | `/^\/api\/mcp\/servers\/[a-z][a-z0-9_-]{0,31}\/sign-in\/[0-9a-f-]{36}$/` | 404/403 (no arm) | Gap (D3) |
| 82 | GET | `/^\/api\/bots\/[\w-]+\/skills$/` | 404/403 (no arm) | Gap (E4) |
| 83 | POST | `/^\/api\/bots\/[\w-]+\/skills$/` | 404/403 (no arm) | Gap (E4) |
| 84 | PATCH | `/^\/api\/bots\/[\w-]+\/skills\/[\w-]+$/` | 404/403 (no arm) | Gap (E4) |
| 85 | DELETE | `/^\/api\/bots\/[\w-]+\/skills\/[\w-]+$/` | 404/403 (no arm) | Gap (E4) |
| 86 | POST | `/^\/api\/bots\/[\w-]+\/skill-template$/` | 404/403 (no arm) | Gap (E4) |
| 87 | GET | `/^\/api\/bots\/[\w-]+\/history$/` | 404/403 (no arm) | Gap (B3) |
| 88 | POST | `/^\/api\/bots\/[\w-]+\/history\/rollback$/` | 404/403 (no arm) | Gap (B3) |
| 89 | GET | `/^\/api\/bots\/[\w-]+\/slack-management$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 90 | GET | `/^\/api\/connectors\/composio-users$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 91 | POST | `/^\/api\/connectors\/composio-users$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 92 | POST | `/^\/api\/connectors\/composio-users\/refresh$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 93 | GET | `/^\/api\/connectors\/composio-users\/organizations$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 94 | POST | `/^\/api\/connectors\/composio-users\/organizations$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 95 | GET | `/^\/api\/computers\/vps$/` | 404/403 (no arm) | Gap (B3) |
| 96 | GET | `/^\/api\/images\/(?:openrouter\|modelgo)-models$/` | 404/403 (no arm) | Gap (E8) |
| 97 | POST | `/^\/api\/images\/test$/` | 404/403 (no arm) | Gap (E8) |
| 98 | GET | `/^\/api\/videos\/models$/` | 404/403 (no arm) | Gap (E8) |
| 99 | POST | `/^\/api\/videos\/test$/` | 404/403 (no arm) | Gap (E8) |
| 100 | GET | `/^\/api\/team-library\/catalog$/` | 404/403 (no arm) | Gap (E5) |
| 101 | GET | `/^\/api\/team-library\/teams\/[a-z0-9][a-z0-9-]*$/` | 404/403 (no arm) | Gap (E5) |
| 102 | GET | `/^\/api\/share\/library$/` | 404/403 (no arm) | Gap (E5) |
| 103 | POST | `/^\/api\/share\/import$/` | 404/403 (no arm) | Gap (E5) |
| 104 | POST | `/^\/api\/teams\/import$/` | 404/403 (no arm) | Gap (E5) |
| 105 | GET | `/^\/api\/org-library$/` | 404/403 (no arm) | Gap (E5) |
| 106 | POST | `/^\/api\/org-library\/add$/` | 404/403 (no arm) | Gap (E5) |
| 107 | GET | `/^\/api\/bots\/[\w-]+\/system-prompt$/` | 404/403 (no arm) | Gap (B3) |
| 108 | GET | `/^\/api\/bots\/[\w-]+\/bot-api$/` | 404/403 (no arm) | Gap (D3) |
| 109 | POST | `/^\/api\/bots\/[\w-]+\/bot-api$/` | 404/403 (no arm) | Gap (D3) |
| 110 | POST | `/^\/api\/bots\/[\w-]+\/bot-api\/new-key$/` | 404/403 (no arm) | Gap (D3) |
| 111 | PUT | `/^\/api\/bots\/[\w-]+\/skills-library$/` | 404/403 (no arm) | Gap (E4) |
| 112 | GET | `/^\/api\/skill-burgers$/` | 404/403 (no arm) | Gap (E4) |
| 113 | GET | `/^\/api\/skill-burgers\/[a-z0-9]+(?:-[a-z0-9]+)*$/` | 404/403 (no arm) | Gap (E4) |
| 114 | DELETE | `/^\/api\/skill-burgers\/[a-z0-9]+(?:-[a-z0-9]+)*$/` | 404/403 (no arm) | Gap (E4) |
| 115 | GET | `/^\/api\/bots\/[\w-]+\/quick-actions$/` | 404/403 (no arm) | Gap (B3) |
| 116 | GET | `/^\/api\/bots\/[\w-]+\/data$/` | 404/403 (no arm) | Gap (E9) |
| 117 | POST | `/^\/api\/bots\/[\w-]+\/data\/page$/` | 404/403 (no arm) | Gap (E9) |
| 118 | GET | `/^\/api\/bots\/[\w-]+\/data\/cards\/c_\d+\/image$/` | 404/403 (no arm) | Gap (E9) |
| 119 | GET | `/^\/api\/team-memory$/` | 404/403 (no arm) | Gap (E4) |
| 120 | POST | `/^\/api\/team-memory$/` | 404/403 (no arm) | Gap (E4) |
| 121 | PATCH | `/^\/api\/team-memory\/[\w-]+$/` | 404/403 (no arm) | Gap (E4) |
| 122 | DELETE | `/^\/api\/team-memory\/[\w-]+$/` | 404/403 (no arm) | Gap (E4) |
| 123 | GET | `/^\/api\/vault$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 124 | POST | `/^\/api\/vault\/secrets$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 125 | PATCH | `/^\/api\/vault\/secrets\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 126 | DELETE | `/^\/api\/vault\/secrets\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 127 | POST | `/^\/api\/logins$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 128 | PATCH | `/^\/api\/logins\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 129 | DELETE | `/^\/api\/logins\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 130 | GET | `/^\/api\/profile\/learned$/` | 404/403 (no arm) | Gap (E4) |
| 131 | POST | `/^\/api\/profile\/learned\/[\w-]+\/remove$/` | 404/403 (no arm) | Gap (E4) |
| 132 | GET | `/^\/api\/browser-sites$/` | 404/403 (no arm) | Gap (E6) |
| 133 | POST | `/^\/api\/browser-sites\/sign-out$/` | 404/403 (no arm) | Gap (E6) |
| 134 | PATCH | `/^\/api\/bots\/[\w-]+\/profile$/` | 404/403 (no arm) | Gap (B3) |
| 135 | PATCH | `/^\/api\/bots\/[\w-]+\/model$/` | 404/403 (no arm) | Gap (B1) |
| 136 | POST | `/^\/api\/bots\/[\w-]+\/avatar\/generate$/` | 404/403 (no arm) | Gap (E8) |
| 137 | POST | `/^\/api\/bots\/[\w-]+\/computer\/join$/` | 404/403 (no arm) | Gap (E6) |
| 138 | POST | `/^\/api\/bots\/[\w-]+\/computer\/(?:control\|screenshot\|viewer-close)$/` | 404/403 (no arm) | Gap (E6) |
| 139 | GET | `/^\/api\/bots\/[\w-]+\/browser\/live$/` | 404/403 (no arm) | Gap (E6) |
| 140 | POST | `/^\/api\/bots\/[\w-]+\/browser\/action$/` | 404/403 (no arm) | Gap (E6) |
| 141 | POST | `/^\/api\/bots\/[\w-]+\/local-computer\/screenshot$/` | 404/403 (no arm) | Gap (E6) |
| 142 | POST | `/^\/api\/bots\/[\w-]+\/local-computer\/join$/` | 404/403 (no arm) | Gap (E6) |
| 143 | POST | `/^\/api\/groups$/` | 404/403 (no arm) | Gap (E3) |
| 144 | PATCH | `/^\/api\/groups\/[\w-]+$/` | 404/403 (no arm) | Gap (E3) |
| 145 | PATCH | `/^\/api\/groups\/[\w-]+\/setup$/` | 404/403 (no arm) | Gap (E3) |
| 146 | POST | `/^\/api\/groups\/[\w-]+\/holds$/` | 404/403 (no arm) | Gap (E3) |
| 147 | POST | `/^\/api\/groups\/[\w-]+\/messages$/` | open: `Route::Send` | same |
| 148 | POST | `/^\/api\/groups\/[\w-]+\/interrupt$/` | open: `Route::Stop` | same |
| 149 | DELETE | `/^\/api\/groups\/[\w-]+\/queue\/[\w-]+$/` | open: `Route::Queue` | same |
| 150 | POST | `/^\/api\/groups\/[\w-]+\/queue\/[\w-]+\/steer$/` | open: `Route::Queue` | same |
| 151 | POST | `/^\/api\/groups\/[\w-]+\/read$/` | 404/403 (no arm) | Gap (E3) |
| 152 | POST | `/^\/api\/groups\/[\w-]+\/tasks$/` | open: `Route::RoomTask` | same |
| 153 | POST | `/^\/api\/groups\/[\w-]+\/tasks\/[\w-]+$/` | open: `Route::RoomTask` | same |
| 154 | PATCH | `/^\/api\/groups\/[\w-]+\/tasks\/[\w-]+$/` | 404/403 (no arm) | Gap (E3) |
| 155 | DELETE | `/^\/api\/groups\/[\w-]+\/tasks\/[\w-]+$/` | 404/403 (no arm) | Gap (E3) |
| 156 | GET | `/^\/api\/groups\/[\w-]+\/threads\/summary$/` | open: `Route::Read` | same |
| 157 | GET | `/^\/api\/threads\/[\w-]+\/messages$/` | open: `Route::Read` | same |
| 158 | GET | `/^\/api\/threads\/[\w-]+\/goals$/` | open: `Route::Read` | same |
| 159 | GET | `/^\/api\/threads\/[\w-]+\/messages\/[\w-]+\/image$/` | open: `Route::Read` | same |
| 160 | GET | `/^\/api\/threads\/[\w-]+\/messages\/[\w-]+\/tool$/` | open: `Route::Read` | same |
| 161 | GET | `/^\/api\/threads\/[\w-]+\/messages\/[\w-]+\/app(?:\/download)?$/` | 404/403 (no arm) | Gap (E6) |
| 162 | POST | `/^\/api\/bots\/[\w-]+\/apps\/[\w-]+\/rpc$/` | 404/403 (no arm) | Gap (E6) |
| 163 | POST | `/^\/api\/bots\/[\w-]+\/apps\/[\w-]+\/context$/` | 404/403 (no arm) | Gap (E6) |
| 164 | GET | `/^\/api\/local-apps$/` | 404/403 (no arm) | Gap (E6) |
| 165 | GET | `/^\/api\/local-apps\/la_[A-Za-z0-9_-]{16}\/app$/` | 404/403 (no arm) | Gap (E6) |
| 166 | GET | `/^\/api\/published-apps$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 167 | GET | `/^\/api\/home-widgets$/` | 404/403 (no arm) | Gap (E6) |
| 168 | DELETE | `/^\/api\/home-widgets\/hw[A-Za-z0-9]{6,32}$/` | 404/403 (no arm) | Gap (E6) |
| 169 | POST | `/^\/api\/threads\/[\w-]+\/messages\/[\w-]+\/file$/` | open: `Route::Compat` | same |
| 170 | POST | `/^\/api\/threads\/[\w-]+\/messages\/[\w-]+\/reactions$/` | open: `Route::Compat` | added (phone-routes); 👍 trả lời bot và trả lời thẻ bằng cảm xúc: Gap (D2) |
| 171 | GET | `/^\/api\/threads\/[\w-]+\/export$/` | open: `Route::Read` | added (phone-routes) |
| 172 | POST | `/^\/api\/threads\/[\w-]+\/respond$/` | open: `Route::Approval` | same |
| 173 | GET | `/^\/api\/search$/` | open: `Route::Read` | same |
| 174 | POST | `/^\/api\/attachments$/` | open: `Route::Upload` | same |
| 175 | GET | `/^\/api\/attachments\/[\w-]+\.(?:png\|jpe?g\|gif\|webp\|mp3\|wav)$/i` | Read: cửa nhận `_` và đuôi hoa như Node; handler trả 404 cho tên Node không lưu, như Node | same |
| 176 | DELETE | `/^\/api\/attachments\/[\w-]+\.[A-Za-z0-9]{1,10}$/` | Upload: cửa nhận `_` như Node | same |
| 177 | POST | `/^\/api\/files$/` | open: `Route::Upload` | same |
| 178 | GET | `/^\/api\/attachment-storage$/` | open: `Route::Compat` | added (phone-routes) |
| 179 | POST | `/^\/api\/attachment-storage$/` | open: `Route::Compat`; dọn file trả 501 | added (phone-routes), dọn file: Gap (B4) |
| 180 | GET | `/^\/api\/tts\/voices$/` | 404/403 (no arm) | Gap (E8) |
| 181 | POST | `/^\/api\/tts\/prepare$/` | 404/403 (no arm) | Gap (E8) |
| 182 | POST | `/^\/api\/tts\/speak$/` | 404/403 (no arm) | Gap (E8) |
| 183 | GET | `/^\/api\/tts\/voice-memo$/` | 404/403 (no arm) | Gap (E8) |
| 184 | POST | `/^\/api\/tts\/voice-memo$/` | 404/403 (no arm) | Gap (E8) |
| 185 | POST | `/^\/api\/live\/session$/` | open: `Route::Compat` | same |
| 186 | POST | `/^\/api\/live\/call\/end$/` | open: `Route::Compat` | same |
| 187 | GET | `/^\/api\/live\/call$/` | open: `Route::Compat` | same |
| 188 | PATCH | `/^\/api\/live\/settings$/` | 404/403 (no arm) | Gap (E8) |
| 189 | POST | `/^\/api\/live\/relay$/` | 404/403 (no arm) | Gap (E8) |
| 190 | PUT | `/^\/api\/phones\/self$/` | open: `Route::Compat` | added |
| 191 | GET | `/^\/api\/phones\/self$/` | open: `Route::Compat` | added |
| 192 | DELETE | `/^\/api\/phones\/self$/` | open: `Route::Compat` | added |
| 193 | GET | `/^\/api\/phones\/self\/jobs$/` | open: `Route::Compat` | added |
| 194 | POST | `/^\/api\/phones\/self\/jobs\/[\w-]+\/(?:lease\|result)$/` | open: `Route::Compat` | added |
| 195 | PUT | `/^\/api\/push\/device$/` | open: `Route::Compat` | added |
| 196 | GET | `/^\/api\/push\/device$/` | open: `Route::Compat` | added |
| 197 | DELETE | `/^\/api\/push\/device$/` | open: `Route::Compat` | added |
| 198 | PUT | `/^\/api\/push\/presence$/` | open: `Route::Compat` | added |
| 199 | PUT | `/^\/api\/push\/activity$/` | open: `Route::Compat` | same |
| 200 | GET | `/^\/api\/push\/activity$/` | open: `Route::Compat` | same |
| 201 | DELETE | `/^\/api\/push\/activity$/` | open: `Route::Compat` | same |
| 202 | GET | `/^\/api\/inbox(?:\/count)?$/` | open: `Route::Read` | same |
| 203 | POST | `/^\/api\/inbox\/read-all$/` | open: `Route::Compat` | same |
| 204 | POST | `/^\/api\/inbox\/[\w-]+\/(?:read\|unread\|done)$/` | open: `Route::Compat` | same |
| 205 | GET | `/^\/api\/notifications$/` | open: `Route::Compat` | added (phone-routes) |
| 206 | POST | `/^\/api\/notifications\/read-all$/` | open: `Route::Compat` | added (phone-routes) |
| 207 | POST | `/^\/api\/notifications\/[\w-]+\/read$/` | open: `Route::Compat` | added (phone-routes) |
| 208 | GET | `/^\/api\/announcements$/` | open: `Route::Compat` | added (phone-routes) |
| 209 | POST | `/^\/api\/presence\/active$/` | open: `Route::Presence` | same |
| 210 | GET | `/^\/api\/routines$/` | open: `Route::Compat` | added (phone-routes) |
| 211 | POST | `/^\/api\/routines$/` | open: `Route::Compat` | added (phone-routes) |
| 212 | PATCH | `/^\/api\/routines\/[\w-]+$/` | open: `Route::Compat` | added (phone-routes) |
| 213 | DELETE | `/^\/api\/routines\/[\w-]+$/` | open: `Route::Compat` | added (phone-routes) |
| 214 | POST | `/^\/api\/routines\/[\w-]+\/run$/` | 404/403 (no arm) | Gap (E2: chạy lượt bot) |
| 215 | POST | `/^\/api\/routine-runs\/[\w-]+\/(?:cancel\|seen)$/` | open: `Route::Compat`; chưa có lượt chạy nên 404 "no such active run" | added (phone-routes) |
| 216 | POST | `/^\/api\/limit-resets\/continue$/` | open: `Route::Compat` | same |
| 217 | GET | `/^\/api\/limit-resets$/` | open: `Route::Compat` | same |
| 218 | GET | `/^\/api\/calendar-calls$/` | open: `Route::Compat` | added (phone-routes) |
| 219 | POST | `/^\/api\/calendar-calls$/` | open: `Route::Compat` | added (phone-routes) |
| 220 | PATCH | `/^\/api\/calendar-calls\/[\w-]+$/` | open: `Route::Compat` | added (phone-routes) |
| 221 | DELETE | `/^\/api\/calendar-calls\/[\w-]+$/` | open: `Route::Compat` | added (phone-routes) |
| 222 | GET | `/^\/api\/webhooks$/` | open: `Route::Compat` | added (phone-routes) |
| 223 | POST | `/^\/api\/webhooks$/` | open: `Route::Compat` | added (phone-routes) |
| 224 | PATCH | `/^\/api\/webhooks\/[\w-]+$/` | open: `Route::Compat` | added (phone-routes) |
| 225 | DELETE | `/^\/api\/webhooks\/[\w-]+$/` | open: `Route::Compat` | added (phone-routes) |
| 226 | POST | `/^\/api\/webhooks\/[\w-]+\/(?:test\|rotate)$/` | Compat (partial): `rotate` mở, `test` không | một phần: `test` Gap (E2: chạy lượt bot) |
| 227 | GET | `/^\/api\/app-triggers$/` | open: `Route::Compat` (câu trả lời cố định khi không có dịch vụ app) | added (phone-routes) |
| 228 | POST | `/^\/api\/app-triggers$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 229 | GET | `/^\/api\/app-triggers\/events$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 230 | PATCH | `/^\/api\/app-triggers\/[\w-]+$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 231 | DELETE | `/^\/api\/app-triggers\/[\w-]+$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 232 | POST | `/^\/api\/app-triggers\/[\w-]+\/test$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 233 | GET | `/^\/api\/usage$/` | open: `Route::Compat` | added (phone-routes) |
| 234 | GET | `/^\/api\/usage\/insights$/` | open: `Route::Compat` | added (phone-routes) |
| 235 | PUT | `/^\/api\/usage\/caps$/` | open: `Route::Compat` | added (phone-routes) |
| 236 | GET | `/^\/api\/github\/sign-in$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 237 | POST | `/^\/api\/github\/sign-in\/(?:start\|cancel\|token\|sign-out)$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 238 | GET | `/^\/api\/connectors\/catalog$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 239 | GET | `/^\/api\/connectors\/connected$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 240 | GET | `/^\/api\/connectors$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 241 | POST | `/^\/api\/connectors\/[\w-]+\/authorize$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 242 | DELETE | `/^\/api\/connectors\/[\w-]+\/accounts\/[\w-]+$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 243 | GET | `/^\/api\/bots\/[\w-]+\/connector-cards\/[\w-]+\/status$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 244 | POST | `/^\/api\/bots\/[\w-]+\/connector-cards\/[\w-]+\/(?:authorize\|resume\|dismiss)$/` | open: `Route::Compat` | added (e5-e7-rest) |
| 245 | POST | `/^\/api\/bots\/[\w-]+\/secret-cards\/[\w-]+\/(?:resume\|dismiss)$/` | open (mở ở D1, `eac98efb0`) | added (D1) |
| 246 | POST | `/^\/api\/bots\/[\w-]+\/sign-in-cards\/[\w-]+\/(?:done\|cancel)$/` | open: `Route::Compat` | added (e5-e7-rest) |

## Luật từ chối và luật theo quyền của Node

| Luật Node | Node | Rust | Trạng thái |
|---|---|---|---|
| Chưa xác thực: chỉ `POST /api/pair`, `GET /api/health` | 401 "pair this device from Remote access settings on the host computer" | như Node | same |
| Header `Origin` | 403 "forbidden: cross-origin request" trước khi xem token | như Node | same |
| Request target có scheme/authority | 400 "invalid request target" | như Node, thêm từ chối `//…` | same |
| Phiên mã hóa gắn thiết bị (`e2eRefusal`) | "pair this phone first", "this connection belongs to another device" | 401 cùng câu | same |
| `EXPLAINED`: `/api/(companion\|devices)(/\|$)` | 403 | 403 | same |
| `EXPLAINED`: `^/api/config$` | 403 | 403 | fixed |
| `EXPLAINED`: `/api/local-computer(/\|$)` | 403 | 403 | same |
| `EXPLAINED`: `/api/webhooks(/\|$)` | 403 | 403 | same |
| `EXPLAINED`: `/api/connectors(/\|$)` | 403 | 403 | fixed |
| `EXPLAINED`: `/api/routines(/\|$)` | 403 | 403 | fixed |
| `EXPLAINED`: `/api/teams(/\|$)` | 403 | 403 | same |
| Mặc định | 404 "no route: METHOD path" | như Node | same |
| `COMPANION_NOTICES` `POST /api/live/device-revoked` | điện thoại bị từ chối (404) | 404 | same |
| Quyền máy tính (`isCloudDesktopAccess`: computer join/control/screenshot/viewer-close, local-computer join/screenshot) | mở khi thiết bị có `cloudDesktopAccess`, không thì 403 | Rust từ chối cả 6 route | Gap (E6) |
| Quyền trình duyệt (`isBrowserControlAccess`: browser live/action), đóng luồng khi thu hồi quyền | mở khi có `browserControlAccess` | Rust từ chối | Gap (E6) |
| `/vps-viewer/<32 ký tự>/…` (relay viewer, trước `denyReason`) | mở cho thiết bị đã ghép | Rust không có | Gap (E6) |
| `KEY_CARRYING`, `VAULT_VALUE_CARRYING` trên LAN không mã hóa | 403 | Companion Rust chỉ nhận qua phiên mã hóa (Noise), không có đường LAN trơn | same (không áp dụng) |
| `PUT /api/config` từ điện thoại: chỉ `profile`, `privacy`, `features`, `imageGen`, `videoGen` tới harness, còn lại là khóa provider | body tới 2 MiB, khóa ≤ 8 KiB | Compat ≤ 1 MiB; handler chỉ nhận khóa API và ảnh hồ sơ | hẹp hơn, không rộng hơn |

Mã thiết bị và quyền: Node gửi `x-openmausbot-companion-device` từ registry. Rust xóa mọi extension của request rồi gắn `CompanionDevice` từ token đã xác thực, chỉ chuyển `accept`, `last-event-id`, `content-type` (route có body) và `range` dạng `bytes=\d*-\d*` (chỉ file đính kèm). Điện thoại không giả được danh tính.

Đường dẫn: cả hai so trên đường dẫn thô, chưa giải mã, bỏ query, neo hai đầu. Bài pin có `%2F`, `..`, `%2e%2e`, id chỉ toàn dấu chấm (`/api/instances/..`, `/api/instances/./…`), dấu `/` cuối, `//`, sai method, `HEAD`, `OPTIONS`.

## Lọc trường (json-scrub)

Node (`wire.ts`): bỏ khóa `resumeCursors`, `sshAlias`, `vpsAlias`, `vpsAliases` ở mọi độ sâu, so theo tên đã giải mã. Áp cho mọi trả lời `application/json` hoặc `+json` (trừ `POST /api/threads/:t/messages/:m/file` và body có `content-encoding`), đến 32 MiB lọc nguyên khối, lớn hơn thì lọc dạng luồng; với SSE lọc từng dòng `data:`, giữ tối đa một event 4 MiB, quá thì cắt luồng.

Rust trước C1: chỉ handler tự gọi `companion::scrub` (snapshot, lịch sử, tìm kiếm, goals, inbox, read mark, metadata, room task). Các route Compat (`/api/config`, `/api/instances`, `/api/push/*`, `/api/phones/self*`, live, limit-resets) và Upload không đi qua lớp lọc chung.

Rust sau C1 (`origin/withheld.rs`, gọi trong `request_for_device` cho mọi trả lời gửi điện thoại):

- Cùng danh sách khóa (`companion::WITHHELD_KEYS`), cùng điều kiện loại nội dung, cùng ngoại lệ file tin nhắn và body đã nén.
- Chỉ parse khi text có tên khóa bị giữ hoặc có escape `\u` (không có thì không thể chứa khóa đó); còn lại chuyển nguyên byte.
- SSE: tách event theo `\n\n`, `\r\n\r\n`, `\r\r` như Node, lọc dòng `data:`, giữ tối đa một event 4 MiB.

Khác Node, đều theo hướng hẹp hơn: JSON quá 32 MiB trả 502 (Node lọc dạng luồng); JSON không parse được mà có thể chứa khóa bị giữ trả 502 (Node chuyển nguyên); dòng `data:` như vậy làm cắt luồng (Node chuyển nguyên dòng). Khi phải lọc, Rust ghi lại JSON gọn; khi không, giữ nguyên byte (Node luôn ghi lại).

## Thông báo thu hồi (harness-notice)

Node: khi gỡ ghép một điện thoại, Companion gửi `POST /api/live/device-revoked` (kèm header danh tính Companion, `content-length: 0`, hết hạn 4 giây) để harness kết thúc cuộc gọi Live điện thoại đó đang giữ.

Rust: thu hồi (`companion/direct.rs` `Registry::revoke`) đóng mọi phiên mã hóa của thiết bị, hủy hẹn giờ chưa xác nhận và gỡ đăng ký push (`phone_push::phone_gone`); upload đang chạy bị cắt với 401. Rust chưa có cuộc gọi Live thật (`GET /api/live/call` luôn trả `{"call": null}`), nên không có gì để kết thúc. Gap (E8): khi Live có thật, thu hồi phải kết thúc cuộc gọi của thiết bị đó.
