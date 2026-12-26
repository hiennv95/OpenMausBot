# A2 · Danh sách model Codex

Đã viết, chưa so với Node 0.1.213. Mốc đầu vào `01c7c7eb`.

Khi đọc danh sách từ CLI, Rust nhận `model_provider = "openai"` nếu không chỉ định model hoặc model có trong danh sách. Nếu model chưa có, Node thêm dòng tùy chỉnh `openai::model`. Rust giữ nguyên cache trong trường hợp này. Provider khác, catalog riêng và gia hạn token vẫn để mở.

## Tình huống để so ở lượt cuối

- CLI giả trả hai model, file cấu hình chọn model thứ hai với provider OpenAI. So lựa chọn mặc định và thứ tự các dòng sau khi khởi động lại.
- Đổi tài khoản, xóa `auth.json` hoặc sửa `config.toml` trong lúc CLI giả chưa trả lời. Kiểm tra kết quả cũ không ghi đè cache hay phát sự kiện cập nhật.
- Thay hoặc xóa `credentials.json` khi chờ phản hồi danh sách của ChatGPT. Dùng khóa giả và máy chủ loopback trong unit test. Node ghim địa chỉ thật nên không gửi yêu cầu có khóa giả tới Node trong tình huống này.
