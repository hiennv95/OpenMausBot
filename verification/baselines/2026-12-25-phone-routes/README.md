# Phone routes · B4, E2, E10, E1 qua Companion

Trạng thái: **đã viết, chưa so với Node.** Không mục nào ở đây được đánh dấu xong. Các bài so với Node đã viết, để
lượt test cuối (danh sách ở cuối file).

Base: `70861d77d` (`origin/codex/rust-backend-replay-baseline`). Nhánh: `rust/team2-phone-routes`. Mốc so sánh: Node
0.1.213 (`7e949472abb5b3d55549423665845e325070de2a`). Không bật dispatch Claude, không dùng điện thoại thật hay dịch vụ
ngoài.

## Cách mở

- Cửa Companion Rust (`companion/direct/origin.rs`): route mới đi nhánh `Route::Compat` (body ≤ 1 MiB, gắn
  `CompanionRead` và `CompanionDevice`), export đi `Route::Read`. Tên file đính kèm nhận `_` trong phần tên và đuôi viết
  hoa ở GET, như regex của Node.
- Handler nhận điện thoại ở cả hai đường: T3 (extension `CompanionRead` của Companion Rust) và T2 (header
  `x-openmausbot-companion*` của Companion Node, qua `authorize_fixture_*`). Điện thoại được coi như Node coi: loopback
  có scope `admin` + `client`, `fromPairedDevice` đúng.
- Phiên đăng nhập (không phải chủ máy) theo scope của Node cho từng route (`CLIENT_ALLOW` cần `client`, còn lại cần
  `admin`); chỗ Rust chưa làm được thì từ chối (hẹp hơn) và ghi Gap.
- Bài `every_pinned_companion_route_is_open_refused_or_a_recorded_gap`: 371 request. Phán quyết của từng request đã chạy
  lại bằng `denyReason` của `companion/src/routes.ts` mốc 0.1.213 (Node chạy thẳng file `.ts`): **0 lệch** (96 mở, 162
  Gap, 113 bị từ chối). Rust không mở route nào Node không mở.
- `allowlist.md` của C1 đã cập nhật: same 46, added 36 (C1 9, phần này 27), một phần 2, Gap 162.

## B4 (10 mục)

| Mục | Rust |
|---|---|
| `POST /api/bots/:id/tasks/:thread/forks` | Handler có sẵn (`writable/task_fork.rs`) nhận `CompanionRead`. Fork của phòng vẫn đóng với điện thoại như Node. |
| `POST /api/bots/:id/tasks/:thread/title` | Mới (`writable/task_title.rs`): 404 "no such task" như Node; task có thật thì 501, không ghi gì (Gap). |
| `POST /api/side-question`, `DELETE /api/side-question/:id` | Gap: cần gọi model (A2). Cửa vẫn đóng. |
| `POST /api/threads/:t/messages/:m/reactions` | Mới (`writable/reactions.rs`): `normalizeReaction`, bật/tắt, ghi dòng trong `messages.db` (giữ vị trí khóa `reactions`, bỏ khóa khi hết), frame `message.patch`, trả `{message, delivery}` với `noted`/`none` như Node. |
| `GET /api/threads/:id/export` | Handler có sẵn đã nhận Companion và kiểm quyền xem; chỉ mở cửa. |
| `GET /api/attachments/<tên có _ hoặc đuôi hoa>` | Cửa mở như regex Companion của Node. Handler Node (`attachmentPath`) chỉ nhận `[A-Za-z0-9-]+` và đuôi thường, nên `Photo_1.PNG` là 404 ở cả hai; Rust giữ đúng như vậy (unit test mới). |
| `DELETE /api/attachments/<tên có _>` | Như trên: 404 "no such attachment" ở cả hai. Câu 409 "already in a message" thêm `errorKey` như `userError` của Node. |
| `GET /api/attachment-storage` | Mới (`attachment_storage.rs`): `{usedBytes, maxBytes}`, tạo `attachments/` 0700 như Node. |
| `POST /api/attachment-storage` | Kiểm quyền như Node (scope admin), rồi 501, không xóa gì (Gap). |

## E2 (24 mục)

