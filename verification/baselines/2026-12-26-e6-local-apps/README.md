# E6 · Trình duyệt và app cục bộ — 26/12/2026

**Trạng thái: đã viết, chưa so với Node.** Mốc Node: 0.1.213 (`7e949472`). Gộp nhánh `rust/e6-local-apps` (commit WIP `1f63727a`, trên `b123260e`) vào `codex/rust-backend-replay-baseline` trên cloud Linux. Chỉ dùng khóa giả và dữ liệu tạm; không mở trình duyệt, extension hay máy thật nào.

## Đã viết

| Phần | Node mốc | Rust |
|---|---|---|
| Extension đăng nhập vào máy này (bắt đầu, nhận phiên, gia hạn, cho phép, từ chối, gõ mã, gỡ) | `server/routes/extension-login.ts` | `src/workspace/extension_login.rs`, `extension_login/schema.rs` |
| Gỡ mọi phiên của một bản cài extension | `sessions.revokeInstallation` | `standalone_sessions.rs` (`end_copy`, `revoke_installation`) |
| Mô tả máy cho extension (`capabilities.extension`) khi có `OMB_EXTENSION_IDS` | `environmentDescriptor` | `environment.rs` |
| Route app cục bộ, trình duyệt, máy tính, `/pair/extension`: người qua được cổng nhận 501, không bao giờ có dữ liệu hay thay đổi | `server/routes/*` tương ứng | `src/workspace/unserved_surfaces.rs` |

Bắt đầu đăng nhập chỉ nhận JSON từ extension có trong `OMB_EXTENSION_IDS`, Host là loopback, không qua proxy; điện thoại đã ghép đôi luôn bị từ chối ở các route này. Ba kiểm tra khác của Node (`hosted`, `desktopManaged`, `serviceLoopback`) luôn qua ở Rust vì router chỉ được gắn khi máy chạy dưới app desktop (Node khi đó cũng tin loopback như chủ máy).

## Sửa khi gộp

- `published-apps/framing` và `published-apps/delete` bỏ khỏi danh sách 501: baseline đã phục vụ thật ở `published_pages.rs`, nếu giữ thì route 501 sẽ che route thật. Bài so `local-surfaces.test.mjs` coi hai route này là phục vụ giống Node.
- `standalone_sessions.rs`: `end_copy` trả về id các phiên đã dừng để báo điện thoại hết phiên (`phone_gone`) như baseline, cả khi gỡ theo bản cài.
- `shell_reads.rs`: còn 4 câu trả lời cố định (baseline đã thay bốn, E6 thay `extension-login`).
- `loopback_host` dùng `js_data::trim` như `String.prototype.trim` của Node.
- Kiểm bằng một test tạm (không commit): toàn bộ 185 đường dẫn route của server cùng mọi đường dẫn 501 dựng được một router, không đường dẫn nào trùng hay xung đột.

## Đã chạy trước commit

`cargo fmt`; `cargo check --locked --all-features --all-targets` trên Linux; `cargo check --locked --all-targets` cho `aarch64-apple-darwin`; unit test:
- `extension_login` 11 bài (8 mới: Host loopback như `isLoopbackHost`, tên thiết bị, kiểu nội dung JSON, mã khớp, so digest; bắt đầu bị từ chối khi không phải JSON, sai origin, Host ở xa, qua proxy; thân request phải đúng và chặt; một nguồn tối đa hai yêu cầu chờ, cài lại thay yêu cầu cũ, danh sách chờ không chứa mã khớp). Thử bỏ kiểm proxy: test bắt được.
- `standalone_sessions` 1 bài mới (gỡ bản cài dừng phiên của mọi người dùng bản cài đó và không gì khác) cùng các bài cũ về bản cài.

Bài `the_session_cookie_matches_pinned_node_across_repeated_fields` cần oracle Node nên không chạy ở đây.

## Widget màn hình chính (26/12, đợt hai)

Đã viết, chưa so với Node. `src/workspace/home_widgets.rs` phục vụ `GET /api/home-widgets` và `DELETE /api/home-widgets/<id>` như `server/routes/home-widgets.ts` và `server/home-widgets/store.ts`:

- Đọc `home-widgets.json` trong thư mục dữ liệu, chỉ khi `version` là 1 và `widgets` là mảng; bỏ các mục không hợp lệ như Node. File có mà không đọc được thì coi là rỗng và không bao giờ ghi đè. Gỡ thì ghi lại file mode 0600, bỏ mọi mục cùng id.
- Thành viên chỉ thấy widget của bot và cuộc trò chuyện mình đọc được; không có bot hạn chế thì thấy hết, như `VisibleSet.everything`. Widget không được thấy trả 404 giống widget không có.
- Ngoài Team Cloud, chỉ admin (chủ máy, điện thoại đã ghép đôi, phiên có quyền admin) được gỡ; thành viên nhận 403 như `level()` của Node trả `chat`.
- Thành viên chỉ gọi được `GET` danh sách và `DELETE` với id đúng mẫu `hw[A-Za-z0-9]{6,32}`, như `CLIENT_ALLOW`. Điện thoại qua Companion mở đúng hai route đó (`origin.rs`).
- Khác Node có chủ ý: Node đọc file một lần lúc khởi động, Rust đọc mỗi lần gọi (cùng một nơi ghi duy nhất nên kết quả như nhau); Node đi theo symlink, Rust không mở symlink và coi là không đọc được.

