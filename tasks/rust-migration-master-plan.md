# Roadmap migration Rust và desktop Rune cho OpenMausBot

Giao việc và cập nhật trạng thái backend trong [backlog 35 task](rust-execution-2026-12-21.md). Roadmap phân bổ công việc cho bốn agent theo tuần. Sau S04, dùng số đo thực tế để ước lượng lại các sprint sau.

## Điều phối sau audit ngày 25/12/2026

Mốc audit `6627e119`, cập nhật theo đầu nhánh `39dc97f2`, đối chứng Node 0.1.213 theo [upstream.lock](../verification/upstream.lock). M1 còn mở. Trong [35 mục](rust-execution-2026-12-21.md), chỉ F3 đã đóng theo phạm vi ngày 24/12. Mỗi dòng dưới đây ghi phần đã có ở mốc audit và việc cần kiểm tiếp. **Đã viết** là có code và test, **đã tích hợp** là có trên nhánh chung, **đã đối chiếu** cần log cùng ứng viên, **nghiệm thu** cần đủ điều kiện mục 5.1. Không suy ra tỷ lệ hoàn thành từ số commit.

| Thứ tự và người phụ trách | Đã có ở mốc audit | Việc tiếp theo và bằng chứng cần thu |
|---|---|---|
| D · P0, P1, R1, R2 | [Kiểm kê cũ](../verification/baselines/2026-12-25-p1-inventory/README.md) ở `b123260e`, đã cách 128 commit. Test inventory trượt do route đổi file. | Sửa 9 tham chiếu trong 6 nhóm. Kiểm tra riêng inventory và chạy mục 5.4 trên ứng viên cuối. Đối chiếu từng mục trong 55 nhóm, 157 tham chiếu `acceptanceTests` và các mục mới. |
| A · A2, B1 | [Codex và ACP](../verification/baselines/2026-12-25-codex-rest/README.md) đã tích hợp một phần. | Kiểm model trong cấu hình native, refresh token, catalog, failover và lựa chọn task. Dùng CLI giả cho A2, provider thật ở R4. |
| C · B3, B2 | [Move](../verification/baselines/2026-12-25-move-kinds/README.md) đã viết, chưa so lượt cuối. | So khóa Unicode, MCP theo máy, header tùy chỉnh, lease hết hạn, xóa bot đang chạy và undo trên format 2/3. |
| B · E5 | [Lần chạy E5](../verification/baselines/2026-12-25-e5-rest/README.md) ghi HTTP 422 thay vì 201, lỗi khởi động fixture và các lỗi format 2. | Tách lỗi cài gói khỏi lỗi fixture. So `github-link-import`, `task-writes`, quyền Ask, dữ liệu sau restart và các ca import còn 501. |
| B · D1, D2 | Có [isolation](../backend/rust/src/engine/isolation.rs), chưa nối dispatch. | Giữ dispatch tắt. Hoàn thiện proxy theo bot, kiểm Keychain, MCP, cây tiến trình và 12 tình huống sandbox. P0 còn fixture HTTP/SSE/SQLite và connector. |
| C · C1, C2, E7, E9 | Đã bỏ khóa MCP khỏi môi trường Unix. Data cần feature `data`, runtime thiếu phạm vi đọc. | Kiểm tiến trình con thật, quyền phone/admin, các 501 và relay. Thử đọc chéo hội thoại, file đính kèm, đường dẫn ngoài và thông báo Data. |
| A–D · D3, E3, E4, E6, E8 | Cả năm nhánh đã được tích hợp. | Kiểm quyền và persistence trên ứng viên cuối. Đối chiếu các gap còn lại trong báo cáo từng mục. |
| D · P2, P3, F1–F4, R3–R6 | F3 đã đóng. F4 có Electron opt-in. | Kiểm máy sạch, điện thoại thật, standalone, ký gói, rollback và hiệu năng cùng artifact. R5 chờ M1, R6 chờ cả ủy quyền desktop. |

Điều phối viên giữ hàng đợi build duy nhất. Tối đa ba agent cùng làm, ưu tiên A2 và B3. B4 và E2 giữ phân công riêng. Các mục khác tiếp tục theo bảng mục 3. Lịch 68 sprint là dự toán, chỉ cập nhật ngày hoàn thành khi có số đo công thực tế và thời gian chờ theo mục 2.3.

### Kết quả lượt triển khai sau audit

| Mục | Phần đã triển khai | Việc còn mở |
|---|---|---|
| P1, R1, R2 | Sửa 14 tham chiếu route qua hai mốc và cập nhật scanner module Rust. Inventory đạt 13/13 với Node đã ghim. Kiểm kê phụ thuộc đạt 8/8. Kịch bản đối chiếu chọn mỗi file một lần trong lượt chạy thử bằng lệnh giả. | Cập nhật bằng chứng từng nhóm trên ứng viên cuối và chạy kịch bản với binary thật. |
| A2 | Model native Codex trong `config.toml` được chọn nếu CLI có liệt kê. | Chạy `codex-startup`. Catalog tùy chỉnh, refresh token ChatGPT và failover còn mở. |
| B3 | Chuẩn hóa `providerKeys` theo Node, gồm khóa Unicode và giá trị sai kiểu. | Chạy `move-verify-secrets`, `move-manifest` và các bài chuyển bot còn lại. |
| E5 | Cài avatar đã kiểm tra từ gói nhập, giữ quyền Ask. Sửa fixture `task-writes` bị dừng trước POST cuối. | Chạy `github-link-import`, `task-writes`. Các lỗi format 2 chưa được đóng. |
| D1 | Nhánh chung đã có proxy egress theo danh sách cho phép của bot, bind loopback. | Chưa nối dispatch. `keyChanged` chờ cơ chế quản lý vòng đời MCP. |
| E7 | Nhánh chung đã thêm test tiến trình con dùng khóa giả, quyền phone/admin và các route iCloud, Postiz và app triggers. | Chạy `conversation-writes`, các tình huống quyền phone/admin của Connectors, iCloud, Postiz và X. Các gap 501 còn trong báo cáo E7. |
| E9 | `data_load` qua MCP cấp quyền một file cho hội thoại đang gọi. 28 bài Data đạt, gồm test ngăn dùng lại quyền đọc file. | Chạy `wire-data`. Thêm tình huống đọc file của hội thoại hiện tại và từ chối file của hội thoại khác trong lượt cuối. Folder, glob, SQL đọc file tùy ý và thông báo Data vẫn mở. |
| P2 | ADB nhận Samsung SM-S901E, Android 14, MausBot 3.0.3 (30005) từ Google Play. Kiểm đường USB reverse với fixture loopback rồi gỡ chuyển tiếp. | Chạy luồng app phát hành trên artifact ứng viên theo [giao thức thiết bị](../verification/physical-device-protocol.md). |

`cargo check --locked --all-features --all-targets` đạt. Lượt kiểm chứng R2–R4, fuzz và benchmark vẫn cần chạy trước khi xét M1. Không đổi bản Node mặc định hay mở dispatch cho người dùng.

### Gộp hai worktree Claude còn local

- `a2-codex-rest` (`2e1d6656`) được ghi vào lịch sử cùng các thay đổi local. Giữ dispatcher trên nhánh chung vì đã hỗ trợ cả ACP và HTTP API. Bổ sung phát lại ảnh cũ khi dựng lại hội thoại cho ACP có hỗ trợ ảnh. Grok chỉ bỏ qua ảnh cũ khi runtime không nhận ảnh. Nếu tin mới có ảnh, lượt chạy vẫn trả lỗi rõ ràng.
- `b3-move-kinds` (`6627e119`) được ghi vào lịch sử cùng bản sửa local. Giữ đường cài gói trên nhánh chung vì đã lưu ảnh qua bộ lưu attachment dùng chung, kiểm quota, hỗ trợ mascot và xóa ảnh khi cài lỗi.
- Đưa ca dựng lại hội thoại ACP với ảnh cũ, tin mới có ảnh và gói có avatar vào lượt đối chiếu cuối. Chưa đóng A2 hoặc E5.

### Bổ sung ngày 26/12 sau khi gộp

| Mục | Phần đã viết | Tình huống cần đối chiếu trong lượt cuối |
|---|---|---|
| A2 | Kiểm lại danh tính cấu hình và credential trước và sau truy vấn model Codex. Chọn model OpenAI khai báo tường minh bằng id CLI, hoặc bằng dòng `openai::model` nếu CLI chưa liệt kê. | Chạy `codex-startup` với cấu hình hoặc credential đổi giữa lượt truy vấn, khởi động lại với cache tùy chỉnh và chọn model để bắt đầu lượt. Xem [ghi chú A2](../verification/baselines/2026-12-26-a2-codex-catalog/README.md). |
| B3 | Kiểm bot và phòng ban dưới lease khi cập nhật tạm dừng. Xóa dấu tạm dừng riêng của bot khi xóa bot, giữ trạng thái tạm dừng của phòng ban. | So thao tác tạm dừng cạnh tranh với lượt xóa, thứ tự frame, và trạng thái sau restart khi phòng ban vẫn bị tạm dừng. |
| E5 | Lưu brief của gói nhóm cùng danh mục phòng ban, có journal cho format 2 và 3. | Nhập nhóm có brief, kiểm dữ liệu sau restart và Node mở lại, phục hồi lần ghi gián đoạn, và nhập gói cá nhân có brief. Các tính năng gói còn bị từ chối vẫn mở. |
| E6 | Phát `home-widget.deleted` khi gỡ widget và khi xóa bot sở hữu widget. Phát `extension-login` cho desktop quản trị khi danh sách yêu cầu thay đổi. | So thứ tự sau `bot.deleted`, danh sách widget sau restart, và SSE extension khi tạo, từ chối hoặc hết hạn cho quản trị viên và thành viên. Ghim widget từ lượt bot vẫn chờ dispatch. |
| E9 | Nối SSE `data` theo quyền xem bot. `data_load` qua MCP nhận thư mục và glob của hội thoại. Tab Data cho quản trị viên chạy SQL đọc file đã kiểm tra trong thư mục hội thoại chính bằng đường dẫn tuyệt đối. | Chạy `wire-data` với thư mục nhiều định dạng, glob đệ quy và glob không khớp, symlink, file bí mật, hội thoại khác, live SSE và replay. So tab Data khi đang chọn hội thoại phụ, cả quyền quản trị viên và thành viên. Đường dẫn SQL tương đối vẫn mở. |

