# D1 · Kho khóa, đăng nhập của bot, thẻ xin khóa, lệnh được phép, lớp cách ly — 25/12/2026

**Trạng thái: đã viết, chưa so với Node.** Mốc Node: 0.1.213 (commit `7e949472`). Nhánh `rust/team2-d1-secrets` tạo từ `codex/rust-backend-replay-baseline` tại `62e39a68d`. Không dùng tài khoản, Keychain, khóa hay dịch vụ thật nào: mọi khóa trong test là chuỗi `fake-…`, engine là engine giả trong thư mục tạm.

Mỗi phần đã qua trước khi commit: `cargo fmt`, `cargo check --locked --all-features --all-targets` (và `--no-default-features` cho phần Companion), unit test của module vừa viết. Chưa chạy: Clippy, build release, test-without-node, bài so với Node, fuzz.

## Đã viết

| Phần | Node mốc | Rust | Unit test |
|---|---|---|---|
| Kho khóa | `server/secret-vault.ts`, `server/vault-store.ts`, `server/routes/vault.ts` | `src/vault.rs`, `src/vault/{seal,forms,store,secret_vault}.rs`, `src/workspace/vault_routes.rs` | 29 lib (`vault::`, `login_site`) + 9 bin (`vault_routes`) |
| Đăng nhập của bot | `server/bot-logins.ts`, `server/routes/logins.ts`, `shared/logins.ts`, tldts 7.4.18 `getDomain` | `src/workspace/vault_routes.rs` (`/api/logins*`), `src/login_site.rs`, `src/login_site/trie.rs` | gồm ở trên |
| Thẻ xin khóa | `server/host/secret-cards.ts`, `server/routes/secret-cards.ts` | `src/workspace/secret_cards.rs` (`saved`, `use`, `save`, `provide`, `provided`, `resume`, `dismiss`); mở Vault chỉ để đọc, không ghi Vault hay thẻ nào | 9 bin (`secret_cards`) |
| Lệnh được phép | route trong `server/routes/bot-settings.ts`, `server/command-allowlist.ts` | `src/workspace/command_allowlist.rs`; thêm `listed_commands`, `add_command`, `remove_command`, `command_candidate` vào `claude_dispatch/grants.rs` (chỉ thêm, dispatch không đổi) | 6 bin (`command_allowlist`) + 14 cũ của `grants` vẫn qua |
| Companion | `companion/src/routes.ts` `ALLOWED` | `origin.rs`: `secrets_route` và một arm `Route::Compat`; mỗi route D1 kiểm lại `secrets_route` khi nhận `CompanionRead` | bảng `every_pinned_companion_route_is_open_refused_or_a_recorded_gap`: 13 mục D1 chuyển Gap → Open, thêm 22 request phải bị từ chối |
| Lớp cách ly | — (Node không có sandbox) | `src/engine/isolation.rs`, `src/engine/isolation/{policy,layout,broker,network,tests}.rs`; `engine/seatbelt.rs` chỉ thêm `Share`, `command_sharing`, `available()` | 36 (`engine::isolation`, `engine::seatbelt`) |

### File đọc chéo được giữa Node và Rust

`logins.json.enc`, `logins-key`, `member-secrets.json.enc`, `command-allowlist.json` giữ đúng định dạng Node: AES-256-GCM, khóa là SHA-256 của chữ trong `logins-key` (64 hex + `\n`), bố cục `nonce(12) ‖ ciphertext ‖ tag(16)`, JSON kiểm như schema zod của Node và giữ nguyên các phần Rust không đọc (1Password, Bitwarden, mcpKeys, github…). AES-GCM dùng lại `workspace_backup/gcm.rs` có sẵn (crate `aes`, `ctr`, `ghash`, đã qua vector NIST), không thêm crate, không tự viết thuật toán mã hóa. File ghi ra 0600, ghi nguyên tử; file có mà không mở được thì không bao giờ bị ghi đè (giống Node).

### Quyền và che khóa

- Không trả lời nào mang giá trị khóa, mật khẩu hay khóa 2FA đã lưu; `Secret` che giá trị trong `Debug`; lỗi kho chỉ nêu tên file.
- Route Vault/logins: GET cần `authorize_read`, còn lại cần `authorize_write` (token chủ máy). Route lệnh được phép: mọi method cần `authorize_write`, không rộng hơn `canManageCommandAllowlist` của Node.
- Điện thoại: chỉ đúng 13 mục D1 của `ALLOWED` (id của Vault/logins phải là UUID chữ thường; `GET /api/logins` và mọi route 1Password/Bitwarden bị từ chối).
- Lệnh chứa khóa không được lưu; quy tắc Node cũ chứa token Google được liệt kê ở dạng đã che (Node trả nguyên văn — Rust chặt hơn).

### Lớp cách ly (chưa nối vào dispatch)

