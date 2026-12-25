# E7 phần còn lại (2026-12-25)

Trạng thái: **đã viết, chưa so với Node.** Mới xong mục 1; mục 2–5 chưa làm (dừng để push theo giờ của chủ dự án).
Nhánh `rust/team2-e7-rest` từ `5d9e32923` (`origin/codex/rust-backend-replay-baseline`). Mốc Node: 0.1.213 (`7e949472`).

## 1. `OMB_MCP_SIGN_IN_KEY` (đã viết)

- `main` không còn là `#[tokio::main]`: câu đầu tiên của `fn main` đọc khóa, xóa khỏi môi trường bằng một lệnh
  `unsafe { std::env::remove_var }` có chú thích SAFETY, rồi mới dựng runtime Tokio. Như `takeSignInSeal` của Node:
  vắng → plain, có mà không ra 32 byte base64 → locked.
- Giá trị giữ trong `mcp_oauth::sealed::keep_at_start` (bộ nhớ, `Zeroizing`). `workspace/mcp_sign_ins.rs` trước đọc thẳng
  môi trường (sau khi xóa sẽ luôn tưởng là plain); nay đọc seal đã giữ.
- Tiến trình con không thấy khóa vì môi trường của chính tiến trình đã mất biến này; danh sách chặn của Claude
  (`engine/claude_invocation/environment.rs`) vẫn liệt kê nó.
- `tests/unsafe_sites.rs`: `src/main.rs` từ 1 lên 2 chỗ.
- Chỉ trên unix (module `mcp_oauth` chỉ có trên unix).

## Kiểm tra đã chạy

| Bước | Kết quả |
|---|---|
| `cargo fmt` | sạch |
| `cargo check --locked --all-features --all-targets` | exit 0 |
| `tests/unsafe_sites.rs`, `tests/write_routes.rs` | 1/1, 1/1 |
| unit test lib `mcp_oauth`, bin `mcp_sign_in` | 36, 2 đạt |

## Bài cho lượt cuối

- `connectors-mcp-sign-in.test.mjs`, `google-github-sign-in.test.mjs` chạy lại (đường đọc seal đổi).
- Clippy các cấu hình, `test-without-node.sh`.

## Gap

- **Chưa có test chạy tiến trình con thật để chứng minh nó không thấy khóa** (chủ dự án yêu cầu). Binary không có lệnh con
  nào khởi chạy tiến trình con mà test gọi được nhanh; cần một bài khởi động backend với engine giả in môi trường.
- Trên macOS, chuỗi môi trường ban đầu vẫn nằm trong vùng nhớ của tiến trình (`ps eww` của cùng user có thể đọc);
  `remove_var` chỉ bỏ khỏi `environ`. Node cũng vậy. Rủi ro mở.
- Windows: khóa không bị xóa (module không biên dịch ở đó).
- Chưa làm: mục 2 (quyền điện thoại/admin cho Connectors, iCloud, Postiz, X; 19 mục E7 ở Companion), mục 3 (các 501:
  đăng xuất MCP kèm danh sách MCP, đăng nhập iCloud, kiểm khóa Postiz, đăng xuất Postiz, app triggers), mục 4 (gộp
  `mcp_oauth/gcm.rs`, `icloud_calendar/gcm.rs` vào `workspace_backup/gcm.rs`), mục 5 (fuzz target).