Lượt tích hợp đầu đạt `cargo fmt --all`, `cargo check --locked --all-features --all-targets` và 53 unit test. Thay đổi nạp thư mục đạt hai unit test Data, gồm lượt nạp CSV và JSON thật bằng DuckDB trong fixture. Đối chiếu Node và thử điện thoại ở đợt nghiệm thu cuối theo quyết định 13.

### Lượt ưu tiên failover, sandbox và SQL tương đối

| Mục | Phần đã viết | Việc còn mở và tình huống đối chiếu cuối |
|---|---|---|
| A2 | Dispatch lưu trạng thái đăng xuất và giới hạn model hoặc credit mà driver báo. Lượt thành công gỡ trạng thái liên quan và cập nhật mốc chờ đã lưu của hội thoại. | Còn giới hạn toàn tài khoản, chọn provider dự phòng theo cấu hình, gửi lại an toàn và trả hội thoại về provider gốc. So thứ tự fallback, model vắng mặt, lỗi trước và sau thao tác có tác dụng phụ, đăng nhập lại và restart. [Ghi chú A2](../verification/baselines/2026-12-26-a2-limit-holds/README.md) |
| D1 | Đường tạo tiến trình Claude nhận policy Seatbelt cho engine giả trên macOS với feature `contract-fixture`. Từ chối policy sai hoặc sandbox lỗi ngay tại đường chạy fixture. | Nối policy vào dispatch với engine thật, cách ly probe, kiểm egress, Keychain, MCP và cây tiến trình theo [quyết định sandbox](../verification/sandbox-decision.md). |
| E9 | Tab Data của quản trị viên phân giải đối số file tương đối dạng literal trong các hàm đọc CSV, JSON, NDJSON và Parquet của DuckDB. Chỉ cấp file thuộc phạm vi hội thoại chính và giữ SQL gốc khi lưu thẻ. | So `wire-data` trên tab đang chọn hội thoại phụ, SQL chứa CTE và literal ngoài hàm đọc, file bí mật, symlink và SSE sau reconnect. Các biểu thức đường dẫn, glob SQL và cú pháp đọc file ngầm cần kiểm riêng. |

## 1. Kiến trúc đích và mục tiêu