Chính sách theo từng bot (đội bot không cho hai bot khác quyền dùng chung đường dẫn), HOME/temp/config/session riêng 0700 từ chối symlink, broker khóa (bot chỉ nhận khóa được cấp, không bao giờ nhận khóa thô ngoài phần cấp), danh sách mạng (Seatbelt không lọc theo host nên mạng vẫn chặn hết), `launch()` không có đường chạy ngoài sandbox: sandbox không dựng được thì bot không chạy. Test bằng engine giả phủ các dòng làm được của bảng trong `verification/sandbox-decision.md`, gồm 34 bot cùng lúc.

## Bài cần chạy ở lượt cuối

1. `cargo clippy --locked --all-targets --all-features -- -D warnings`
2. Build release, rồi các bài so với Node (`node verification/with-upstream.mjs node --test …`):
   - `backend/rust/tests/differential/d1-vault-logins.test.mjs` — 6 kiểu người gọi, chuỗi thêm/sửa/xóa, đọc chéo Node→Rust và Rust→Node, file hỏng.
   - `backend/rust/tests/differential/d1-command-allowlist.test.mjs` — 6 kiểu người gọi, quy tắc Node lưu được Rust đọc/xóa, kho hỏng.
   - `backend/rust/tests/differential/d1-companion.test.mjs` — T1/T2/T3, 14 route mở và 6 route phải bị từ chối.
   - `backend/rust/tests/differential/d1-secret-cards.test.mjs` — 6 kiểu người gọi, các trả lời trước khi cần thẻ (404, 413, 415, 400, 500 body `null`, không có route).
   - `backend/rust/tests/differential/d1-secret-card-states.test.mjs` — thẻ ở mọi trạng thái (mở, dạng file, đã lưu chờ resume, đã resume, bị bỏ, bị thay, dừng theo task, khóa có tên, email, nhãn chứa token giả, thẻ ở nhánh khác, thẻ trong phòng của bot khác). Dữ liệu do Store của Node mốc ghi qua `backend/rust/tests/fixtures/secret-cards.mjs`, chỉ dùng khóa giả. Request để thẻ nguyên trạng được so trước; request Node trả bằng cách lưu giá trị hay resume thì chạy sau, chỉ kiểm phía Rust trả 501 (Gap) và ghi trạng thái Node vào diagnostic.
3. `scripts/login_site_oracle.sh` — so `login_site` với tldts thật.
4. test-without-node.
5. `fuzz/smoke.sh` (cần nightly) cho `fuzz_targets/login_site.rs`, `fuzz_targets/vault_store.rs`.
6. Chạy lại `denyReason` của Companion mốc cho 22 request D1 mới bị từ chối trong bảng `origin.rs` (đã ghi 404 theo `routes.ts`, chưa chạy lại).

## Gap

- Kết nối 1Password và Bitwarden (cả Secrets Manager): Rust trả 501 "This backend does not read 1Password or Bitwarden yet"; phần chỉ cục bộ (xóa token, bỏ cấp item) đã làm.
- Vault của team hosted.
- Báo `keyChanged` cho MCP khi khóa đổi (`secretChanged` của Node): vẫn Gap, chưa làm trong lượt này.
- P0 (fixture HTTP/SSE/SQLite, so crate connector/rust): chưa làm trong lượt này.
- Thẻ xin khóa, phần cần lượt bot đang chạy, trả 501 "This backend does not … yet" trước mọi bước ghi (nên thẻ không bị kẹt ở `alreadySaved`):
  - lưu giá trị từ thẻ và trao cho bot (`save`, `use`);
  - nối lại lượt bot đang dừng (`provided`, `resume`, `dismiss` khi thẻ chưa resume);
  - kết nối hộp thư từ thẻ email;
  - mở giá trị điện thoại niêm phong HPKE (`provide` với envelope mới);
  - kiểm khóa có tên lưu trong Settings;
  - chọn khóa khi đã nối 1Password/Bitwarden;
  - `/api/internal/request-credential` (công cụ của bot).
- Thẻ xin khóa: mọi trả lời có `cache-control: no-store` (Node chỉ đặt cho `saved`/`use`). Tham số chữ của lỗi đi qua `redact_credentials` như `redactParams` của Node, nhưng không quét giá trị khóa đang giữ trong bộ nhớ (Rust chưa giữ khóa nào cho thẻ). Nhánh đang chọn tính theo `load`/`isLinearPath`/`branchPath` của Node; riêng vòng lặp cha–con Node sẽ treo, Rust dừng lại.
- Lớp cách ly: nối vào dispatch; Claude khởi động/resume/đăng nhập trong sandbox; danh sách cho phép đo với engine thật; proxy ra mạng cho danh sách mạng (chưa viết, rủi ro đang mở); Keychain.
- Layout của lớp cách ly giờ tạo thư mục 0700 qua file descriptor của thư mục cha (`mkdirat`, `openat` với `O_NOFOLLOW`, `fchmod`): symlink cài vào giữa chừng bị từ chối, mode của đích symlink không bị đổi (test `a_layout_never_changes_the_mode_of_what_a_planted_link_points_at`). Kiểm `canonicalize` ở `verify` vẫn đi theo đường dẫn.
- Bot đứng thay (stand-in): Rust không phân biệt được nên trả "no such bot" chỗ Node trả "no such task".
- Lỗi ném ra từ kho: Rust trả 500 `{error}` / "Internal error"; dạng trả lời của Node cần đối chiếu ở lượt so.
- `saveSecret` trả bản ghi bị thay có thứ tự khóa hơi khác Node (`refOnly` ở cuối).

