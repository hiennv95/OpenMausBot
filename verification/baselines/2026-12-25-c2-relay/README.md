# C2 · Relay và push

Base: `b123260e9` (`origin/codex/rust-backend-replay-baseline`). Mốc so sánh: Node 0.1.213
(`7e949472abb5b3d55549423665845e325070de2a`). Nhánh: `rust/team2-c2-relay`.

Commit đã kiểm: `84036d59b`, commit gộp `origin/codex/rust-backend-replay-baseline` (`c5f99aca0`, gồm B4, F1/F4, P1) vào nhánh C2: code `8e943c4b3`, nối route `ec9d571e1`, sửa Clippy `035be2c94`. Báo cáo này nằm ở commit tài liệu ngay sau.

## Phần Rust đã có trước C2

| Phần | Vị trí |
|---|---|
| Relay tự quản (`relay/src` → Rust) | `relay/rust` (`omb-relay`): token Ed25519, host, giới hạn, splice, backpressure, metrics, đóng `1012` khi khởi động lại. |
| Kênh E2E trực tiếp qua LAN của Companion | `backend/rust/src/companion/{direct,yamux}`: Noise P-256, yamux, origin, pairing. |
| `/api/push/activity` | `backend/rust/src/workspace/phone_activity.rs`, luôn báo `no-account`. |

## Danh sách việc còn thiếu so với Node 0.1.213 và kết quả

| # | Việc | Nguồn Node | Rust | Test so với Node | Kết quả |
|---|---|---|---|---|---|
| 1 | Relay tự quản trên loopback: token, host, giới hạn, hạn chờ, đóng, khởi động lại | `relay/src` | `relay/rust` (không đổi) | `relay/test/blackbox.test.ts` với `RELAY_BIN` | 30/30 trên Rust, 30/30 trên Node |
| 1b | Backpressure nhìn từ ngoài tiến trình | `relay/test/backpressure.test.ts` (chỉ chạy trong tiến trình Node) | như trên | `relay/test/backpressure-process.test.ts` (mới) | 2/2 trên Rust, 2/2 trên Node |
| 2a | Khóa `phone-relay-key.json` (tạo một lần, 0600, không thay) và `phone-relay-phones.json` | `server/phone-relay.ts:106-127,196` | `src/phone_relay.rs`, `HostKey::load` | `tests/differential/phone-relay-files.test.mjs`: khóa Node tạo Rust đọc ra cùng khóa công khai và ngược lại, file hỏng thì cả hai từ chối và để nguyên | 2/2 |
| 2b | Thu hồi hoặc hết hạn session, thu hồi thiết bị Companion → quên điện thoại | `server/index.ts:12266,12276` | `standalone_sessions.rs`, `companion/direct.rs`, `phone_push::phone_gone` | bước `revoked` của `phone-push.test.mjs` | khớp |
| 2c | Đăng ký điện thoại qua relay, danh sách phone-relay khi chạy, nối lại sau restart | `server/phone-relay.ts:174-386`, `companion/src/e2e/relay-client.ts`, `registry.ts`, `electron/relay-token.mjs` | — | — | **Gap**, xem dưới |
| 3 | Push: lưu và xóa thiết bị, kiểm đăng ký, nội dung, gộp, giới hạn giờ, thử lại, `429`, tạm dừng, `410`, đăng ký lại | `server/phone-push.ts`, `server/routes/phone-push.ts` | `src/phone_push.rs`, `phone_push/relay.rs`, `src/workspace/phone_push.rs` | `tests/differential/phone-push.test.mjs`: Node và Rust cùng kịch bản, máy chủ push giả trên loopback; so câu trả lời, byte của `push-devices.json` và các lời gọi tới relay | khớp; 11 unit test cho hàng đợi |
| 4 | Chặn dịch vụ chính thức rồi thử LAN và relay tự quản | — | — | các bài trên chạy trong `sandbox-exec` chỉ cho kết nối loopback | xem mục 4 |

## Mục 4: dịch vụ chính thức bị chặn

Hồ sơ `sandbox-exec` (macOS) chặn mọi kết nối ra ngoài trừ loopback và unix socket. Trong hồ sơ này,
`accounts.openmausbot.com:443` và `1.1.1.1:443` không kết nối được, loopback vẫn chạy.

