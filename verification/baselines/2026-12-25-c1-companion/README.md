# C1 · Companion

Base: `49a1fc51d` (`origin/codex/rust-backend-replay-baseline`). Mốc so sánh: Node 0.1.213
(`7e949472abb5b3d55549423665845e325070de2a`). Nhánh: `rust/team2-c1-companion`. Không dùng điện thoại thật; điện
thoại tham chiếu là client `dial` của Node qua Noise. T1: Node + Companion Node, T2: Rust sau Companion Node, T3: Rust
với Companion Rust.

Chi tiết: [`allowlist.md`](allowlist.md) (đủ 246 mục allowlist), [`coverage.md`](coverage.md) (bài theo từng điểm
của C1). Log ở `logs/` (đường dẫn máy đã thay bằng `<worktree>`, `<tmp>`).

## Đã làm

| # | Việc | Nguồn Node | Rust |
|---|---|---|---|
| 1 | `GET /api/phones`, `DELETE /api/phones/:key`, `GET/PUT/DELETE /api/phones/self`, `GET /api/phones/self/jobs`, `POST /api/phones/self/jobs/:id/(lease\|result)` | `server/routes/phones.ts`, `server/phones/registry.ts`, `jobs.ts`, `server/host/phones.ts` | `src/phones.rs` (registry `phones.json` cùng byte với Node, 0600, khóa bị chặn, thay bản trùng cài đặt, giới hạn 20/200; long poll 20 s, poll mới thắng, đóng khi dừng), `src/workspace/phones.rs` (quyền: `client` cho `/self*`, chủ máy hoặc phiên admin mới là chủ điện thoại, server có danh sách thành viên thì không ai là chủ). Phiên hết hạn hoặc bị thu hồi thì điện thoại của phiên đó bị xóa; thiết bị Companion bị thu hồi thì giữ, như Node. `GET /api/phones` không còn trả danh sách rỗng cố định. |
| 2 | Allowlist route của Companion | `companion/src/routes.ts`, `proxy.ts`, `wire.ts`, `harness-notice.ts` | `origin.rs`. **Rust rộng hơn Node ở 1 chỗ, đã sửa:** `PATCH /api/config` (Node 403 "this setting is changed on your computer"). Thêm câu từ chối 403 của Node cho `/api/config` (method khác), `/api/connectors`, `/api/routines`. Mở cho điện thoại các route Node mở mà Rust đã có handler: `push/device`, `push/presence`, `phones/self*`. Sau khi sửa: 0 route Rust mở mà Node không mở. |
| 2b | Lọc trường | `proxy.ts` lọc mọi JSON và từng `data:` của SSE | `origin/withheld.rs`: lọc ở cửa Companion cho mọi trả lời, giữ thứ tự khóa như `delete` của JS. Khác Node theo hướng chặt hơn: JSON quá 32 MiB, hoặc JSON hỏng mà có tên khóa bị giữ, trả 502; SSE như vậy thì đóng luồng. |
| 3 | Body chậm | `proxy.ts` `proxyHeadersTimeoutMs`: không có header trả lời sau 30 s (tính cả lúc tải body) thì `504 {"error":"OpenMausBot did not respond"}`; 105 s cho secret provide, auth complete, voice memo; 11 phút cho install | Bài so xác nhận Node trả 504 ở giây 30, Rust không trả gì trong khung đó. Đã sửa `origin.rs` (`headers_deadline`) theo cùng bảng. |
| 4 | Bài mới | | `tests/differential/phones-self.test.mjs`; `tests/differential/companion-c1.test.mjs` (pair cũ, body chậm và thu hồi giữa lúc tải, luồng treo, read mark và chỉnh task khi đang stream); rig T1/T2/T3 tách ra `companion-rig.mjs`. |

## Kết quả

Mọi bước chạy với `CARGO_BUILD_JOBS=4`, `CARGO_INCREMENTAL=0`; build debug sau khi dọn ổ thêm `CARGO_PROFILE_DEV_DEBUG=0`.
`cargo-slot.sh` không có trên máy này; mỗi lần build chỉ chạy khi không có tiến trình `cargo`/`rustc` nào khác. Mỗi
bài so với Node dùng `TMPDIR` riêng, xóa sau khi chạy:
`OMB_RUST_BIN=<bản mặc định> [OMB_RUST_CONTRACT_BIN=<bản contract-fixture>] node verification/with-upstream.mjs node --test <file>`.

Lượt 1 (trước khi sửa body chậm):

| Bước | Kết quả |
|---|---|
| `cargo fmt --check` | exit 0 |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | exit 0 |
| `./test-without-node.sh --features data` | 916 đạt, 0 lỗi, 15 bỏ qua (69 binary test) |
| `cargo check --locked` (mặc định) | exit 0 |
| `cargo build --locked --release --bins` | exit 0 |
| `phones-self.test.mjs` | 1/1 |
| `desktop-readiness.test.mjs`: "accepts only its allowlisted write routes" (thêm 8 route `/api/phones`) | 1/1 |
| `companion-c1.test.mjs` | 3/4: luồng treo phần body, Node trả 504 ở giây 30, Rust không trả lời trong khung đó |

