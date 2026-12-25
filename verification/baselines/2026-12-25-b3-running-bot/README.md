# Xóa, pause, resume bot đang chạy

Trạng thái: đã viết, chưa so với Node.

Đã có bài so cho việc xóa bot đang chạy:

- Stop, hàng chờ, phòng, snapshot, tombstone, thư mục và đường dẫn journal còn lại, format 2 và 3:
  `conversation-writes.test.mjs` ("deleting an active bot ...").
- Việc được giao từ máy khác khi bot bị xóa: `handoff-run-stop.test.mjs`; hand-off giữa hai bot: `coordinate-gone.test.mjs`.
- Undo sau restart: `registry-recovery.test.mjs` (Node bị kill khi xóa, Rust khôi phục như Node); Rust dừng giữa
  chừng thì cả hai backend khôi phục: test `owner_deletion_recovers_at_each_commit_point_in_either_backend`.

Khác Node: Node ghi lại `events/` và `native/` của bot đã xóa khi CLI còn giữ đóng lại; Rust không để lại.

Chưa có, nên chưa so được: `GET`, `POST /api/paused` và `POST /api/turns/stop` (Rust trả 501). Rust đã đọc
`paused-bots.json` và không cho bot đang pause nhận lượt, nhưng chưa phát frame `config` nào ngoài test, nên client
đang mở sẽ không thấy lệnh pause; Stop cho người dùng còn nằm trong handler `interrupt`.

Lượt cuối cần chạy: `conversation-writes`, `handoff-run-stop`, `coordinate-gone`, `registry-recovery` (`.test.mjs`).