| Đường | Thử trong sandbox | Kết quả | Đánh thức app đã khóa |
|---|---|---|---|
| LAN (Companion trực tiếp, E2E) | `tests/companion_direct.rs`, `tests/companion_noise.rs`: điện thoại giả bằng mã Node bản ghim ghép đôi, xác thực, chạy HTTP qua yamux tới binary Rust | 3/3 | Không: app phải mở và kết nối. |
| Relay tự quản | blackbox và backpressure của `relay/test` với binary Rust | 30/30, 2/2 | Không: relay chỉ nối khi app đang mở. |
| Push qua control plane tự chỉ định | `phone-push.test.mjs` với `OMB_CONTROL_PLANE_URL` loopback | khớp Node | Có, nhưng chỉ khi control plane có quyền APNs topic hoặc Firebase của app phát hành: phụ thuộc nhà cung cấp. |
| VPN | Chỉ giả lập: đường VPN dùng cùng kênh E2E trực tiếp của LAN qua địa chỉ tunnel, nên phần giả lập là lượt LAN ở trên | như LAN | Không. |

Chỉ push (APNs/FCM) đánh thức được app đã khóa. LAN, VPN và relay đều cần app đang mở.

## Gap

| Gap | Lý do |
|---|---|
| Client relay phía server (`serve --relay`): đăng ký điện thoại qua relay, danh sách phone-relay khi chạy, nối lại sau restart | Quyết định của chủ dự án (25/12): không làm trong C2. Đường này chỉ dùng cho máy chủ tự đặt, cần CLI và đăng nhập control plane chính thức (`openmausbot login --relay` lấy grant relay), mà việc port CLI đã được bỏ. File khóa và danh sách phone-relay đã port (2a). |
| Push khi có thông báo (`offer` từ frame `notify`) | Rust chưa tạo thông báo nào (không có `INSERT INTO notifications`); dispatch Claude tắt mặc định khi #9726 còn mở và `claude_dispatch*` thuộc phiên khác. `State::offer`, `drain` và vòng `run` đã có, có unit test; điểm nối là nơi phát frame `notify`. |
| Presence ảnh hưởng tới push | Đi cùng điểm nối trên: route trả lời như Node, nhưng chưa có luồng sự kiện nào dùng trạng thái `away`. |
| Tiêu đề push theo ngôn ngữ cuộc trò chuyện | Rust chỉ có câu tiếng Anh của `src/locales/en.json`. |
| Truy cập push qua tin nhắn riêng của app desktop và Admin của Cloud home | Cầu desktop thuộc kế hoạch desktop (dòng `Desktop bridge: phone push` của registry vẫn Gap); Cloud home là dịch vụ hosted. |
| Đánh thức app đã khóa với app phát hành | Cần điện thoại thật và quyền APNs topic hoặc Firebase của app phát hành. |
| Đường VPN thật | Cần mạng ngoài. |
| Hẹn giờ wedge 60 s của relay qua binary | Không đặt được qua biến môi trường; `backpressure.test.ts` chỉ kiểm phần này trên Node trong tiến trình. |

## Kết quả trên commit cuối

Mọi bước chạy với `CARGO_BUILD_JOBS=4`, trên `84036d59b`. Các bài so với Node chạy trong `sandbox-exec` chỉ cho loopback.
Relay không đổi giữa `035be2c94` và `84036d59b` (`git diff -- relay` rỗng), nên kết quả relay lấy từ lượt trên `035be2c94`
và không chạy lại.

| Bước | Kết quả |
|---|---|
| `cargo fmt --check` | exit 0 |
| `cargo clippy --locked --all-targets -- -D warnings`: mặc định, `--features data`, `--features contract-fixture`, `--all-features` | cả 4 exit 0 |
| `./test-without-node.sh` | 860 đạt, 0 lỗi |
| `./test-without-node.sh --features data` | 895 đạt, 0 lỗi |
| `cargo build --locked --release --bins --examples` | exit 0 |
| `phone-push.test.mjs` so với Node 0.1.213 | 1/1 |
| `phone-relay-files.test.mjs` so với Node 0.1.213 | 2/2 |
| `companion_direct`, `companion_noise` (điện thoại giả bằng mã Node bản ghim, đường LAN) | 3/3 |
| `desktop-readiness.test.mjs` (danh sách route ghi có thêm hai route push) | 11/11 |
| `move-freeze.test.mjs` (máy chủ đang dời từ chối hai route push mới) | 24/24 |
| `relay/rust`: `cargo test`, `cargo build --release` (trên `035be2c94`; crate không đổi) | 14 đạt; exit 0 |
| `relay/test/blackbox.test.ts` + `backpressure-process.test.ts` với `RELAY_BIN` (trên `035be2c94`) | 32/32 |
| Cùng bộ đó trên relay Node (trên `035be2c94`) | 32/32 |
| `tsc -p relay/tsconfig.json` | exit 0 |

Trên `035be2c94`, trước khi gộp, cùng các bước backend cũng đạt (856 và 891 test không có Node).