Sửa body chậm (`origin.rs` `headers_deadline`), rồi chỉ chạy lại các bước bị ảnh hưởng và các bài chưa chạy.
`phones-self` và route ghi của `desktop-readiness` không đi qua Companion trực tiếp nên không chạy lại.

| Bước | Kết quả |
|---|---|
| `cargo fmt --check`, `cargo check --locked --all-targets` (mặc định) | exit 0 |
| Test module `companion::direct::origin` (gồm `response_headers_wait_as_long_as_pinned_companion_waits`) | 15/15 |
| `cargo build --locked --release --bins` | exit 0 |
| `companion-c1.test.mjs` (T1, T2, T3) | 4/4 |
| `companion-revoke-reconnect.test.mjs` (rig tách ra file riêng) | 2/2 |
| `phone-push.test.mjs` | 1/1 |
| `move-freeze.test.mjs` (đi qua cả `/api/phones`) | 24/24 |
| `mobile-standalone-baseline.test.mjs` | 13/15; hai lỗi là thiếu `botLink`, `botMove`, `move` (B3), như trước C1 |
| `cargo build --locked --release --bins --features contract-fixture` (cùng thư mục `target`) | exit 0 |
| `mobile-direct-baseline.test.mjs` | 9/9 |
| `conversation-writes.test.mjs`: "shell reads" (`GET /api/phones`) | 1/1 |
| `mobile-topologies.test.mjs` | **chưa chạy được**: tiến trình Node bị assert native (`InternalCallbackScope::Close`, `execution_async_id() == 0`) sau khoảng 1 s, cả Node 26.13.0 lẫn 24.22.1, và cả khi `OMB_RUST_BIN` trỏ tới file không có, nên không phụ thuộc binary Rust. T2, T3 được `companion-c1` và `companion-revoke-reconnect` phủ. |

Chưa chạy lại sau khi sửa body chậm, để tới lượt test đầy đủ cuối cùng: Clippy `--all-features` và
`test-without-node.sh --features data` (lần sửa chỉ đổi `origin.rs`; unit test của module đã chạy).

Để tới lượt test đầy đủ cuối cùng: Clippy mặc định, `--features data`, `--features contract-fixture`;
`test-without-node.sh` bản mặc định; các bài cần cây Node ghim (`needs-node.txt`); mẫu ngẫu nhiên lớn; fuzz;
`mobile-topologies` (sau khi tìm ra nguyên nhân Node bị assert).

## Lượt gộp `origin/codex/rust-backend-replay-baseline`

Commit C1: `98204a168`. Gộp `60fedc18c` (B4 Markdown) thành `38a4cc798`, không xung đột. Hai bên cùng sửa
`backend/rust/src/lib.rs` (mỗi bên thêm một module), nên chạy lại phần liên quan trên code đã gộp:

| Bước | Kết quả |
|---|---|
| `cargo check --locked --all-targets` (mặc định) | exit 0 |
| Test module `phones::`, `companion::direct::` | 28/28 |
| Test module `workspace::phones`, `shell_reads` | 4/4 |
| `tests/write_routes.rs`, `tests/outside_json.rs` | 1/1, 1/1 |
| `cargo build --locked --release --bins` | exit 0 |
| `phones-self.test.mjs` | 1/1 |
| `companion-c1.test.mjs` | 4/4 |

## Gap

| Gap | Mục |
|---|---|
| Không có job nào cho điện thoại: công cụ điện thoại của bot cần dispatch (tắt khi #9726 còn mở). Poll chỉ chờ, lease luôn `{active:false}`, result luôn 409. Chưa có giao lại job, hết hạn, giới hạn 256 KB, `lastUsedAt`, nhắc `device.job`. | D2 |
| Cloud home, Team Cloud, workspace hosted cho `/api/phones` | F1 (ngoài phạm vi) |
| 190 route Companion Node mở mà Rust chưa có, chia theo mục trong `allowlist.md` (vd. chuyển, xóa, fork, đặt tên task, task của nhóm: B4; voice memo, Live call: E8; màn hình và trình duyệt: E6) | theo bảng |
| App trước khi có mã hóa không pair được với Companion Rust (Rust không có cổng HTTP thường cho điện thoại) — hẹp hơn Node | C1 (để lại) |
| `PATCH` task với trường duyệt và model: Rust trả 400 "unsupported thread setting" | B1 |
| `mobile-standalone-baseline` 13/15: thiếu `botLink`, `botMove`, `move` | B3 (không sửa ở đây) |
| Hạn body 300 s của Node không thử (quá dài) | — |
| Nối lại trên T3 sau khi tiến trình Rust khởi động lại | C1 |
| Điện thoại thật, iOS, đổi mạng thật | P2 (để sau cùng) |
