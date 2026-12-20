# Bàn giao migration Rust · 18/12/2026

Mốc xuất phát là `codex/rust-backend-replay-baseline` tại `089e0190`. Đích của đợt này là đưa từng phần đã kiểm chứng vào bản release mặc định. [Mục tiêu](goal.md), [điều kiện phát hành](plan.md) và [các sai khác còn mở](../verification/deviation-registry.md) vẫn áp dụng. Sáu nhánh WIP đều dừng giữa chừng khi hết đĩa.

## Điều phối để giảm thời gian chờ

- Người điều phối chỉ quản lý thứ tự, bằng chứng và quyết định nhập nhánh. Giao A, B, C ngay ba việc ở lượt 1. Mỗi agent chuyển sang chuẩn bị fixture tiếp theo ngay khi gửi kết quả, không chờ cả nhóm.
- Giữ một hàng đợi tích hợp duy nhất. Mỗi phần ghi tên người phụ trách, commit gốc, trạng thái, test còn đỏ và bước có thể làm ngay. Chỉ chạy lại các test liên quan khi đổi mốc, chạy bộ đầy đủ trên bản tích hợp trước khi phát hành.
- Giao người phụ trách kiểm chứng xử lý bốn lỗi lint sẵn có trước khi nhập nhánh đầu tiên. Ba cảnh báo `no-thenable` ở `conversation-writes.test.mjs` và biến `rustDataDir` không dùng trong `verification/engine-invocation.mjs`. Không bỏ qua hook.
- Khi có máy Android, đặt lịch kiểm tra ngay với bản release gần nhất, ghi rõ SHA và chạy lại trên ứng viên cuối. Song song chuẩn bị workspace rollback, danh sách quyền và bài đo RSS. Không chờ cả sáu phần hoàn tất mới phát hiện lỗi phát hành.
- Theo dõi thời gian từ nhận việc đến có test tái hiện, từ test xanh đến tích hợp, số phần đã tích hợp có bằng chứng và số điều kiện phát hành còn đỏ. Dùng các số này để điều chuyển người sang chỗ đang chờ lâu nhất.

## Chạy ngay với ba agent và một người tích hợp

Mỗi agent dùng một worktree riêng từ cùng mốc đã tích hợp, lấy phần thay đổi bằng `git diff HEAD...origin/wip/<tên> | git apply --3way` trong worktree sạch. Kiểm tra dung lượng trước khi build. Dùng lại thư mục Cargo của từng worktree cho lượt sau. Mỗi agent chỉ sửa phần mình nhận, báo ngay khi có test tái hiện lỗi và tiếp tục chạy đến khi có bằng chứng.

| Agent | Lượt 1 chạy song song | Lượt 2 sau khi cập nhật mốc tích hợp |
| --- | --- | --- |
| A · dữ liệu | **registry-recovery** · `be9a94de`. Dùng fixture Node bị ngắt lúc lưu. Chạy `registry-recovery.test.mjs`. Kiểm tra mở lại hai lần, Node đọc lại được dữ liệu, bản ghi không mất hay nhân đôi, từ chối phục hồi nếu bằng chứng không hợp lệ. | **bots-json-order** · `970820e0`. Làm sau recovery vì cùng sửa `registry/write/bots.rs`. Xem kết quả thử bên dưới. |
| B · tiến trình | **output-cap** · `c8659c79`. Trong `workspace/claude_turn.rs`, giới hạn bộ nhớ khi nhận dòng lớn. Kiểm tra tool result lớn vẫn kết thúc đúng tool, replay và steer được xác nhận, không mất phản hồi, Stop vẫn ngắt được, dòng bắt buộc vượt giới hạn báo lỗi. Đo RSS bản release. | **watchdog-cpu** · `dfc37747`. Chỉ gia hạn khi tiến trình thuộc đúng lượt còn dùng CPU. Kiểm tra tiến trình im lặng, tiến trình đã thoát, Stop và dọn cả nhóm. Chạy lại test dòng lớn của lượt 1. |
| C · Claude | **mcp-hooks** · `1b4a15f0`. So sánh lệnh gọi CLI, MCP, hooks và danh sách cấm với Node bằng CLI giả. Xác minh quyền bị từ chối và cấu hình riêng giữa hai bot. Chạy test `claude_invocation`, `prompt` và kiểm tra HTTP trên bản release. | **prompt-time-stop-cost** · `fecc31d7`. Viết fixture múi giờ, đường dẫn và Stop với chi phí 0 trước. Cập nhật `claude_dispatch` sau MCP. Chờ B tích hợp watchdog trước khi sửa phần chung trong `claude_turn.rs`. |

