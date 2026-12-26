# A2 · Danh sách model Codex

Đã viết, chưa so với Node 0.1.213. Mốc đầu vào `01c7c7eb`.

Khi đọc danh sách từ CLI, Rust nhận `model_provider = "openai"`. Model đã có giữ id gốc. Model hợp lệ chưa có được thêm và chọn bằng id `openai::model`. Cache có dòng do cấu hình OpenAI này tạo vẫn được làm mới. Provider khác, catalog riêng và gia hạn token vẫn để mở.

## Tình huống để so ở lượt cuối

- CLI giả trả hai model. So lựa chọn có sẵn và lựa chọn OpenAI chưa có trong danh sách, nhãn, thứ tự, cache sau khi khởi động lại, và model cùng provider truyền riêng khi bắt đầu lượt.
- Khai báo model OpenAI chưa có trong danh sách, kiểm tra dòng tùy chỉnh sau restart và khi CLI bổ sung model vào danh sách chính thức.
- Đổi tài khoản, xóa `auth.json` hoặc sửa `config.toml` trong lúc CLI giả chưa trả lời. Kiểm tra kết quả cũ không ghi đè cache hay phát sự kiện cập nhật.
- Thay hoặc xóa `credentials.json` khi chờ phản hồi danh sách của ChatGPT. Dùng khóa giả và máy chủ loopback trong unit test. Node ghim địa chỉ thật nên không gửi yêu cầu có khóa giả tới Node trong tình huống này.