Chuyển backend, Companion và phần điều phối agent runtime sang Rust. Desktop Dayfold và Nếp dùng chung host Rust và giao diện [Rune](https://github.com/anomalyco/rune) trên macOS arm64 và Windows x64. C++ chỉ dùng cho module hoặc bridge có nhu cầu cụ thể.

### Quyết định kiến trúc đã chốt

| Thành phần | Hiện tại | Kiến trúc đích |
|---|---|---|
| Backend | Node.js + Rust đang migration | Rust |
| Companion | Node.js + Rust đang migration | Rust |
| Agent runtime | Engine integration hiện tại | Rust orchestration và runtime độc lập |
| Relay và connector | TypeScript + Rust song song | Rust, dùng `omb-relay` và `omb-connector` của upstream sau khi kiểm parity |
| Hosted cloud (`cloudflare/`) | Cloudflare Workers | Ngoài phạm vi, C2 và F1 thay bằng relay tự quản |
| Desktop host | Electron | Rust với adapter cho từng OS |
| Desktop UI | React + TypeScript | Rune, dùng chung mã UI |
| UI logic | TypeScript | Application state dùng chung bằng Rust |
| Native integration | Electron APIs | API hệ điều hành, bridge C++ khi cần |
| Browser pane | Electron Chromium | Browser process riêng, host native điều khiển qua CDP nếu D1 đạt |
| Storage | SQLite + JSON | Giữ tương thích định dạng hiện tại |
| Desktop build | Electron Builder | Cargo và đóng gói theo từng OS |
| Mobile | App đã phát hành | Giữ nguyên client và protocol |
| Web UI | React | Giữ cho workflow trình duyệt được hỗ trợ |

Rune là framework UI đã chốt. D1 kiểm chứng cùng một bản Rune trên cả hai nền tảng và ghi kết quả về UI, browser pane, accessibility và đóng gói trong ADR. Ghi lý do và ranh giới interop cho từng module C++ được chọn. [Kế hoạch desktop](../docs/plans/desktop-host-migration/README.md)

### Quyết định của chủ dự án

Chỗ nào trong roadmap hoặc file thực thi ghi khác thì theo phần này.

**Quy ước ghi quyết định (24/12/2026).** Mọi quyết định đã chốt được ghi vào đây kèm ngày, rồi push lên `codex/rust-backend-replay-baseline` ngay để cả team biết. Commit đó chỉ gồm tài liệu. Repo công khai, nên không ghi tên người, email, đường dẫn máy hay thông tin tài khoản.

#### 21/12/2026

- **Kiểm tra CI chạy local:** các bước kiểm tra chạy trên máy phát triển, không cần chạy trên GitHub. Mọi chỗ ghi "trên CI" trong hai file kế hoạch nghĩa là chạy cùng bộ lệnh đó ở máy, trên cùng SHA, và lưu log làm bằng chứng. Thử trên nền tảng khác theo quyết định 24/12 bên dưới.

#### 23/12/2026

- **Quyền của bot cài từ gói (`E5`):** bot cài từ gói cộng đồng giữ mức `ask`, dù Node cho `full`. Đây là khác biệt có chủ ý với Node, không phải lỗi cần sửa.

#### 24/12/2026

1. **Docker:** chủ dự án build trực tiếp, không qua Docker. `F3` không còn cần build thử image Docker, và image chưa được kiểm.
2. **Linux:** chạy thật trên Linux được hoãn, chưa là điều kiện đóng mục lúc này. Kết quả trên Linux vẫn ghi là chưa kiểm.
3. **Thứ tự nền tảng:** xong macOS rồi mới tới Windows. Điều kiện Windows của các mục vẫn giữ.
4. **Provider:** `A2` đóng bằng CLI giả. Một lượt chạy thật cho từng provider chuyển sang `R4`, bắt buộc trước khi phát hành.
5. **Luôn hỏi khi [#9726](../verification/sandbox-decision.md) còn mở:** bot cài từ gói luôn ở mức `ask`, kể cả khi người dùng đã đặt mức mặc định khác cho bot mới. Bot thường cũng luôn hỏi trước khi chạy lệnh, dù Node mặc định `full`. Mức quyền sau khi #9726 đóng chưa được quyết.
6. **Thứ tự provider (`A2`):** sau Claude, Rust chạy được Codex trước. Thứ tự các provider còn lại chưa quyết.
7. **Không chạy lại test đã đạt:** commit đã test đạt thì không chạy lại. Code đổi hoặc vừa gộp thì vẫn phải test.
8. **Nguồn dữ liệu của `E9`:** tạm chặn Excel, SQLite và URL cho tới khi milind-soni/OpenMausBot#9726 xong. Rust giữ nguyên việc từ chối như hiện tại.
9. **Thứ chỉ chủ dự án chuẩn bị được thì làm sau cùng:** tài khoản Claude để thử cùng việc duyệt quyền mạng và Keychain (`D1`), điện thoại thật (`P2`), chứng chỉ ký app của Apple (`F4`) và máy Windows. Các mục khác tiếp tục với dữ liệu và CLI giả. Đây chỉ là đổi thứ tự, không bỏ điều kiện nào: `D1`, `P2`, `F4` và phần Windows vẫn mở tới khi kiểm đủ, dispatch Claude vẫn tắt mặc định, chưa phát hành.
10. **Bớt test đầy đủ:** mỗi lần push chỉ cần test Rust và các bài so với Node liên quan tới phần vừa đổi hoặc vừa gộp, đều phải đạt. Bộ test đầy đủ so với Node chạy khi migration xong hết, và vẫn bắt buộc trước khi phát hành.
11. **Phân công `B4` và `E2`:** hai task này do hai phiên riêng trên máy khác làm, trên nhánh `rust/team2-b4-history` và `rust/team2-e2-automation`. Mỗi phiên push lên `codex/rust-backend-replay-baseline` một lần, khi xong cả goal, và không sửa `cloud_send`, `coordinator_wake`, `runtime_record`, các file `move_*`, `workspace_backup` và hai file kế hoạch. Phiên đang làm `B3` không làm hai task này.

#### 25/12/2026

1. **Làm liên tục:** làm tới khi xong master plan mới dừng. Xong một mục thì làm luôn mục kế tiếp, không dừng chờ giữa các mục. Mục nào cần chủ dự án quyết hoặc làm tay thì ghi lại, hỏi gọn một lần, rồi làm mục khác trong lúc chờ. Các quyết định và giới hạn đã chốt trước đó, cùng phân công `B4` và `E2`, giữ nguyên.
2. **Mốc so sánh:** giữ Node 0.1.213 (`7e949472abb5b3d55549423665845e325070de2a` trong [upstream.lock](../verification/upstream.lock)), chưa chuyển sang 0.1.216 (`692cf55a94c80be86fa7ce01fcf1360fa0b21739`). Xong master plan theo 0.1.213 rồi mới gộp phần mới của upstream một lần.
3. **CLI:** không port CLI Node sang Rust, không mở phiên và không thêm mục CLI vào kế hoạch.
4. **Crate `markdown` 1.0.0** (markdown-rs, giấy phép MIT): được thêm để đóng các Gap Markdown của `B4`. Làm trên nhánh `rust/team2-b4-markdown`; phiên đó cũng nhận `E7`, phần còn lại của `E5` và `E9`, fixture `P0`, và so crate `connector/rust`.
5. **`E7`:** địa chỉ máy chủ giả của Netlify và Google chỉ nhận loopback 127.0.0.1. `OMB_TEST_GITHUB_API` không có trong bản release. Email từ chối điện thoại không có quyền admin; dò máy chủ thư không thêm crate DNS, mật khẩu chỉ gửi qua TLS có chứng chỉ hợp lệ. Gỡ trang Netlify đang hiện trong thẻ hội thoại trả 501. Composio giữ tắt.
6. **`E9`:** tab Data dùng thư mục của hội thoại chính. `data_load` đọc thư mục và file đính kèm của hội thoại đang gọi. Đường dẫn tuyệt đối bên ngoài tiếp tục bị từ chối, khác Node có chủ ý.
7. **`E5`:** bỏ qua trường lạ như Node, port đọc link GitHub công khai, làm export trước `/api/teams/import`.
8. **`C2`:** `serve --relay` để Gap.
9. **Số agent:** tối đa 3 subagent chạy cùng lúc, `A2` và `B3` trước. Phần của các subagent còn lại giữ nguyên và chờ tới lượt.
10. **Bớt build và test**, thay nhịp kiểm tra trước đây ở chỗ nào khác nhau:
    - Khi đang viết, chỉ dùng `cargo check` và test của đúng module vừa sửa, không build release giữa chừng.
    - Trước khi push, chạy một lượt duy nhất cho cả mục: `cargo fmt --check`; Clippy `--all-features`; `test-without-node.sh --features data`; `cargo check` ở cấu hình mặc định; build release một lần rồi các bài so với Node liên quan trực tiếp tới route vừa thêm.
    - Lượt đó có lỗi thì sửa và chỉ chạy lại bước lỗi cùng các bài bị ảnh hưởng.
    - Gộp `codex` không xung đột và không đụng cùng file: chỉ `cargo check` và test của module mình. Có đụng thì chạy lại các bài liên quan.
    - Không chạy lại phần đã đạt trên cùng code. Commit chỉ có tài liệu thì không test.
    - Để tới lượt test đầy đủ cuối: ba cấu hình Clippy còn lại, `test-without-node.sh` bản mặc định, mẫu ngẫu nhiên số lượng lớn, fuzz. Lượt đầy đủ này vẫn bắt buộc trước khi phát hành.
    - Không được bỏ: các bài so với Node về quyền, đường dẫn file, dữ liệu ghi xuống đĩa và khóa bí mật.
    - README ghi rõ phần nào đã chạy, phần nào để tới lượt cuối; không ghi "đạt" cho phần chưa chạy.
11. **Viết hết code trước, test để cuối** (từ chiều 25/12), thay điểm 10 và các quy tắc kiểm tra cũ ở chỗ nào khác nhau:
    - Mỗi mục viết code, viết luôn test và bài so với Node, nhưng chưa chạy bài so. Trước khi commit chỉ cần `cargo fmt`, `cargo check --all-features --all-targets`, và unit test của module đụng tới quyền, đường dẫn file, dữ liệu ghi xuống đĩa hoặc khóa bí mật. Chưa cần Clippy, build release hay `test-without-node.sh`.
    - Báo cáo ghi "đã viết, chưa so với Node" kèm danh sách bài cho lượt cuối. Không ghi "đạt", không đánh dấu xong mục nào. Lượt test đầy đủ cuối vẫn bắt buộc trước khi phát hành.
    - Đạt mức trên thì push thường lên `codex/rust-backend-replay-baseline`, không force. Phần dở của `D3`, `E3`, `E4`, `E6`, `E8` được commit và push lên nhánh riêng cho từng mục.
    - Giữ nguyên: tối đa 3 subagent, `A2` và `B3` trước, mỗi lúc một build, không cấp quyền rộng hơn Node, không bật dispatch cho người dùng, không phát hành, Node giữ 0.1.213.
12. **Chuyển giao `E5`, `E7`, `D1`:** phần còn dở của phiên trên máy kia giao cho phiên điều phối trên máy này, làm sau `A2` và `B3`, theo điểm 11. Thay phần phân công ở điểm 4. Chỉ dùng máy chủ giả trên loopback và khóa giả, không thêm crate, Composio giữ tắt.
    - `E5`: hai bài đang trượt, `github-link-import` (lúc cài từ link) và một bài trong `task-writes`.
    - `E7`: test tiến trình con thật không thấy `OMB_MCP_SIGN_IN_KEY`; quyền điện thoại và admin cho Connectors, iCloud, Postiz, X và các mục `E7` ở Companion, không rộng hơn Node; các trả lời 501 còn lại (đăng xuất MCP, đăng nhập iCloud, kiểm khóa và đăng xuất Postiz, app triggers); hai file `gcm.rs` dùng chung `workspace_backup/gcm.rs`, giữ nguyên định dạng file; fuzz target chỉ viết và `cargo check`.
    - `D1`: proxy ra mạng theo danh sách của từng bot, thành module riêng, chưa nối vào dispatch; fixture `P0` HTTP/SSE/SQLite và so crate `connector/rust`; `keyChanged` cho MCP nếu làm được mà không đụng dispatch, không thì giữ Gap.
13. **Không test e2e** (tối 25/12): không chạy test e2e hay bài so với Node, và không viết thêm bài loại đó. Mỗi mục chỉ ghi tên tình huống cần so vào danh sách cho lượt cuối trước khi phát hành. Fixture `P0` và so crate `connector/rust` chỉ làm phần cần cho code, còn lại vào danh sách đó. Vẫn giữ `cargo fmt`, `cargo check` và unit test của phần quyền, đường dẫn file, dữ liệu ghi xuống đĩa và khóa bí mật. Lượt test đầy đủ cuối vẫn bắt buộc trước khi phát hành.

### Kiến trúc tổng thể

```mermaid
flowchart TB
    subgraph Desktop["Native desktop"]
        UI["Rune UI"]
        Host["Rust desktop host"]
        OS["Native OS integration"]
        Browser["Isolated browser process"]

        UI --> Host
        Host --> OS
        Host --> Browser
    end

    Mobile["Published mobile app"]
    Web["Existing web client"]

    subgraph Backend["Rust backend"]
        API["HTTP / SSE / WebSocket"]
        Auth["Authorization"]
        Workspace["Workspace and storage"]
        Engine["Engine orchestration"]
        Automation["Scheduler and automation"]
        Tools["MCP / ACP / integrations"]
    end

    Companion["Rust Companion"]
    DB["SQLite and workspace files"]

    Host --> API
    Web --> API
    Mobile --> Companion
    Companion --> API
    API --> Auth
    Auth --> Workspace
    Auth --> Engine
    Auth --> Automation
    Auth --> Tools
    Workspace --> DB

    Engine --> Bot1["Isolated bot 1"]
    Engine --> Bot2["Isolated bot 2"]
    Engine --> Bot34["Isolated bot 34"]
```

### Mục tiêu nghiệm thu

| Chỉ tiêu | Điều kiện bắt buộc |
|---|---|
| Backend RSS | ≤ 30.000.000 byte |
| Runtime đồng thời | 34 bot thực sự hoạt động |
| Tổng tài nguyên 34 bot | ≤ 1.000.000.000 byte |
| Feature parity | 55 nhóm inventory được xử lý đầy đủ |
| Acceptance coverage | Truy vết đủ 157 mục hiện có và các mục phát hiện thêm |
| Security | Không còn blocker Critical hoặc High |
| Node.js | Không cần cài trên máy người dùng, không thành phần nào chạy bằng Node |
| Rust development | Build và test Rust thuần không cần Node |
| Desktop | Host Rust và UI Rune trên cả hai OS |
| Desktop platforms | macOS arm64 và Windows x64 |
| Server platforms | macOS arm64 trước, rồi Windows x64; Linux VPS hoãn |
| Rollback | Khôi phục được trên artifact thực tế |
| Mobile | Tương thích app phát hành |
| Standalone | Không phụ thuộc bắt buộc vào dịch vụ chính thức chưa được chấp thuận |

---

## 2. Tổ chức 4 agent và lịch sprint

### 2.1. Phân công cố định

| Agent | Vai trò | Giai đoạn backend | Giai đoạn desktop |
|---|---|---|---|
| **Agent A** | Core engineer | Storage, HTTP, SSE, workspace | Host native, application state, IPC |
| **Agent B** | Runtime engineer | Engine, sandbox, concurrency | Browser process, OS integration |
| **Agent C** | Client engineer | Companion, mobile, integrations | UI native, workflow, accessibility |
| **Agent D** | Integration engineer | CI, differential, benchmark, release | Platform CI, packaging, verification |

Agent D điều phối thứ tự tích hợp và kiểm chứng độc lập. Khi Agent D triển khai code, một trong ba agent còn lại review phần đó.

Người dùng giữ quyền quyết định những thay đổi sản phẩm, ngoại lệ bảo mật, UX và phát hành.

### 2.2. Capacity

- Một sprint kéo dài **1 tuần**.
- Mỗi agent có 5 ngày công dự kiến.
- 4 ngày dành cho task đã lên kế hoạch.
- 1 ngày dành cho review, sửa lỗi và tích hợp.
- Tổng capacity triển khai là **16 agent-days/sprint**.
- Mỗi agent chỉ thực hiện một task chính tại một thời điểm.
- Task lớn hơn 4 agent-days phải chia nhỏ.

Đây là đơn vị ước lượng khối lượng tương đối. Không giả định một AI agent có năng suất cố định tương đương một kỹ sư toàn thời gian.

### 2.3. Roadmap

| Phase | Nội dung | Sprint | Tuần | Agent-days |
|---|---|---|---:|---:|
| P0 | Baseline và hạ tầng kiểm chứng | S01–S04 | 4 | 64 |
| P1 | Rust core và storage | S05–S10 | 6 | 96 |
| P2 | Engine và security | S11–S16 | 6 | 96 |
| P3 | Companion và mobile | S17–S20 | 4 | 64 |
| P4 | OSS feature parity | S21–S30 | 10 | 160 |
| P5 | Backend production | S31–S36 | 6 | 96 |
| P6 | Runtime 34 bot | S37–S42 | 6 | 96 |
| P7 | Nền tảng desktop native | S43–S48 | 6 | 96 |
| P8 | Chuyển workflow sang Rune | S49–S60 | 12 | 192 |
| P9 | Packaging và release | S61–S68 | 8 | 128 |
| **Tổng** | **272 lượt phân công** | **68 sprint** | **68** | **1.088** |

### Các mốc dự kiến

| Milestone | Sprint dự kiến |
|---|---:|
| Hoàn thành baseline | S04 |
| Rust core ổn định | S10 |
| Engine và security | S16 |
| Rust Companion | S20 |
| Full OSS parity | S30 |
| Rust backend production | S36 |
| Runtime 34 bot | S42 |
| Nền tảng desktop native | S48 |
| Hoàn thành UI Rune | S60 |
| Native desktop release | S68 |

### Điều phối theo phụ thuộc thực tế

68 tuần × 16 ngày công là **trần phân bổ 1.088 ngày công** nếu lấp đầy mọi ô. Bốn agent đã được xếp kín. Chạy đồng thời chỉ rút ngắn lịch khi loại được việc lặp, giảm thời gian chờ hoặc hoàn thành một phần sớm. Dùng S01–S68 làm mốc tham chiếu khi đổi thứ tự. Đóng phần đã có bằng chứng theo đúng phạm vi, kéo việc tiếp theo lên và bỏ lượt trùng ở tuần cũ. Ghi tuần thực tế ở backlog.

| Khi đủ đầu vào | Việc có thể chạy song song | Điều kiện tích hợp |
|---|---|---|
| Có artifact đối chứng đã kiểm digest | A làm A1, B làm D1, C làm C1, D xác minh P0 và P1. Mỗi người dùng bản sao fixture riêng. | D chỉ tuần tự hóa build dùng chung và merge. Mỗi máy có một hàng đợi release, chạy test đọc độc lập trên cùng binary. |
| Có fixture availability và dữ liệu format 2/3 | A thử B1 trước khi A2 hoàn tất. B tiếp tục sandbox. C thử C2 và F1 khi chờ thiết bị. D kiểm B2 và R3 trên bản sao. | B1 cần A2 thật và transaction B2. D2 cần B2, A1 và quyền D1 để nghiệm thu production. |
| Contract từng module ổn định | Agent rảnh lấy E1, E10, F2, F3 hoặc thử F4. E2–E9 có thể bắt đầu từ contract độc lập. | Mỗi route cần qua quyền và persistence trước merge. E5 publishing cần quyết định ADR 0002. C2 và F1 cần bằng chứng hosted. |
| Có bản đóng gói thử | P2, R3, F3 và kiểm tra installer chạy trên máy riêng. Dành máy đo riêng cho P3. | R2–R4 chạy lại trên cùng ứng viên cuối. Lỗi bảo mật, rollback, mobile và hiệu năng vẫn chặn nghiệm thu tương ứng. |
| M1 đạt và desktop được phép bắt đầu | A chạy R5 với B kiểm isolation. C làm D0 về UI, D khóa artifact và CI desktop. Nếu thiếu artifact Windows hoặc chưa được phép, cả đội làm R5. | D1 desktop cần D0 trên cả hai OS. Sau D2 desktop, A/C làm D3, B làm D4, D kiểm M01–M12 theo phần. D5 chờ D3 và D4. |

Trong giai đoạn giao nhau, C và D chuyển phần thời gian dự kiến cho R5 sang D0. A và B nhận phần đo và kiểm chứng R5 còn lại khi có chỗ. Từng tuần vẫn giới hạn bốn người, mỗi người một việc chính. Dành máy riêng cho bài đo 34 bot. Tên D0–D6 trong phần desktop thuộc [kế hoạch desktop](../docs/plans/desktop-host-migration/README.md).

Cuối mỗi tuần ghi ngày công thực, thời gian chờ build/review/thiết bị, số lần chạy lại và phần được nghiệm thu. Sau S04, ước lượng thời gian còn lại bằng cách xếp các phần chưa đạt vào bốn lịch theo phụ thuộc, gồm cả chi phí kiểm chứng. Lấy ngày hoàn thành muộn nhất, đối chiếu với cận dưới là giá trị lớn hơn giữa tổng ngày công còn lại chia năng lực thực mỗi tuần và thời gian chuỗi phụ thuộc dài nhất. Ghi riêng thời gian chờ bên ngoài chưa xác định.

## 3. Ánh xạ backlog với lịch 68 sprint

Một mã như S07-A chỉ ô của agent A ở tuần 07. Khi giao việc, dùng ID trong backlog, ví dụ B1 cho phần chọn model ở S07-A và tạo task ở S08-A. Một ID có thể trải qua nhiều tuần. Dấu / nối các ID cùng dùng kết quả của một ô. Các mã P0–P3 trong bảng là ID của backlog. Số phase chỉ thứ tự triển khai.

Các ô cùng hàng có thể chạy song song trên fixture riêng sau khi chốt contract. R1 áp dụng cho từng thay đổi, kể cả khi ô chỉ ghi ID tính năng. S37–S42 ghi khối lượng R5 trước khi điều chuyển sang D0. R6 chuyển sang các mốc D0–D6 của [kế hoạch desktop](../docs/plans/desktop-host-migration/README.md) sau khi backend và Companion đạt nghiệm thu và có ủy quyền.

| ID backlog | Phạm vi | Lượt phân công dự kiến |
|---|---|---|
| `P0` | Build sạch và chuẩn đối chiếu | S01-A, S01-D, S03-A |
| `P1` | Kiểm kê | S02-D, S30-D |
| `P2` | App phát hành | S02-C, S17-D, S18-D, S19-D, S20-D, S35-C |
| `P3` | Đo trước khi tối ưu | S04-D, S33-B, S33-D, S34-B |
| `A1` | Khởi động và SSE | S01-A, S02-A, S04-A, S05-A, S05-D, S06-A, S06-D |
| `A2` | Provider và model | S05-B, S06-B, S13-B, S14-D |
| `B1` | Tạo và chọn task | S03-A, S04-A, S07-A, S08-A |
| `B2` | Workspace và lưu trữ | S03-D, S05-C, S06-C, S07-B, S08-B, S11-A, S12-A |
| `B3` | Vòng đời bot | S07-C, S08-C, S09-B, S10-B |
| `B4` | Lịch sử | S09-A, S09-C, S10-A, S10-C |
| `C1` | Companion | S01-C, S04-C, S13-C, S17-A, S17-B, S17-C, S18-A, S18-B, S18-C, S19-A, S20-A |
| `C2` | Relay và push | S03-C, S19-C, S20-C |
| `D1` | Cách ly bot | S01-B, S02-B, S03-B, S04-B, S11-B, S11-C, S11-D, S12-B, S12-C, S12-D, S16-D, S35-B |
| `D2` | Gửi, duyệt và dừng | S13-A, S13-C, S13-D, S14-A, S14-B, S14-C, S15-B, S15-C, S15-D, S16-B, S16-C, S35-B |
| `D3` | API và công cụ nội bộ | S15-A, S16-A |
| `E1` | Ba module còn ở unit test | S21-A, S22-A, S22-D |
| `E2` | Tự động hóa | S21-B, S21-C, S21-D, S22-B |
| `E3` | Cộng tác | S23-A, S23-B, S23-C, S23-D, S24-A, S24-B, S24-C, S24-D |
| `E4` | Skill và bộ nhớ | S25-A, S25-B, S26-A, S26-B |
| `E5` | Gói cộng đồng | S25-C, S25-D, S26-C, S26-D |
| `E6` | Trình duyệt và app cục bộ | S27-B, S27-C, S28-B, S28-C, S28-D |
| `E7` | Tích hợp ngoài | S27-A, S27-D, S28-A, S28-D |
| `E8` | Media và cuộc họp | S29-C, S30-C |
| `E9` | Data workspace | S29-A, S29-B, S29-D, S30-A, S30-B |
| `E10` | Giao diện và sử dụng | S22-C |
| `F1` | Standalone | S03-C, S19-B, S20-B, S20-D |
| `F2` | Backup và restore | S09-D, S10-D |
| `F3` | Loại Enterprise | S32-D |
| `F4` | Electron và đóng gói | S31-A, S31-B, S31-C, S32-A, S32-B, S32-C, S36-C |
| `R1` | Từng thay đổi | S01-D, S03-D, S07-D, S14-D, S16-D |
| `R2` | Ứng viên tích hợp | S31-D, S34-D, S35-D |
| `R3` | Rollback | S04-D, S08-D, S33-A, S34-A, S36-A |
| `R4` | Nghiệm thu backend | S33-C, S34-C, S35-A, S36-B, S36-C, S36-D |
| `R5` | Sau khi backend đạt | S37–S42 · A–D |
| `R6` | Mốc desktop riêng | S43–S68 · A–D |

### Phase 0 — Baseline và verification

**Mục tiêu:** Xác định chính xác phần Rust hiện có, phần còn thiếu và cách chứng minh migration thành công.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S01 | `P0/A1` Ghi golden startup và tái hiện frame thiếu | `D1` Kiểm tra cách ly và ca đọc hợp lệ | `C1` Tái hiện lỗi paired và standalone typed-code | `P0/R1` Kiểm digest, chạy lại nhóm lỗi và phân loại lỗi khởi động Node |
| S02 | `A1` Sửa thứ tự, kiểm cursor và reconnect | `D1` Policy và môi trường engine | `P2` So T1–T5, ưu tiên thiết bị thật | `P1` Audit độc lập inventory và kiểm tra phạm vi đã có |
| S03 | `P0/B1` Fixture SQLite và saved model | `D1` Thử enforcement từ spawn | `C2/F1` Relay, VPN, push khi chặn dịch vụ chính thức | `B2/R1` Đối chiếu lease với TLA+ và Z3 |
| S04 | `A1/B1` Chạy lại differential và retry lỗi ghi | `D1` Kiểm subprocess và sandbox khởi động lỗi | `C1` Partial, Stop, reconnect và revoke | `P3/R3` Đo baseline và diễn tập rollback trên artifact thử |

**Checklist nghiệm thu P0**

- Build Rust từ checkout sạch.
- Có tập test Rust thuần được xác nhận.
- CI đọc SHA từ [upstream.lock](../verification/upstream.lock) để dựng Node OSS đối chứng và kiểm tra SHA của artifact trước mọi phép so sánh. Mốc v0.1.213 hiện dùng `7e949472abb5b3d55549423665845e325070de2a`.
- Binary Node tiền nhiệm 0.1.213 được xác nhận riêng.
- Inventory phát hiện được module bị bỏ sót.
- Có test tái hiện sai khác startup config.
- Có bằng chứng ban đầu cho #9726.
- Có số đo RSS, startup, streaming và reconnect.
- Đã ghi nhận những giới hạn của mobile app phát hành.
- Đối chiếu phạm vi desktop với kế hoạch desktop native.

**Đầu ra:** Baseline có thể tái lập và backlog được hiệu chỉnh theo khoảng cách thực tế.

---

### Phase 1 — Rust core và persistence

Bắt đầu từng phần khi fixture P0 liên quan sẵn sàng.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S05 | `A1` Startup config và SSE ordering | `A2` Provider availability | `B2` Workspace format 2/3 | `A1` Startup differential suite |
| S06 | `A1` SSE retention và reconnect | `A2` Model catalog và login refresh | `B2` Workspace lease và stale lease | `A1` Snapshot race và slow-client test |
| S07 | `B1` Saved model và task selection | `B2` SQLite transaction và receipt | `B3` Bot create, update, pause | `R1` Storage fault injection |
| S08 | `B1` Prepared task và atomic create | `B2` Journal repair và crash recovery | `B3` Bot placement và move | `R3` Node/Rust switchback hai layout |
| S09 | `B4` Fork, branch, edit và retry | `B3` Bot deletion, Stop và tombstone | `B4` Search, pagination, attachment | `F2` Backup consistency và WAL |
| S10 | `B4` Rewind và conversation switching | `B3` Undo và interrupted operations | `B4` Read mark và asset authorization | `F2` Restore và full data integrity audit |

**Checklist nghiệm thu P1**

- SSE không mất event trong lúc snapshot.
- Cursor reconnect hoạt động đúng.
- Client chậm không làm tăng bộ nhớ không giới hạn.
- Provider bị xóa và saved model khác mặc định được xử lý đúng.
- Không có task được tạo một phần khi SQLite lỗi.
- Mỗi workspace chỉ có một writer.
- Format 2 và 3 đều hoạt động.
- Retry không ghi trùng operation.
- Crash recovery giữ transcript và receipt.
- Node tiền nhiệm đọc và ghi tiếp được dữ liệu Rust.
- Backup hỏng không ghi đè workspace tốt.

**Module chính:** `events`, `workspace`, `workspace_lease`, `registry`, `engine`.

---

### Phase 2 — Engine và security

D1 bắt đầu ở S01. Tích hợp engine theo các điều kiện D2 ở mục 2.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S11 | `B2` Authorization theo ingress | `D1` Sandbox macOS từ spawn | `D1` Tách HOME, temp và config | `D1` Tự động hóa test #9726 |
| S12 | `B2` Resource grant và session revoke | `D1` Sandbox Linux | `D1` Credential và network isolation | `D1` Secret exposure và permission audit |
| S13 | `D2` Send, queue và turn lifecycle | `A2` Engine invocation parity | `C1/D2` Desktop/mobile stream delivery | `D2` Fake-engine differential |
| S14 | `D2` Settlement, resume và steer | `D2` Stream parser và redaction | `D2` Approval Allow/Deny | `A2/R1` Lượt CLI giả từng provider và tool-result benchmark |
| S15 | `D3` Bot API, rotate và revoke | `D2` Stop và process-tree cleanup | `D2` Approval race và timeout | `D2` Kill, crash và orphan verification |
| S16 | `D3` MCP, ACP và hooks | `D2` Engine recovery và resume | `D2` Reconnect và pending approval | `D1/R1` Full security matrix và deviation review |

**12 ca bắt buộc cho #9726**

- Đọc `.env` của bot khác bị từ chối.
- Đọc ngoài workspace qua shell bị từ chối.
- Đọc Git history của project khác bị từ chối.
- Không thoát phạm vi qua symlink.
- Subprocess chịu cùng giới hạn.
- Không kế thừa credential ngoài quyền.
- Không đọc config hoặc session của bot khác.
- Không gọi dịch vụ chưa được cấp quyền.
- Sandbox khởi động lỗi thì bot không chạy.
- Bot đọc và ghi workspace của mình được.
- Engine startup, authentication và resume hoạt động.
- 34 bot không rò dữ liệu chéo.

**Checklist nghiệm thu engine**

- Một turn chỉ có một kết quả cuối.
- Stop đúng turn ID.
- Stop sai ID không ảnh hưởng turn khác.
- Không còn process con sau khi đã xác nhận dừng.
- Không tự cấp lại approval sau restart.
- Secret không xuất hiện khi bị chia thành nhiều fragment.
- Tool result 12 MiB và CPU watchdog đạt kiểm tra.
- Mỗi provider được hỗ trợ có bằng chứng chạy thật.

Giữ Claude dispatch tắt cho người dùng trong khi còn blocker bắt buộc. Ca 34 bot kiểm tra isolation sớm tại S16 và xác nhận lại cùng ngân sách bộ nhớ ở P6.

---

### Phase 3 — Rust Companion và mobile

Pairing và lọc response chạy độc lập. Nghiệm thu chat mobile cần authorization, stream và engine lifecycle.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S17 | `C1` Device và backend session authority | `C1` Noise pairing và reconnect | `C1` Desktop pairing workflow | `P2` Mobile topology T1–T3 |
| S18 | `C1` Mobile routes và response filtering | `C1` Device trust, revoke và registry recovery | `C1` Standalone pairing | `P2` Mobile topology T4–T5 |
| S19 | `C1` Mobile task, transcript và attachment | `F1` Hosted credential, telemetry và listener | `C2` LAN, VPN, relay và push | `P2` Physical mobile acceptance |
| S20 | `C1` Read mark và SSE reconnect | `F1` Standalone network audit | `C2` Network switching và background recovery | `P2/F1` Mobile regression và hosted decision |

**Ma trận kiểm thử**

| ID | Backend | Companion | Mục đích |
|---|---|---|---|
| T1 | Node | Node | Đối chứng |
| T2 | Rust | Node | Xác định sai khác backend |
| T3 | Rust | Rust | Nghiệm thu Companion |
| T4 | Node | Standalone | Đối chứng direct |
| T5 | Rust | Standalone | Nghiệm thu direct |

**Checklist nghiệm thu P3**

- Pair thiết bị mới.
- Kết nối thiết bị đã pair.
- Revoke có hiệu lực.
- Mobile hiển thị partial trước settlement.
- Stop giữa stream hoạt động.
- Approval từ điện thoại hoạt động.
- Upload và download đúng quyền.
- Reconnect khi đổi mạng.
- Đánh giá push khi màn hình khóa.
- Có bằng chứng từ app thật trên thiết bị vật lý.
- Không phát sinh request hosted ngoài phạm vi cho phép.

Emulator và reference client dùng để chẩn đoán khi chưa có điện thoại. Nghiệm thu thiết bị thật vẫn phải thực hiện.

---

### Phase 4 — Hoàn thành tính năng OSS

Chọn từng nhóm theo contract cần dùng ở mục 2.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S21 | `E1` Cache administration | `E2` Scheduler và routines | `E2` Notifications | `E2` Scheduler recovery |
| S22 | `E1` Diagnostics và announcements | `E2` Webhook và Sentinel | `E10` Appearance và usage | `E1` Admin API differential |
| S23 | `E3` Room và membership | `E3` Delegation và lifecycle | `E3` Collaboration board | `E3` Multi-bot integration |
| S24 | `E3` Mention và conversation sharing | `E3` Hold, resume và cancellation | `E3` Undo và room event sync | `E3` Authorization và isolation |
| S25 | `E4` Skill discovery và precedence | `E4` Tool permission và skill execution | `E5` BotMRR import | `E5` Import privacy audit |
| S26 | `E4` Agent memory và skill history | `E4` Multi-step skill recovery | `E5` Team export và org library | `E5` Community publishing verification |
| S27 | `E7` Connected apps | `E6` Browser và computer permission | `E6` Extension access | `E7` Outbound-data audit |
| S28 | `E7` Email và Netlify | `E6` Origin, session và cancellation | `E6` Local apps và app grants | `E6/E7` Offline và expired-grant test |
| S29 | `E9` Data sources, table và sheet | `E9` SQL và MCP data access | `E8` Image, video và voice | `E9` Data compatibility |
| S30 | `E9` Chart, persistence và reopen | `E9` Data cancellation và memory bounds | `E8` Meeting notes và recovery | `P1` Full inventory reconciliation |

#### S21–S22. Automation và administration

- Gắn ba module đang ở mức unit test vào production runtime.
- Kiểm tra cache administration qua HTTP thật.
- Đảm bảo diagnostics không lộ secret.
- Routines không chạy trùng sau restart.
- Webhook giữ đúng authentication và retry.
- Sentinel, notifications, usage limit và theme khớp hành vi.

#### S23–S24. Collaboration

- Room nhiều bot.
- Membership và responder selection.
- Mention.
- Delegation.
- Hold và resume.
- Conversation sharing.
- Board và undo.
- Không có quyền đọc chéo ngoài phạm vi.

#### S25–S26. Skills và community

- Skill precedence.
- Tool grant.
- Bộ nhớ độc lập từng bot.
- Skill nhiều bước.
- Recovery khi bị ngắt.
- Import legacy và BotMRR v2.
- Export personal và team.
- Round trip giữ room, bot, skill và routine.
- Org library.
- Phương án community publishing được kiểm chứng và chấp thuận.

#### S27–S28. Integrations

- Connected apps.
- Browser và computer.
- Browser extension.
- Local apps.
- Email.
- Netlify.
- Revoke, expired permission và offline.
- Audit dữ liệu gửi ra ngoài.

#### S29–S30. Media và data

- Image, video và voice.
- Meeting notes.
- Data sources theo inventory.
- Table, sheet và chart.
- MCP data operations.
- Save, reopen và cancel.
- File access đúng quyền.

**Gate P4:** Tất cả 55 nhóm đều có disposition rõ ràng và bằng chứng tương ứng. Những hành vi chưa có phương án thay thế được giữ mở trong registry.

---

### Phase 5 — Production Rust backend

Đóng gói thử ngay khi có binary. Nghiệm thu production chờ các phase 1–4.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S31 | `F4` Electron supervisor và Rust child | `F4` Audit Node runtime dependency | `F4` Build Electron + Rust package | `R2` CI release matrix |
| S32 | `F4` Private stdin, PID và shutdown | `F4` Loại dependency Node hệ thống | `F4` Installer và cập nhật | `F3` License và OSS artifact audit |
| S33 | `R3` Upgrade từ Node 0.1.213 | `P3` Profile RSS và allocations | `R4` macOS arm64 acceptance | `P3` Paired benchmark |
| S34 | `R3` Interrupted upgrade và rollback | `P3` Buffer và sustained-load optimization | `R4` Lượt thật từng provider (Linux VPS hoãn) | `R2` Full differential matrix |
| S35 | `R4` Đóng lỗi core còn tồn | `D1/D2` Đóng blocker engine và sandbox | `P2` Physical mobile regression | `R2` Clean-checkout release verification |
| S36 | `R3` Final storage switchback | `R4` Nghiệm thu 30 MB | `F4/R4` Final installer acceptance | `R4` Release evidence và opt-in decision |

**Checklist nghiệm thu P5**

- Release binary không chứa fixture route.
- Electron gọi Rust backend đúng PID.
- Owner credential đi qua private channel.
- Port conflict, crash, restart và quit hoạt động.
- Khởi động trên máy không có Node.js hệ thống.
- Gói desktop chạy trên máy không cài Rust toolchain hoặc Node hệ thống.
- Package không chứa thành phần Enterprise ngoài quyền.
- Cài mới và nâng cấp thành công.
- Rollback sau khi Rust ghi dữ liệu thành công.
- Backend peak RSS đồng thời không vượt 30.000.000 byte.
- Không có performance regression đã xác nhận.
- Các provider, desktop và mobile cần thiết đều được kiểm chứng thật.

**Milestone M1: Rust backend và Companion đủ điều kiện phát hành.**

Phát hành opt-in và thay đổi mặc định là hai quyết định riêng.

---

### Phase 6 — Independent runtime cho 34 bot

**Phụ thuộc:** M1.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S37 | Inventory mutable runtime state | Profile engine và sandbox | Workload concurrency | Benchmark 1 và 2 bot |
| S38 | Tách queue và session | Đánh giá mô hình process | Overlap instrumentation | Benchmark 4 và 8 bot |
| S39 | Tách lifecycle và event processing | Credential isolation | Concurrent workflow | Benchmark 16 bot |
| S40 | Recovery độc lập từng bot | Tối ưu tài nguyên bất biến | Crash và Stop từng bot | Benchmark 24 bot |
| S41 | Kiểm tra dữ liệu 34 bot | Full isolation 34 bot | Sustained concurrency | Benchmark 34 bot |
| S42 | Final runtime consistency | Fault containment | Client responsiveness | Nghiệm thu giới hạn 1 GB |

### Quy tắc runtime

Mỗi bot sở hữu độc lập:

- Mutable state.
- Credential.
- Authorization context.
- Session.
- Queue.
- Task set hoặc event loop.
- Lifecycle.
- Recovery.

Chỉ chia sẻ tài nguyên bất biến được phép như executable code, thư viện và tài nguyên chỉ đọc. Áp dụng ADR 0004 cho mọi đề xuất dùng chung process.

### Ma trận benchmark

| Bot đồng thời | Mục tiêu |
|---:|---|
| 1 | Chi phí tối thiểu |
| 2 | Phát hiện shared state |
| 4 | Đo độ tăng tài nguyên |
| 8 | Xác định bottleneck đầu tiên |
| 16 | Kiểm tra scaling |
| 24 | Kiểm tra contention |
| 34 | Nghiệm thu cuối |

Ngân sách trung bình lý thuyết khoảng 29,41 MB mỗi bot trước khi trừ chi phí nền và tài nguyên dùng chung. Đây là ràng buộc lập kế hoạch, chưa phải kết quả benchmark.

**Gate P6**

- 34 bot có thời gian thực thi chồng nhau.
- Không tuần tự hóa để đạt giới hạn RAM.
- Không chia sẻ mutable state trái phép.
- Một bot crash không làm sai trạng thái 33 bot còn lại.
- Tính đủ engine, helper, sandbox và tài nguyên bắt buộc.
- Tổng mức sử dụng đáp ứng 1.000.000.000 byte.
- Không giảm bảo mật để đạt giới hạn.

**Milestone M2: Independent agent runtime đạt nghiệm thu.**

---

### Phase 7 — Nền tảng desktop native

**Phụ thuộc:** M1 và quyết định bắt đầu desktop. Có thể chạy D0 cùng R5 theo phân công ở mục 2.

#### Kiến trúc desktop đề xuất

```text
dayfold-desktop/
├── rust-artifacts.lock.json
├── Cargo.toml
├── Cargo.lock
├── src/
│   ├── main.rs
│   ├── ui/                # Component và màn hình Rune dùng chung
│   ├── host/              # State, supervisor và transport
│   └── platform/          # Adapter macOS và Windows
├── tests/                 # Kịch bản parity và fixture dùng chung
├── packaging/
└── .github/workflows/
```

D0 dựng CI trên hai nền tảng. D1 chốt toolchain, cách build, test và đóng gói từng app. Ước lượng lại P8–P9 sau D1 dựa trên khối lượng UI dùng chung và tích hợp riêng từng OS.

**Ranh giới trách nhiệm**

| Thành phần | Trách nhiệm |
|---|---|
| UI Rune | Layout, component, binding hiển thị và interaction |
| Application state dùng chung | Dữ liệu UI, navigation và lifecycle |
| Supervisor native | Start, stop, restart Rust backend |
| Transport native | HTTP, SSE, WebSocket |
| Browser controller | CDP, capture, input và profile |
| Platform adapter | Native integration macOS, Windows |
| Workspace importer | Phát hiện và nhập workspace cũ |

Giữ backend và Companion dưới dạng release artifact riêng để giữ đúng ownership, khả năng nâng cấp và rollback hiện có.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S43 | Khởi tạo project Rust và khóa phiên bản Rune | Đánh giá API native theo OS | Inventory toàn bộ React UI | Desktop CI và baseline manifest |
| S44 | Rust artifact lock và launch | Browser process inventory | Electron screenshot baseline | Windows recovery và M09 baseline |
| S45 | HTTP/SSE client native | CDP frame capture prototype | Prototype sidebar và chat bằng Rune trên hai OS | Signed macOS sandbox spike |
| S46 | WebSocket và reconnect | Hai browser pane độc lập | IME, keyboard và screen reader | So hiệu năng và chốt ADR |
| S47 | Supervisor native cho production | Owner credential và IPC boundary | Trạng thái shell native | M01/M02 validation |
| S48 | Lease, shutdown và crash recovery | Origin và process security | Remote workspace và reconnect | Desktop foundation gate |

**Checklist nghiệm thu P7**

- Host Rust và UI Rune build được trên macOS arm64 và Windows x64.
- ADR ghi phiên bản Rune, toolchain và cấu hình đóng gói theo OS. Với mỗi module C++ được chọn, ADR ghi nhu cầu, ranh giới interop và ca kiểm thử.
- Không có embedded WebView.
- Rust release artifact được xác minh SHA-256.
- Private credential không xuất hiện trong UI hoặc browser process.
- Chat streaming, Stop và approval hoạt động.
- Hai browser pane có profile độc lập.
- Kiểm chứng được CDP capture, input và proxy recovery.
- Có kết quả App Sandbox trên bundle ký.
- Có benchmark so với Electron.
- ADR xác nhận tính khả thi trước khi mở rộng UI production.

Nếu browser prototype hoặc sandbox không đạt, dừng phần desktop phụ thuộc và giữ Electron cho tới khi giải quyết được.

---

### Phase 8 — Chuyển toàn bộ workflow React sang Rune

**Phụ thuộc:** nền tảng desktop native đạt nghiệm thu.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S49 | Application state dùng chung | Window controls và menu | Design tokens dùng chung cho Rune | Visual baseline harness |
| S50 | Navigation và workspace | Shortcut và focus | Sidebar, bot và thread list | Theme, DPI và locale |
| S51 | Transcript model và pagination | File picker và drag/drop | Chat composer | Chat behavior differential |
| S52 | Send, edit, retry và rewind | Clipboard và file access | Message, stream và approval card | M04 và chat visual review |
| S53 | Bot CRUD và placement | Native credential store | Bot editor và provider settings | Credential isolation |
| S54 | Provider state và preferences | Login, rotate và revoke | Settings, onboarding và pairing | M05/M06 acceptance |
| S55 | Browser lifecycle | CDP capture và input | Native browser pane | Browser parity |
| S56 | Browser permission và download | Proxy, popup và teardown | Local app window và viewer | M03 và browser benchmark |
| S57 | Room, team và delegation | Tray và notifications | Room và collaboration UI | Multi-bot UI verification |
| S58 | Automation và Sentinel state | Sleep/wake và login item | Skills, memory và library | M07 và integration review |
| S59 | Import workspace và SQLite WAL | Import permissions và recovery | Media, meetings và data UI | Import consistency |
| S60 | Import transaction và retry | Native helper cleanup | First-run import và UI edge states | Full M11 UI parity audit |

### 8.1. Danh sách UI bắt buộc

| Nhóm | Thành phần cần chuyển |
|---|---|
| Foundation | Color, typography, spacing, radius, icon, focus |
| Shell | Window chrome, sidebar, navigation, workspace |
| Chat | Composer, transcript, Markdown, code, attachment |
| Interaction | Stop, retry, rewind, approval, selection |
| Bot | Create, edit, delete, pause, move, restore |
| Provider | Model selection, authentication, availability |
| Settings | Theme, appearance, account, permission |
| Mobile | Pairing, device list, revoke |
| Collaboration | Room, team, mention, delegation, board |
| Automation | Routine, schedule, webhook, Sentinel |
| Community | Catalog, import, export, publishing |
| Skills | Skill list, detail, memory, history |
| Browser | Navigation, pane, input, popup, download |
| Local apps | Viewer, app grant, secondary window |
| Data | Table, sheet, chart, data source |
| Media | Image, video, voice và meeting |
| System | Tray, notification, shortcut, login item |
| Onboarding | Welcome, import, retry, empty workspace |
| Edge states | Loading, empty, disconnected, error, permission denied |

### Giữ đúng UI/UX của bản Electron

Mỗi màn hình native phải giữ giao diện và cách thao tác của bản Electron đóng gói đã khóa ở D0. Dùng [DESIGN.md](../DESIGN.md) khi triển khai. Nếu quy tắc thiết kế và màn hình hiện hành khác nhau, ghi rõ điểm lệch để review trước khi đổi. Phạm vi thay đổi đã chốt gồm nhập dữ liệu lần đầu theo M08 và nhận diện Dayfold, Nếp theo M12. Hộp thoại hệ điều hành phải giữ ý nghĩa, lựa chọn và kết quả thao tác.

1. **S43–S44.** Agent C lập danh sách màn hình, trạng thái và thao tác. Agent D khóa ảnh, video và kịch bản đối chứng trên macOS arm64 và Windows x64. Mỗi cặp so sánh dùng cùng OS, DPI, kích thước cửa sổ, ngôn ngữ, theme, backend, Companion và dữ liệu cô lập.
2. **S45–S60.** Với từng màn hình, nối application state và callback vào component Rune rồi kiểm tra trên từng OS. So ảnh cạnh nhau về bố cục, phân cấp, mật độ, kiểu chữ, màu, khoảng cách, biểu tượng, nhãn và vị trí điều khiển. Kiểm tra cả giao diện sáng và tối, cửa sổ hẹp, nội dung dài, trạng thái trống, đang tải, lỗi và mất kết nối.
3. **Trước khi merge từng phần UI.** Quay lại cùng thao tác trên hai bản cho sidebar, chat, settings, menu, browser pane, duyệt quyền và kết nối lại. Kiểm tra điểm bắt đầu, thứ tự và số bước, phản hồi, vị trí cuộn, focus, phím tắt, gõ tiếng Việt qua IME và trình đọc màn hình. Ví dụ, khi dừng giữa lúc bot trả lời, người dùng phải tìm thấy Stop ở vị trí quen thuộc, dừng đúng lượt và thấy ngay trạng thái đã dừng.
4. **S60 và trước khi mở opt-in.** Agent D tổng hợp cặp ảnh hoặc video, kết quả review trực tiếp và cách xử lý từng sai khác. Chạy lại kịch bản với người dùng đại diện trên gói phát hành, ghi tỷ lệ hoàn thành không cần trợ giúp, lỗi, thời gian và điểm cần hỗ trợ. Giữ M11 mở khi còn sai khác chưa xử lý hoặc thiếu bằng chứng. [Ma trận M11 và quy trình đánh giá](../docs/plans/desktop-host-migration/acceptance.md)

### 8.2. Nhập dữ liệu từ ứng dụng cũ

- Khi phát hiện dữ liệu cũ, hỏi người dùng một lần về việc nhập.
- Nếu đồng ý, nhập tự động sang workspace mới.
- Nếu từ chối, tạo workspace trống và lưu lựa chọn.
- Giữ nguyên workspace nguồn.
- Nhập bot, conversation, attachment và cấu hình tương thích.
- Bao gồm các transaction SQLite đã commit còn nằm trong WAL.
- Không nhập credential, token hoặc device trust.
- Yêu cầu đăng nhập và ghép đôi lại.
- Xử lý thiếu quyền đọc và source đang được sử dụng.
- Retry khi import bị gián đoạn không tạo dữ liệu trùng.
- Electron vẫn mở được workspace gốc.
- Desktop native giữ được dữ liệu phát sinh sau import.

**Milestone M3: Desktop native đạt feature parity và UI parity.**

---

### Phase 9 — Packaging, rollout và phát hành

**Phụ thuộc:** P8 và native OS integration.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S61 | macOS signed bundle | Audit executable và dependency | Dayfold branding | License và attribution |
| S62 | Windows x64 installer | Update integrity | Nếp branding | M10/M12 verification |
| S63 | Native upgrade lifecycle | App Sandbox release validation | Signed-package import | M08 rollback rehearsal |
| S64 | Interrupted update recovery | Profile và credential isolation | Quay lại Electron | Desktop benchmark M09 |
| S65 | Khóa Rust release cuối | Final security audit | TestFlight build preparation | Clean-checkout reproducibility |
| S66 | Build release candidate | Update và downgrade test | Windows opt-in candidate | M01–M12 full matrix |
| S67 | Installation channel verification | Final process audit | Dayfold acceptance | Release manifest |
| S68 | Final integration fixes | Rollback verification | Nếp acceptance | Go/no-go theo từng tổ hợp |

### Ma trận nghiệm thu desktop

| ID | Nội dung |
|---|---|
| M01 | Startup, PID, port, crash, lease |
| M02 | IPC, owner authorization, transport |
| M03 | Browser pane, browser profile và proxy |
| M04 | Chat, streaming, Stop, approval |
| M05 | Navigation, keyboard, IME, accessibility |
| M06 | Credential và authentication |
| M07 | OS integration |
| M08 | Import, upgrade và rollback |
| M09 | Performance và memory |
| M10 | Build, dependency, license và artifact |
| M11 | Giữ đúng UI/UX Electron trên từng màn hình, có ảnh, video thao tác và kết quả thử với người dùng |
| M12 | Branding, locale và distribution |

### Ma trận release

| Sản phẩm | OS | Kiến trúc | Kênh |
|---|---|---|---|
| Dayfold | macOS | arm64 | Mac App Store |
| Dayfold | Windows | x64 | Signed installer |
| Nếp | macOS | arm64 | Mac App Store |
| Nếp | Windows | x64 | Signed installer |

Mỗi tổ hợp phải có quyết định phát hành riêng. Thực hiện TestFlight và App Review cho macOS theo kế hoạch phân phối đã ghi trong repo.

**Milestone M4: Desktop native thay thế Electron trong bản phát hành đạt nghiệm thu.**

---

## 4. Quy trình làm việc cho 4 agent

### 4.1. Chu kỳ một sprint

Chốt phạm vi và test tái hiện khi nhận việc. Trước khi tích hợp, áp dụng điểm 11 và 13 ngày 25/12. Ghi tình huống cần đối chiếu cho lượt cuối. Người review nhận phần nhỏ tiếp theo ngay khi rảnh. Merge sau khi đạt kiểm tra áp dụng. Cuối tuần dành cho hồi quy tích hợp và điều chỉnh lịch.

### 4.2. Branch và worktree

Mỗi agent dùng worktree riêng.

```text
openmuse/
openmuse-agent-a/
openmuse-agent-b/
openmuse-agent-c/
openmuse-agent-d/
```

Quy tắc đặt branch:

```text
rust/s01-a-clean-build
rust/s01-b-sandbox-audit
rust/s01-c-mobile-streaming
rust/s01-d-reference-baseline

desktop/s43-a-native-host
desktop/s43-b-platform-audit
desktop/s43-c-ui-inventory
desktop/s43-d-platform-ci
```

- Một task có một owner chính.
- Một file dùng chung chỉ có một writer trong cùng thời điểm.
- Agent D quản lý integration queue.
- Mỗi máy chỉ chạy một release build đồng thời.
- Không dùng dữ liệu hoặc phiên ứng dụng thật của người dùng để kiểm chứng.
- Khi bị chặn bởi dependency, agent chuyển sang task độc lập tiếp theo trong cùng phase.

### 4.3. Cross-review

| Implementation | Reviewer chính |
|---|---|
| Agent A | Agent D |
| Agent B | Agent A |
| Agent C | Agent B |
| Agent D | Agent C |

Các thay đổi liên quan đến security, storage và rollback cần người review độc lập với implementation. Interaction thay đổi cần review trực tiếp trên app thật.

### 4.4. Bàn giao

Ghi kết quả theo ID trong backlog 35 task. Mỗi lần tích hợp ghi owner, reviewer, SHA gốc và ứng viên, lệnh kiểm tra, kết quả trước và sau sửa, log, benchmark, thời gian chờ build, blocker và bước tiếp theo.

Ví dụ B1 do A thực hiện và D review. Sau A2, dùng workspace format 2 và 3 để kiểm tra saved model, provider bị xóa, prepared task, lỗi SQLite, retry và restart. Đối chiếu Node, kiểm tra ghi nguyên tử rồi xác nhận Node tiền nhiệm mở và ghi tiếp được. Chỉ đóng B1 khi toàn bộ điều kiện của B1 đạt.

## 5. Quality gates và verification

### 5.1. Definition of Done

Các điều kiện dưới đây áp dụng khi nghiệm thu. Trước commit, làm theo điểm 11 và 13 ngày 25/12.

- Upstream behavior được xác định.
- Test tái hiện được lỗi hoặc chứng minh implementation hiện tại đã đúng.
- Thay đổi giới hạn trong phạm vi task.
- Unit test đạt.
- Integration test đạt.
- Differential test đạt.
- Workflow thật được chạy trên môi trường cô lập.
- Controlled fault được phát hiện đối với kiểm tra quan trọng.
- Không có regression hiệu năng đã xác nhận.
- Không làm giảm bảo mật.
- Cross-review hoàn tất.
- Inventory và deviation registry được cập nhật.
- Evidence có thể tái lập.

Test fixture không thay thế bằng chứng production. Những task thuần tài liệu hoặc kiểm kê sử dụng kết quả audit tương ứng.

### 5.2. Chọn kiểm tra theo hành vi thay đổi

Đây là lịch kiểm chứng đề xuất cho R1 và R2. Người viết bổ sung bài kiểm tra trên PR và ghi rõ bài chưa chạy. D điều phối các lượt dài trên worker riêng. Gắn kết quả với SHA nguồn, digest binary, phiên bản công cụ, fixture và seed. Mỗi test ghi dữ liệu vào thư mục cô lập. Dùng [quy trình fixture](../docs/verification/README.md) và tài khoản thử được phép.

| Khi nào và ai chịu trách nhiệm | Cách kiểm tra | Điều kiện đạt |
|---|---|---|
| A, C · Mỗi thay đổi API, SSE, engine hoặc UI | Snapshot/expect và golden test. Ghi đầu ra từ Node đã khóa hoặc ảnh Electron D0. Chỉ chuẩn hóa thời gian, đường dẫn tạm và ID biến thiên, giữ quan hệ ID, thứ tự event, quyền và side effect. | Reviewer xem diff trước khi thay golden. Thay đổi có chủ ý cần lý do và bằng chứng. Với UI, chạy cả luồng M11. |
| Chủ module · Mỗi thay đổi contract | Kiểm status, schema, payload, scope và lỗi của HTTP, SSE, WS, CLI, MCP hoặc IPC. Differential chạy cùng kịch bản trên hai bản sao cùng seed, so cả SQLite, journal và receipt sau restart. | So trực tiếp với Node ở CI, gồm ca được phép và bị từ chối. Ghi sai khác vào [registry](../verification/deviation-registry.md). Với lỗi an toàn đã biết của Node, dùng yêu cầu bảo mật làm chuẩn. |
| A, B, C · Mỗi thay đổi logic trạng thái | Dùng proptest cho retry, phân trang, redaction xuyên fragment và revoke. So từng bước của chuỗi send, queue, approve, Stop, crash và resume với mô hình độc lập. | Một receipt cho cùng thao tác, tối đa một kết quả cuối mỗi turn, quyền thu hồi có hiệu lực. Lưu seed và chuỗi phản ví dụ tối giản thành test hồi quy. [Mô hình lịch sử](../backend/rust/src/workspace/history/model_tests.rs) |
| Chủ parser · PR và mỗi đêm | Trên PR chạy target đổi trong 60 giây. Mỗi đêm chạy 600 giây mỗi target trên worker cách ly. A phụ trách sse_replay và registry_roster. B nhận redact_credentials và harness_json. C nhận yamux_frames, companion_handshake, device_store và manifest_frontmatter. | Cấm crash, treo, vượt giới hạn hoặc sai bất biến. Thu nhỏ input lỗi, thêm vào corpus và chạy lại trên bản sửa. Ghi thời lượng thực và target bị bỏ qua. [8 target libFuzzer](../backend/rust/fuzz/README.md) |
| Reviewer · Trước merge phần quan trọng | Mutation testing trong worktree dùng một lần. Dùng cargo-mutants theo module hoặc [mutant có chủ đích](../verification/state-mutations.py). Thử bỏ kiểm tra quyền, bỏ ghi receipt hoặc phát kết quả cuối hai lần. | Test gốc xanh, lỗi được phát hiện đúng nguyên nhân, bản phục hồi xanh. Mutant sống làm đổi hành vi cần test mới. Reviewer ghi lý do nếu tương đương. Tách lỗi build và timeout khỏi số lỗi test bắt được. |
| D · Ứng viên tích hợp | Chạy lại toàn bộ differential, contract, corpus hồi quy và kiểm tra model liên quan trên cùng SHA. Đổi dependency, toolchain hoặc upstream thì xác minh lại bộ đầy đủ. | Lưu số pass, fail, skip, todo, thời gian và log. Ca bắt buộc bị bỏ qua hoặc kết quả chưa rõ giữ mở. Xác nhận trên artifact production qua entry point thật. |

### 5.3. Bất biến, mô hình và chứng minh

| Phạm vi | Công việc và người thực hiện | Bằng chứng cần giao |
|---|---|---|
| B2, D2, C1 · Design by contract | A, B, C ghi tiền điều kiện, hậu điều kiện và bất biến tại ranh giới sở hữu. Ví dụ ghi workspace cần lease hợp lệ và layout hỗ trợ. Thành công commit dữ liệu cùng receipt. Lỗi giữ nguyên trạng thái đã commit và không phát event thành công. | Kiểu dữ liệu hoặc kiểm tra runtime thực thi điều kiện. Test cả đường hợp lệ, từ chối, lỗi I/O và retry sau crash. |
| B2 · TLA+ và TLC, bắt đầu S03 | D đối chiếu từng bước [WorkspaceLease](../verification/formal/WorkspaceLease.tla) với Rust hiện tại và Node trong upstream.lock. Bổ sung trường hợp parent nhả lease khi child đang khởi động, Linux tái sử dụng PID và crash giữa claim. | Ghi config, biên trạng thái, giả định fairness nếu kiểm liveness và số trạng thái đã duyệt. Kiểm tối đa một writer. Chuyển trace lỗi thành test thực thi trên fixture. Đánh giá lại [kết quả cũ](../verification/formal/RESULTS.md) dùng mốc 0674580e. |
| B2, D2 · Z3 | A kiểm claim và delegation, B kiểm settlement trong [các đặc tả SMT](../verification/formal/smt/). Chạy lại khi đổi predicate, transition hoặc schema. So quyết định của mô hình với code Rust. | Giả định có nghiệm, phủ định mệnh đề cần chứng minh vô nghiệm. Lưu phản ví dụ khi có nghiệm. Kết quả unknown, timeout hoặc thiếu đối chiếu code giữ mở. [Các bất biến hiện có](../verification/state-invariants.md) |
| D2 · Lean 4, thử nghiệm giới hạn ở S14 | B mô hình hóa phép chuyển trạng thái của một turn với ID cố định. Chứng minh bằng quy nạp trên mọi chuỗi hữu hạn hợp lệ rằng số lần commit kết quả cuối tối đa là một, kể cả retry và recovery. D review giả định và đối chiếu với model test Rust. | Khóa toolchain, lưu định lý và lệnh kiểm tra, không dùng sorry hoặc axiom tự thêm. Ghi rõ giả định commit nguyên tử. Kiểm giả định này bằng fault injection SQLite. Chỉ mở rộng khi tìm được khoảng trống ngoài TLC và SMT. |

TLC kiểm các trạng thái reachable trong cấu hình đã chọn. Z3 và Lean chứng minh mệnh đề trên biểu diễn và giả định đã nêu. Để áp dụng kết quả cho binary, cần chỉ ra liên hệ giữa các bước của mô hình với code, rồi kiểm lại khi code đổi. Bằng chứng mô hình không bao phủ tự động mọi đầu vào của ứng dụng hoặc hành vi OS.

### 5.4. Rust verification commands

Chạy từng khối từ thư mục gốc. Trong giai đoạn viết code, chạy thêm unit test của module liên quan đến quyền, đường dẫn, ghi đĩa hoặc khóa bí mật.

```bash
cargo fmt --manifest-path backend/rust/Cargo.toml --check
cargo check --manifest-path backend/rust/Cargo.toml --locked --all-features --all-targets
```

Lượt cuối trên máy đã chuẩn bị theo [README](../backend/rust/README.md#run-the-current-contracts) và [workflow](../.github/workflows/backend-rust.yml).

```bash
cd backend/rust

cargo clippy --locked --all-targets -- -D warnings

cargo clippy --locked --no-default-features \
  --all-targets -- -D warnings

cargo clippy --locked --features companion-direct \
  --all-targets -- -D warnings

cargo clippy --locked --features contract-fixture \
  --all-targets -- -D warnings

cargo clippy --locked --all-features \
  --all-targets -- -D warnings

cargo deny --locked check
./test-without-node.sh
./test-without-node.sh --features data
```

Đối chiếu đầy đủ với Node đã ghim. Kịch bản đặt `OMB_RUST_CONTRACT_BIN` và `OMB_RUST_FIXTURE_BIN` cùng trỏ đến bản fixture riêng, chạy `wire-data` với DuckDB rồi dựng lại bản mặc định cho SSE và các test còn lại. Bài B3 chờ lease thật hết hạn trong 10 phút.

```bash
pnpm install --frozen-lockfile
node verification/with-upstream.mjs bash backend/rust/scripts/check-contracts.sh
```

Ghi riêng các bài bị bỏ qua và lý do. Chạy tiếp fuzz, rollback trên gói thật, thiết bị và benchmark theo từng điều kiện nghiệm thu.

Khởi động fixture đối chứng:

```bash
node --experimental-strip-types scripts/control-omb.ts launch
```

CI desktop chạy `cargo build --release --locked` và `cargo test --locked` trong `dayfold-desktop` trên macOS arm64 và Windows x64. Ghi lệnh cụ thể của từng OS trong `dayfold-desktop` sau khi D1 chốt toolchain.

### 5.5. Performance gate

| Metric | Phương pháp |
|---|---|
| Startup | Cold và warm launch |
| First partial | Send đến partial đầu tiên |
| Streaming | Throughput và event latency |
| Stop | Request đến engine termination |
| Reconnect | Mất kết nối đến khi đồng bộ lại |
| Pairing | Noise handshake và admission |
| Memory | Peak RSS đồng thời |
| CPU | Idle, active và sustained load |
| Storage | Import, backup và recovery |
| UI | Input latency, frame delivery, interaction |
| Browser | Hai pane hoạt động đồng thời |
| Runtime | 1, 2, 4, 8, 16, 24 và 34 bot |

Chạy paired benchmark trên cùng máy, dữ liệu, điều kiện mạng và phản hồi provider.

- Ghi trước workload, ngưỡng và số mẫu.
- Báo cáo p50, p95, p99 và p99.9 khi đủ dữ liệu.
- Dùng khoảng tin cậy bootstrap 95% theo quy trình hiện có.
- Backend không có regression đã xác nhận.
- Desktop dùng biên đề xuất 5% cho startup, first partial, input latency và CPU, khóa trước khi đo ở D0.
- Bằng chứng chưa đủ giữ trạng thái `pending`.
- Ghi riêng chi phí desktop host, browser, backend, Companion, engine và sandbox.

---

## 6. Quản lý rủi ro

| ID | Rủi ro | Mức | Xử lý | Phát hiện sớm |
|---|---|---|---|---|
| R01 | Sandbox #9726 | Critical | Enforce từ spawn | S01 |
| R02 | Mất dữ liệu sau Rust write | Critical | Switchback và fault injection | S04 |
| R03 | Mobile thiếu partial | High | Timeline T1–T5 | S02 |
| R04 | Backend vượt 30 MB | Critical | Profiling từng process | S04 |
| R05 | 34 bot vượt 1 GB | Critical | Early resource sizing và scaling test | S04, S37 |
| R06 | Relay và push phụ thuộc vendor | High | Kiểm chứng khả năng standalone | S03 |
| R07 | Community publishing cần hosted Admin | High | Xử lý ADR 0002 | S03, S26 |
| R08 | Browser pane native không đạt M03 | High | CDP prototype | S45 |
| R09 | macOS App Sandbox chặn engine | High | Signed prototype | S45 |
| R10 | UI native thiếu workflow React | High | UI inventory và visual parity | S43 |
| R11 | Windows native behavior khác macOS | High | CI và prototype hai OS | S43 |
| R12 | Dependency license không phù hợp | High | Audit trước packaging | S31, S43 |
| R13 | Agent conflict trên file chung | Medium | Ownership và integration queue | Mỗi sprint |
| R14 | Disk đầy hoặc build quá nặng | Medium | Kiểm tra dung lượng và giới hạn build | Mỗi sprint |

Ba nguyên tắc không được đánh đổi:

1. Không giảm isolation để đạt mục tiêu RAM.
2. Không bỏ workflow OSS để đạt lịch dự kiến.
3. Không thay Electron trước khi native desktop đạt đầy đủ điều kiện nghiệm thu.

---

## 7. Bằng chứng dùng để giao S01

Ở mốc `c67f06cc`, P0 đã có build Rust thuần trên macOS và CI Linux. P1 đã phát hiện module bị đổi tên. D kiểm tra đầu vào còn khớp trước khi dùng lại, dành thời gian cho audit độc lập. [Bằng chứng P0/P1](../verification/baselines/2026-12-21-v0.1.213-parity/README.md)

Lần chạy đã lưu có 6 lỗi trong 347 test. A nhận startup và replay, C nhận paired và standalone, D nhận workspace và kiểm nguyên nhân Node thoát sớm ở threads. Threads đã qua hai lượt chạy riêng. D chạy lại trên cùng ứng viên và ghi riêng 23 ca skip, 2 ca todo. B ưu tiên #9726. [Log differential](../verification/baselines/2026-12-22-startup-writes-full-run/README.md)

R3 đã thử switchback với Node 0.1.213 bằng contract-fixture. Vẫn cần bản production và dữ liệu cô lập của từng layout. [Bằng chứng switchback](../verification/baselines/2026-12-22-switchback-0.1.213/README.md)

### Tài liệu đối chiếu

- [Mục tiêu migration hiện tại](goal.md)
- [Điều kiện nghiệm thu migration](plan.md)
- [35 task cấp cao hiện tại](rust-execution-2026-12-21.md)
- [Rust backend architecture](../docs/design/rust-backend-migration.md)
- [Inventory 55 nhóm](../verification/upstream-features.json)
- [Security và deviation registry](../verification/deviation-registry.md)
- [Sandbox #9726](../verification/sandbox-decision.md)
- [Quy trình verification](../docs/verification/README.md)
- [Desktop migration](../docs/plans/desktop-host-migration/README.md)
- [Desktop acceptance M01–M12](../docs/plans/desktop-host-migration/acceptance.md)
- [Pstack multi-phase plan](https://github.com/cursor/plugins/blob/main/pstack/skills/poteto-mode/playbooks/multi-phase-plan.md)