| Mục | Rust |
|---|---|
| `GET /api/notifications`, `POST /api/notifications/read-all`, `POST /api/notifications/:id/read` | Điện thoại thấy cả feed (admin, như `ownerOrAdmin`). Thành viên: lọc theo `notificationListedFor`, ghi chỉ trên id mình được thấy. Phiên chỉ có scope admin bị từ chối ở feed như Node (trước đây Rust cho qua). |
| `GET/POST /api/routines`, `PATCH/DELETE /api/routines/:id` | Điện thoại và phiên theo luật Node: routine bị ẩn trả 404 "no such routine", `hiddenRoutineTarget` trước khi tạo, lọc danh sách và `?history=` cho thành viên, `owner-routines.json` ghi/bỏ theo `ownerOrAdmin`, bỏ adoption khi có phiên không admin. |
| `POST /api/routines/:id/run` | Gap: chạy lượt bot. Cửa vẫn đóng. |
| `POST /api/routine-runs/:id/(cancel\|seen)` | Route mới trong `routines.rs`: chưa có lượt chạy nên 404 "no such active run" như Node khi không có run. |
| `GET/POST /api/calendar-calls`, `PATCH/DELETE /api/calendar-calls/:id` | Mới (`src/calendar_calls.rs`, `workspace/calendar_calls.rs`): kiểm đầu vào theo thứ tự và câu chữ của Node, `pairedDeviceAttachments` (403 cho điện thoại), file `calendar-calls.json` cùng byte `JSON.stringify(…, null, 2)`, ghi nguyên tử. |
| `GET/POST /api/webhooks`, `PATCH/DELETE /api/webhooks/:id`, `POST …/rotate` | Điện thoại và phiên admin ghi được; `pairedDeviceWebhookViolation` (8 trường, câu "<khóa> is set on your computer", thứ tự `Object.keys`). Thành viên đọc danh sách lọc theo `webhookVisible`. |
| `POST /api/webhooks/:id/test` | Gap: chạy lượt bot. Cửa vẫn đóng. |
| `GET /api/app-triggers` | Câu trả lời cố định khi không có dịch vụ app, nay nhận cả điện thoại và phiên. |
| `POST /api/app-triggers`, `GET …/events`, `PATCH/DELETE …/:id`, `POST …/:id/test` | Gap: cần dịch vụ connected-apps (tài khoản thật, mạng ngoài). |

## E10 (3 mục), E1 (1 mục)

| Mục | Rust |
|---|---|
| `GET /api/usage`, `GET /api/usage/insights` | Điện thoại và phiên admin. |
| `PUT /api/usage/caps` | Điện thoại và phiên admin (`usage-caps.ts` cần scope admin). |
| `GET /api/announcements` | Điện thoại, phiên có scope client và chủ máy; method khác từ điện thoại 405 "Use GET." |

## Gap