## Proxy ra mạng theo từng bot (26/12, trên cloud Linux)

**Trạng thái: đã viết, chưa so với Node, chưa nối vào dispatch.** Node không có sandbox nên không có gì để so; phần này chỉ có unit test.

- `src/engine/egress.rs` (`cfg(unix)`): proxy HTTP `CONNECT` cho một bot, nghe trên `127.0.0.1` cổng ngẫu nhiên, token ngẫu nhiên 32 byte cho mỗi proxy (bắt buộc qua `Proxy-Authorization: Basic`, so hằng thời gian, `Debug` không in token). Chỉ mở đường hầm tới host và cổng mà quy tắc của bot liệt kê; kiểm quy tắc trước khi phân giải tên, rồi kiểm lại từng địa chỉ đã phân giải: quy tắc thường không bao giờ tới loopback, dải riêng, link-local và các địa chỉ nội bộ khác (chặn DNS rebinding), chỉ quy tắc đã đồng ý địa chỉ nội bộ mới tới được. Nối tới đúng địa chỉ đã kiểm, không phân giải lần hai. Không phục vụ HTTP thường (405), đầu request tối đa 8 KiB (431), tối đa 64 đường hầm cùng lúc, có hạn giờ đọc đầu, phân giải và kết nối.
- `NetworkPolicy` (`isolation/network.rs`) dùng chung một hàm phân loại địa chỉ nội bộ với proxy (`egress::is_internal_address`) và cài `EgressRules`: endpoint đánh dấu `internal()` mới được tới địa chỉ nội bộ.
- Chưa làm: `launch()` chưa khởi động proxy, Seatbelt chưa cho engine tới cổng proxy, engine chưa nhận `HTTPS_PROXY`. Nên mạng của bot vẫn chặn hết như trước.

Đã chạy trước commit: `cargo fmt`; `cargo check --locked --all-features --all-targets` trên Linux; `cargo check --locked --all-targets` cho đích `aarch64-apple-darwin` (biên dịch chéo từ Linux, chỉ check, không link); 13 unit test `engine::egress` đạt trên Linux. Đã thử 5 lỗi cố ý (bỏ kiểm địa chỉ nội bộ, bỏ kiểm token, bỏ kiểm quy tắc, mất byte gửi trước trả lời, sai một dải IPv4): test bắt cả 5. Chưa chạy: unit test mới trong `isolation/network.rs` (module chỉ biên dịch trên macOS), Clippy, release.

## `keyChanged` cho MCP

Vẫn Gap. Node (`mcp-servers-host.ts` `keyChanged`) tăng số lần khởi động lại và kiểm lại mọi MCP server dùng khóa Vault vừa đổi. Rust chưa có theo dõi sức khỏe hay đếm khởi động lại cho MCP server (vùng của `D3`), nên không có gì để báo mà không đụng dispatch.

## Fixture P0 và crate `connector/rust`

Không viết code mới. Cả hai là bài so e2e với Node, để lượt cuối:
- Ghi fixture HTTP, SSE và trạng thái SQLite từ Node mốc bằng dữ liệu giả, bắt đầu với `A1` và `B1`, rồi phát lại trong test Rust.
- `connector/rust-interop.test.ts` (crate `omb-connector` của upstream đối với Team Cloud Node), cùng unit test của crate (`cargo test --manifest-path connector/rust/Cargo.toml --locked`).

## Lượt cuối, thêm cho phần này

7. Proxy ra mạng: nối vào `launch()`, cho Seatbelt mở đúng cổng proxy, chạy engine thật trong sandbox qua proxy với máy chủ giả trên loopback, và unit test của `isolation/network.rs` trên macOS.
8. Clippy `--all-features` cho `engine::egress`.

## Ghi chú

- Bảng hậu tố tên miền trong `src/login_site/trie.rs` sinh từ tldts 7.4.18 (MIT, ghi công trong file) bằng `scripts/psl_from_tldts.py`. Khi viết, Node chỉ được dùng làm oracle lúc phát triển để lấy kết quả mong đợi của test; sản phẩm không chạy Node.
- Không sửa file của phiên khác; `workspace.rs` chỉ thêm dòng nối route, `origin.rs` chỉ thêm route D1, `workspace_backup.rs` chỉ đổi `mod gcm` thành `pub(crate)`.