Người tích hợp giữ `tasks/todo.md`, bảng sai khác và lịch nhập từng thay đổi. Ưu tiên phục hồi dữ liệu, sau đó nhập phần nào đã xanh trước. Không để một nhánh đỏ chặn nhánh độc lập. Khi chờ, tái hiện test chậm `non_regular_catalog_and_stage_limit_fail` trong `registry/write/departments.rs`. Test đang ghi lại toàn bộ JSON sau mỗi lần thêm một mục. Có thể tạo dữ liệu sát ngưỡng 512 KiB một lần, chứng minh file ban đầu hợp lệ và thao tác thêm làm vượt ngưỡng. Đo trước và sau, tách riêng thay đổi này.

## Kết quả để A tiếp tục

Bản thử bật `serde_json/preserve_order`, dùng `shift_remove` và giữ vị trí `tasks`. Trên máy này dùng `git apply --check ../omb-rust-build/handoff-5VlPEL/order.patch` từ thư mục gốc ban đầu. Patch đã gồm thay đổi Rust và test trong `conversation-writes.test.mjs`, dùng thay cho việc áp lại WIP. Thư mục đó có log `base-test`, `red`, `test`, `focus`, `clippy`. Nếu làm trên máy khác, lấy WIP và chuyển kiểm tra vào fixture hiện có.

- Baseline sắp xếp khóa theo alphabet. Bản thử khớp Node sau đổi tên và ghim, chuyển hội thoại, khởi động mới có hoặc không có Claude. So sánh chuỗi JSON sau khi chuẩn hóa đường dẫn, UUID và thời gian.
- Khi đánh dấu đã đọc, task đã đúng nhưng bot vẫn có `unread=true`. Đối chiếu `taskCountsAsBotUnread` trong `server/store.ts`, thêm trường hợp còn task chưa đọc, task đã lưu trữ và routine.
- Khi gửi, dùng `inlineSend` để tránh timeout của fixture sao chép thư mục. Kiểm tra riêng thứ tự khóa và chênh lệch giá trị. Node còn ghi `lastThreadOrderAt`, `usage`, `lastContextModel` và cập nhật `unread` cấp bot. Giữ các sai khác chưa xử lý trong bảng theo dõi.
- Bật giữ thứ tự toàn cục làm Clippy báo `ReadGrant` chiếm ít nhất 240 byte. Đánh giá phạm vi ảnh hưởng và RSS trước khi chọn cách sửa. Không tắt lint.

## Kiểm chứng và bàn giao

Làm theo [hướng dẫn fixture](../docs/verification/README.md). Chỉ chạy trên dữ liệu tạm và engine giả. Chạy test mục tiêu trên baseline và bản sửa với cùng revision trong `verification/upstream.lock`. Dùng lệnh dưới từ gốc repo trên máy thiếu `rust-objcopy`. Đổi mẫu lọc và file test theo phần nhận.

```sh
export CARGO_PROFILE_RELEASE_STRIP=false
cargo build --locked --release --manifest-path backend/rust/Cargo.toml
export OMB_RUST_DISPATCH_BIN="$PWD/backend/rust/target/release/omb-backend"
node verification/with-upstream.mjs node --test --test-name-pattern='on a format 2 directory|gets MausBot|gets its model' backend/rust/tests/differential/conversation-writes.test.mjs
```

Mỗi agent gửi commit, lệnh tái hiện, kết quả trước và sau, đường dẫn log và phần còn thiếu. Người tích hợp chạy lại test mục tiêu sau từng lần nhập. Trước khi chốt đợt, chạy trên cùng bản tích hợp.

```sh
pnpm lint
git diff --check
cargo fmt --manifest-path backend/rust/Cargo.toml --check
cargo clippy --manifest-path backend/rust/Cargo.toml --locked --all-targets --all-features -- -D warnings
node verification/with-upstream.mjs cargo test --manifest-path backend/rust/Cargo.toml --locked
node verification/with-upstream.mjs cargo test --manifest-path backend/rust/Cargo.toml --locked --all-features
```

Các điều kiện phát hành còn bao gồm rollback sang Node, phân quyền và cách ly bot, kiểm tra Android thật, đo hiệu năng và RSS toàn bộ backend cùng Companion theo [kế hoạch](plan.md). Chỉ đánh dấu hoàn thành từng mục có bằng chứng.