| Gap | Hành vi Node | Chỗ cần thêm |
|---|---|---|
| Sinh tên task | `threadTitleGate`, 409 "already being generated", 409 khi không có đoạn trích, `generateThreadTitle` rồi `retitleTask` | A2 (gọi model một lần) |
| Side question | hỏi model, giữ cuộc hỏi phụ | A2 |
| Dọn file đính kèm | xóa file > 10 phút trừ tập giữ lại (ảnh bot, ảnh hồ sơ, ảnh người trong nhóm, banner, file của routine, file của cuộc gọi lịch, file của lượt đang chạy), xóa bản box và bản gốc giữ lại | Cần tập `keptAttachments` đầy đủ, nhất là file của lượt đang chạy (dispatch) |
| Quét dung lượng | Node xóa file tải dở quá 1 giờ khi quét; Rust chỉ không đếm. Thư mục `attachment-originals` là symlink thì Rust không theo | — |
| 👍 trả lời bot, 👍/👎 trả lời thẻ | `personReplies.deliver` (bắt đầu hoặc xếp lượt), `respondToCard({via:"reaction"})`; Rust 501, giữ phản ứng cũ | dispatch |
| Phản ứng từ phiên đăng nhập | `workspaceReactor`/`actorKey`; Rust 501 | — |
| Ghi chú phản ứng cho lượt sau | `roomReactionNotes`, `withReactionNotes`, rút trả lời đang xếp khi bỏ 👍/👎 | dispatch |
| Chạy routine ngay | `runNow` → 201 `{run}`, ghi run do chủ máy bắt đầu khi `ownerOrAdmin` | scheduler/dispatch (`automation.rs`): `routines.runNow(id)`, rồi `if grant.admin() { owner_started.insert(run.id) }` (giới hạn 2000), trả 201 `{run}` |
| Hủy/đánh dấu đã xem khi có run thật | `cancelRun`/`markSeen` → 200 `{run}`, kiểm `routineRunVisible` cho thành viên | scheduler |
| `POST /api/routine-runs/seen-all` | 200 `{runs: []}` khi không có run | không có trong danh sách của điện thoại |
| Thử webhook, giao webhook chạy lượt | `webhooks.test` → 202 kèm biên nhận, bắt đầu lượt | `Webhooks::test` và `receive`: khi giao qua mọi kiểm tra thì `routines.enqueueWebhook` thay vì `Refused::Unsupported(RUN_UNSUPPORTED)` |
| Cuộc gọi lịch tới giờ | `tick` gọi `deliverCalendarCall`, dời `nextRunAt` | scheduler |
| `POST /api/calendar-calls/:id/room` | `ensureCalendarCallRoom` + `linkRoom`; Rust chỉ có 404/400 rồi 501 | — |
| Phòng có bot không mở cho mọi người | `roomAudienceConflict`; Rust 501, không ghi | E3 |
| Nhật ký hoạt động admin cho webhook | ghi khi `adminActivityRecording()` | — |
| App triggers ngoài GET danh sách | dịch vụ connected-apps | E7 |
| Usage cho phiên thành viên | Node 200 với `privateRecords.usageRow` che bớt, `caps: null`; Rust 403 | E10 |
| `GET /api/usage/caps`, `/api/usage.csv` cho phiên admin | Node cho; Rust chỉ chủ máy (không nằm trong danh sách điện thoại) | E10 |
| Team Cloud | luật routine, webhook, fork, phản ứng theo người | F1 |
| Địa chỉ webhook (`GET …/address`) qua Companion Node | backend Node trả cho request có header Companion, chỉ cửa Companion chặn; Rust chặn ở cả handler (hẹp hơn) | — |
| `GET /api/app-triggers` khi `app-triggers.json` có dữ liệu | Rust vẫn trả rỗng (như trước, với chủ máy) | E7 |

Khác nhỏ: Rust đọc `calendar-calls.json` lần đầu có request (Node lúc khởi động); lưu file lỗi trả 503 (Node 400 kèm câu
lỗi file); tiêu đề cắt giữa cặp surrogate trả 501.

## Kiểm tra đã chạy

Theo quy tắc của chủ dự án (2026-12-25): trước khi commit chỉ `cargo fmt`, `cargo check --all-features --all-targets`
và unit test của module đụng quyền, đường dẫn file, dữ liệu ghi xuống đĩa hoặc khóa. Kết quả ở phần dưới.

macOS arm64, `CARGO_BUILD_JOBS=4`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, mỗi lệnh chạy khi máy không có
`cargo`/`rustc` nào khác, ổ còn trên 20 GB.

| Bước | Kết quả |
|---|---|
| `cargo fmt` | sạch |
| `cargo check --locked --all-features --all-targets` | exit 0, 0 cảnh báo (lần đầu: 1 lỗi lifetime trong test routines, 2 cảnh báo; đã sửa) |
| Unit test lib: `companion::direct::origin` (gồm bài pin 371 request), `calendar_calls`, `routines::store` | 25 đạt, 0 lỗi |
| Unit test bin: `workspace::routines`, `read_grant`, `webhooks`, `calendar_calls`, `attachments`, `attachment_storage`, `writable` (phản ứng, tên task, thông báo, fork), `usage`, `admin_routes`, `history::notifications` | 60 đạt, 0 lỗi |
| `tests/write_routes.rs`, `tests/outside_json.rs` | 1/1, 1/1 |
| Phán quyết Node của bài pin (`denyReason` mốc 0.1.213) | 371 request, 0 lệch |