Unit test (8 bài): mẫu id và đường dẫn, các file Node không đọc được và mục hỏng bị bỏ, thành viên chỉ thấy widget của cuộc trò chuyện mình đọc, không có bot hạn chế thì thấy hết, chỉ admin gỡ được và widget bị ẩn trả 404, file không đọc được không bị ghi đè, các method khác trả 405, thành viên bị từ chối route chỉ dành cho admin. Thử ba mutant: bỏ kiểm admin và bỏ kiểm cuộc trò chuyện bị bắt; coi lỗi đọc là file rỗng không đổi kết quả của hai route này (không có widget thì không ghi).

Đợt ba thêm sự kiện `home-widget.deleted` cho desktop và Companion sau khi gỡ thành công. Xóa bot cũng xóa các widget của bot đó và phát sự kiện cho từng id sau `bot.deleted` trên stream desktop. Còn `pin_widget` và `unpin_widget` từ lượt chạy của bot (`/api/internal/home-widgets/*`), cần dispatch.

## Bằng chứng trình duyệt (26/12, đợt hai)

Đã viết, chưa so với Node. `src/workspace/evidence.rs` đọc `evidence/<cuộc trò chuyện>/<lượt>/` trong thư mục dữ liệu như `server/routes/browser-evidence.ts` và `server/browser-evidence.ts`; Rust không ghi gì vào đó.

- `GET /api/threads/<id>/evidence`: các dòng JSON của `steps.jsonl` ghi đúng lượt của mình và có số bước, xếp theo bước; `after`, `limit` (1 đến 500, mặc định 200) và `generation` kiểm như Node, sai trả 400. Mỗi bước có `imageUrl`, hoặc `imageGone: "evicted"` khi ảnh đã bị xoá.
- `GET /api/threads/<id>/evidence/<lượt>/step-<n>.jpg`: ảnh JPEG, `private, no-store`, gửi theo từng đoạn.
- `GET /api/threads/<id>/evidence.tar`: `index.json` (thụt lề 1 dấu cách như `JSON.stringify(…, null, 1)`) rồi mỗi ảnh còn giữ một lần, mode 0600, định dạng ustar, gửi theo từng đoạn; người tải đóng kết nối thì dừng ghi.
- Cuộc trò chuyện không bot hay phòng nào giữ trả 404; thành viên hỏi cuộc trò chuyện mình không đọc được trả 404 `no such conversation` trước mọi route, như host của Node. Điện thoại không vào được các route này, như Companion.
- Khác Node có chủ ý: Rust không đi theo bất kỳ symlink nào trong kho (Node cho phép thư mục trung gian là symlink nếu đường dẫn thật vẫn trong kho); các lượt được đọc theo thứ tự tên; header tar ghi uid và gid là số 0 thay vì để trống, nên byte của file tar có thể khác Node dù nội dung giống.

Unit test (8 bài): mẫu tên, header tar đúng checksum, danh sách đúng thứ tự với ảnh còn và ảnh đã xoá, phân trang và lọc theo lượt, query sai trả 400, symlink không bao giờ được đi theo, ảnh trả đúng byte và header, cuộc trò chuyện không ai giữ hoặc bị ẩn trả 404, file tar chứa index và mỗi ảnh một lần, đóng tải thì dừng ghi. Thử bốn mutant (bỏ `NOFOLLOW`, bỏ kiểm thành viên, bỏ kiểm cuộc trò chuyện có chủ, bỏ lọc `after`): đều bị bắt.

## Gap

- Mọi route còn lại trong `unserved_surfaces.rs` (app cục bộ và trang của nó, gợi ý connector, khung web, liên kết trình duyệt, máy tính, VPS, máy của team, máy cục bộ, trình duyệt của bot, điện thoại USB, `/pair/extension`): 501.
- Phần Companion của các route E6 còn lại trong `origin.rs` vẫn ghi Gap("E6").

## Đối chiếu phần còn 501 (26/12, đợt hai)

- App cục bộ (`/api/local-apps*`): `get` của Node kéo phiên bản mới từ hàng tin nhắn của trang (`appRow`), lưu tài liệu trong `app-docs`, thêm app mẫu lúc khởi động (`seedStarterApps`) và dựng trang bằng `botHtmlDocument` cùng file của trang (`page-files`). Rust chưa có kho `app-docs`, chưa dựng được trang app và chưa có app mẫu, nên nếu chỉ phục vụ danh sách thì sẽ khác Node (thiếu app mẫu). Giữ 501.
- App trong chat (`/api/threads/<id>/messages/<m>/app*`, `/api/bots/<b>/apps/<m>/rpc|context`): cùng kho tài liệu đó, và `rpc`, `context` cần lượt chạy của bot. Giữ 501.
- Trình duyệt và máy tính của bot, máy cục bộ, máy của team, VPS, điện thoại USB, liên kết trình duyệt: cần lượt chạy của bot, thiết bị hoặc máy từ xa thật. Giữ 501.

## Bài cho lượt cuối

Thêm cho đợt hai: liệt kê, tải ảnh và tải `.tar` bằng chứng trên một kho do Node 0.1.213 ghi, so nội dung (không so byte header tar); widget màn hình chính trên `home-widgets.json` do Node ghi, gồm thành viên và điện thoại.

So thêm SSE `extension-login` cho desktop quản trị khi yêu cầu chờ được tạo, thay thế, chấp nhận, từ chối hoặc hết hạn. Frame chỉ có loại sự kiện và số thứ tự. Thành viên không nhận frame.

1. `backend/rust/tests/differential/extension-login.test.mjs`
2. `backend/rust/tests/differential/local-surfaces.test.mjs`
3. `standalone_sessions::properties::the_session_cookie_matches_pinned_node_across_repeated_fields` qua `verification/with-upstream.mjs`.
4. Extension thật trên Chrome với app desktop: đăng nhập, gia hạn, gỡ.
5. Clippy `--all-features`.
