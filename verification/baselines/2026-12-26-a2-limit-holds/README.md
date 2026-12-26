# A2 · Lưu và gỡ trạng thái tạm ngưng provider

Đã viết, chưa so với Node 0.1.213. Đối chiếu mã nguồn `7e949472` trong `server/host/limit-takeover.ts` và `server/limit-failover.ts`.

Luồng Codex, ACP và API ghi nhận yêu cầu đăng nhập lại, lượt thành công và giới hạn model hoặc credit khi xác định được model. Claude ghi nhận lỗi `ClaudeSignedOut` và lượt thành công. Các lần ghi dùng lease của workspace. Lượt thành công gỡ các model cùng lần từ chối, rút ngắn thời gian chờ nếu đã có bản ghi đổi engine và xóa dấu đã thông báo tương ứng.

Còn mở phần giới hạn toàn tài khoản, nhận diện giới hạn model của Claude, chọn backup đủ quyền và khả năng, gửi lại đúng một lần và đưa hội thoại về engine cũ. Lượt này không thay đổi engine hay quyền của hội thoại.

## Tình huống để so ở lượt cuối

- Engine giả từ chối hai model dùng chung hạn mức, một model khác bị từ chối riêng. Mở lại workspace trên backend còn lại. Một lượt thành công chỉ được gỡ đúng nhóm liên quan.
- Đăng xuất, từ chối do thanh toán, người dùng bấm dừng, rồi đăng nhập lại. So `limit-takeover-holds.json` và `limit-notices.json` theo từng bước.
- Một hội thoại đã có dòng chờ trong `limit-failovers.json`. So thời điểm gỡ chờ sau khi model ban đầu chạy được ở một hội thoại khác. Dòng chờ meter hoặc đăng nhập giữ nguyên.