Chưa chạy (để lượt cuối): Clippy, `test-without-node.sh`, build release, mọi bài so với Node.

## Lượt gộp `origin/codex/rust-backend-replay-baseline`

Commit code: `f4a19611b`. Gộp `72d6b909a` (E7 integration, D1 Vault, logins, luật lệnh, thẻ bí mật). Xung đột ở
`origin.rs` (hai bên cùng thêm dòng vào bài pin), `workspace.rs` (dòng nối route) và `shell_reads.rs` (E7 bỏ
connectors và published-apps khỏi câu trả lời cố định, phần này bỏ app-triggers ra route riêng: còn 5); giữ cả hai
phía.

- D1 mở 13 mục của D1 ở cửa Companion nhưng chưa ghi vào `allowlist.md`; đã ghi: same 46, added 49, một phần 2, Gap 149.
- D1 thêm `/api/bots/{id}/command-allowlist{,/{rule}}`, `/api/logins{,/{*rest}}`, `/api/vault{,/{*rest}}` mà không
  thêm vào `tests/fixtures/write-routes.txt`, nên `tests/write_routes.rs` đỏ trên codex; đã thêm (danh sách xếp
  `LC_ALL=C`). `move-freeze` cần chạy lại với các route này ở lượt cuối.

| Bước trên code đã gộp | Kết quả |
|---|---|
| `cargo fmt`, `cargo check --locked --all-features --all-targets` | exit 0 |
| Phán quyết Node của bài pin (`denyReason` mốc 0.1.213) | 398 request, 0 lệch (110 mở, 157 Gap, 131 bị từ chối) |
| Unit test `companion::direct::origin`, `calendar_calls`, `workspace::shell_reads`, `webhooks`, `routines`, `read_grant`, `usage` | 21 + 14 đạt, 0 lỗi |
| `tests/outside_json.rs` | 1/1 |
| `tests/write_routes.rs` | đỏ trước khi thêm route D1, sau đó 1/1 |

### Lượt gộp thứ hai

Merge commit `6328c840a`, rồi gộp `61d78c044` (D1 thẻ bí mật, `secret_cards.rs`) không xung đột. D1 lại thêm route ghi
`/api/bots/{id}/secret-cards/{message}/{action}` mà không có trong `write-routes.txt`; đã thêm.

| Bước | Kết quả |
|---|---|
| `cargo check --locked --all-features --all-targets` | exit 0 |
| `tests/write_routes.rs` | đỏ trước khi thêm route, sau đó 1/1 |
| Unit test `companion::direct::origin` (gồm bài pin) | 15 đạt, 0 lỗi |

## Bài để lượt test cuối

- Clippy (mặc định, `data`, `contract-fixture`, `--all-features`), `test-without-node.sh` (mặc định và `--features
  data`), build release.
- So với Node (`OMB_RUST_BIN=… node verification/with-upstream.mjs node --test <file>`):
  - `backend/rust/tests/differential/phone-routes-b4.test.mjs` (fork, export, đính kèm, phản ứng; T1/T2/T3)
  - `backend/rust/tests/differential/phone-routes-storage-title.test.mjs`
  - `backend/rust/tests/differential/phone-routes-e2-routines.test.mjs` (điện thoại và phiên owner/admin/client)
  - `backend/rust/tests/differential/phone-routes-e2-hooks.test.mjs` (webhook, cuộc gọi lịch, app triggers; đọc file
    của nhau)
  - `backend/rust/tests/differential/phone-routes-usage.test.mjs` (usage, caps, announcements)
  - chạy lại: `companion-c1`, `move-freeze` (route ghi mới), `desktop-readiness` (danh sách route ghi: đã thêm
    `attachment-storage`, `title`, `calendar-calls`, `routine-runs`, phản ứng theo dự đoán, phải xác nhận),
    `routines-crud`, `routine-schedule`, `webhooks`, `conversation-writes` (shell reads, thông báo), `history`.
- Thiếu: bài so cho phiên admin/client ở usage và announcements; trường hợp bot bị giới hạn người xem ở danh sách
  webhook của thành viên.
