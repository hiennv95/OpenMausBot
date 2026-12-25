# E6 · Trình duyệt và app cục bộ — 26/12/2026

**Trạng thái: đã viết, chưa so với Node.** Mốc Node: 0.1.213 (`7e949472`). Gộp nhánh `rust/e6-local-apps` (commit WIP `1f63727a`, trên `b123260e`) vào `codex/rust-backend-replay-baseline` trên cloud Linux. Chỉ dùng khóa giả và dữ liệu tạm; không mở trình duyệt, extension hay máy thật nào.

## Đã viết

| Phần | Node mốc | Rust |
|---|---|---|
| Extension đăng nhập vào máy này (bắt đầu, nhận phiên, gia hạn, cho phép, từ chối, gõ mã, gỡ) | `server/routes/extension-login.ts` | `src/workspace/extension_login.rs`, `extension_login/schema.rs` |
| Gỡ mọi phiên của một bản cài extension | `sessions.revokeInstallation` | `standalone_sessions.rs` (`end_copy`, `revoke_installation`) |
| Mô tả máy cho extension (`capabilities.extension`) khi có `OMB_EXTENSION_IDS` | `environmentDescriptor` | `environment.rs` |
| Route app cục bộ, widget, trình duyệt, máy tính, bằng chứng, `/pair/extension`: người qua được cổng nhận 501, không bao giờ có dữ liệu hay thay đổi | `server/routes/*` tương ứng | `src/workspace/unserved_surfaces.rs` |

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

## Gap

- Mọi route trong `unserved_surfaces.rs` (app cục bộ và trang của nó, widget, gợi ý connector, khung web, liên kết trình duyệt, máy tính, VPS, máy của team, máy cục bộ, trình duyệt của bot, điện thoại USB, bằng chứng, `/pair/extension`): 501.
- Không phát sự kiện `extension-login` khi danh sách chờ đổi.
- Phần Companion của các route E6 trong `origin.rs` vẫn ghi Gap("E6").

## Bài cho lượt cuối

1. `backend/rust/tests/differential/extension-login.test.mjs`
2. `backend/rust/tests/differential/local-surfaces.test.mjs`
3. `standalone_sessions::properties::the_session_cookie_matches_pinned_node_across_repeated_fields` qua `verification/with-upstream.mjs`.
4. Extension thật trên Chrome với app desktop: đăng nhập, gia hạn, gỡ.
5. Clippy `--all-features`.
