# Kế hoạch thực thi Rust backend và Companion · 21/12/2026

Mốc lập kế hoạch `38f60524` trên `codex/rust-backend-replay-baseline`. Áp dụng [mục tiêu](goal.md), [điều kiện phát hành](plan.md) và [các sai khác](../verification/deviation-registry.md). Giữ Electron và React trong mốc này. Mốc 14/12 đã qua. Chưa có hạn mới được xác nhận.

## Phát triển Rust không cần cài Node.js

Mục tiêu là máy phát triển Rust và máy người dùng không phải cài Node.js, npm hay pnpm. Backend và Companion chạy bằng Rust. Electron hiện vẫn chứa Node bên trong. Các bước cần JavaScript do bộ kiểm tra CI đảm nhận, chạy local, không cần chạy trên GitHub ([quyết định 21/12](rust-migration-master-plan.md#quyết-định-của-chủ-dự-án)); "trên CI" trong file này hiểu theo nghĩa đó. Các yêu cầu sau nằm trong 35 task hiện có.

| Nơi chạy | Công việc và điều kiện đạt |
| --- | --- |
| Máy phát triển · P0, R1 | Từ checkout sạch, dùng Rust, công cụ biên dịch và SQLite hệ thống. Build bản mặc định, chạy test Rust thuần theo phần thay đổi và đọc fixture đã ghi. Không cần node_modules, build React hay khởi động server Node. |
| CI · P0, R1, R2 | Dùng [workflow hiện có](../.github/workflows/backend-rust.yml) để chạy Node chuẩn, test .mjs, Vitest, các test Rust gọi Node và fixture dùng CLI JavaScript. Tách lượt kiểm tra Rust thuần trên môi trường sạch không có Node. Chạy đối chiếu trực tiếp cho phần thay đổi và đầy đủ các bài kiểm thử trên ứng viên tích hợp. |
| Máy kiểm chứng · P2, P3, R3 | Dùng bản đóng gói từ CI cho app thật, đo hiệu năng cùng máy và rollback. Nếu cần công cụ Node để điều khiển fixture, chạy trên máy kiểm chứng riêng theo [quy trình cô lập](../docs/verification/README.md). |
| Máy người dùng · F4, R4 | Cài gói dựng sẵn theo hệ điều hành và kiến trúc. Kiểm tra CLI, backend, Companion và desktop trên máy không có Node hệ thống hay Rust toolchain. |

Sau khi cài đủ phụ thuộc native, chạy lệnh sau từ thư mục gốc.

```sh
CARGO_BUILD_JOBS=4 cargo build --manifest-path backend/rust/Cargo.toml --locked --release
```

P0 đã ghi bằng chứng build sạch bên dưới. Một số [test Rust](../backend/rust/src/workspace.rs) gọi Node trực tiếp, chạy nhóm này trên CI có Node.

## Bắt đầu ngay

Bốn agent chạy song song theo [roadmap và bảng ánh xạ](rust-migration-master-plan.md). A xử lý startup và replay A1, B kiểm sandbox D1, C kiểm paired và standalone C1, D xác minh nguồn P0 và phân loại lỗi differential R1. D điều phối tích hợp trong cùng quỹ thời gian. Ghi tiến độ ở 35 ID bên dưới.

Khi chờ CI hoặc thiết bị, chuẩn bị fixture B1 với availability giả, kiểm C2 cùng F1 hoặc nhận nhóm E có contract sẵn. Tích hợp B1 sau A2 và B2. Thử F3 và F4 từ gói đầu. Chỉ đổi launcher khi đạt điều kiện phát hành.

## Chuẩn bị và kiểm chứng xuyên suốt

- [ ] **P0 · Build sạch và chuẩn đối chiếu.** Xác nhận lệnh trên và tập test Rust thuần chạy từ checkout sạch với thư mục Cargo target mới, không có Node, pnpm hay node_modules. Ghi lệnh test đã kiểm chứng để dùng lại ở R1. Trên CI, dựng Node OSS độc lập từ [upstream.lock](../verification/upstream.lock) tại `7e949472abb5b3d55549423665845e325070de2a`. Dùng lại artifact bất biến theo SHA, lockfile, toolchain, cấu hình và nền tảng. Kiểm tra digest trước khi dùng, dựng lại khi đầu vào đổi hoặc kiểm tra thất bại. Xác nhận riêng binary Node tiền nhiệm 0.1.213. Theo [quy trình fixture](../docs/verification/README.md), chỉ dùng dữ liệu tạm, tách từng workspace. Kiểm tra dung lượng trước build.
  Tiến độ 22/12: đã build và chạy test Rust thuần không có Node trên macOS và CI Linux, đã khóa SHA nguồn và artifact ([bằng chứng](../verification/baselines/2026-12-21-v0.1.213-parity/README.md)). Đã xác nhận [Node tiền nhiệm 0.1.213 trên contract-fixture](../verification/baselines/2026-12-22-switchback-0.1.213/README.md). Ghi fixture HTTP, SSE và SQLite cho phần còn thiếu. R3 kiểm lại trên ứng viên production.

  Ghi fixture HTTP, SSE và trạng thái SQLite từ dữ liệu giả trên CI, bắt đầu với A1 và B1. Gắn phiên bản nguồn và kịch bản, loại bí mật, giữ quan hệ ID và thứ tự sự kiện. Tạo lại khi nguồn hoặc kịch bản đổi, duyệt chênh lệch trước khi cập nhật. Dùng bản sao riêng cho mỗi test ghi.

- [ ] **P1 · Kiểm kê.** Người độc lập đối chiếu cây upstream với [55 nhóm](../verification/upstream-features.json), gồm route, IPC, CLI, cấu hình, file động, driver, tool và đích mạng. Thử bỏ một module để chứng minh bộ kiểm kê phát hiện thiếu. Đối chiếu từng sai khác còn mở với test mới nhất. [WIP đã nhập](../verification/baselines/2026-12-21-wip-merge/README.md), bỏ bước nhập lại nhánh cũ.
  Tiến độ 22/12: bộ kiểm kê khớp cây v0.1.213 và báo lỗi khi đổi tên một module ([bằng chứng](../verification/baselines/2026-12-21-v0.1.213-parity/README.md)). Còn: người độc lập đối chiếu, xác nhận từng nhóm với test mới nhất.
  Audit độc lập 22/12 trên `1d54a61` so với upstream `7e949472`: 3 nhóm đạt, 52 nhóm thiếu file nguồn hoặc có claim chưa có bằng chứng. `sources` chỉ liệt kê 546 trong 3.997 file production. Phần còn lại là helper, hành vi của chúng đã được [test inventory](../verification/upstream.test.mjs) ép phủ qua route, lệnh CLI và headless, config, biến `OMB_`, dữ liệu và driver. Lỗ hổng thật là 13 handler ngoài `server/routes` (gồm `/api/telegram`, `/api/app-triggers`, `/api/boat/sign-in`) và 2 guard của `/api`, nay đã vào inventory và test bắt thiếu. Phạm vi đã chốt: không thành phần nào chạy bằng Node. Port toàn bộ `server/` sang Rust. Web UI React và app mobile đã phát hành giữ theo [kiến trúc đích](rust-migration-master-plan.md#quyết-định-kiến-trúc-đã-chốt). `relay/` và `connector/` dùng crate Rust đã có ở upstream (`omb-relay`, `omb-connector`), kiểm parity rồi bỏ bản TypeScript. IPC trong `electron/` và `native/` thuộc [kế hoạch desktop](../docs/plans/desktop-host-migration/README.md). `cloudflare/` là dịch vụ hosted của bản gốc nên nằm ngoài phạm vi. C2 và F1 thay phần này bằng relay tự quản. Đã đối chiếu và sửa `status` hoặc bằng chứng của 22 nhóm theo test và log đã commit: 13 nhóm trước, thêm bot-registry, workspace-storage, chat-turns, conversation-branch, conversation-edit-and-retry, bot-api, compute-placement-and-moves, skills-and-tools và internal-agent-contracts. Còn mở: đóng các dòng gate trong "Blocks enabling" của [registry](../verification/deviation-registry.md), chờ người review độc lập.
  Tiến độ 25/12: người độc lập đã kiểm kê lại 55 nhóm trên `b123260e` ([báo cáo](../verification/baselines/2026-12-25-p1-inventory/README.md)). Các đề xuất sửa tài liệu ở mục 8 của báo cáo chưa được duyệt.
- [ ] **P2 · App phát hành.** Theo [kịch bản thiết bị](../verification/physical-device-protocol.md), dùng cùng bản app, chọn “I already use MausBot on my computer”. So Node + Node Companion, Rust + Node Companion, Rust + Rust Companion. Thử pair, chat, tệp, delta trước khi hoàn tất, Stop giữa stream, duyệt, đổi mạng, khóa màn hình, reconnect, revoke và standalone trực tiếp. Khi thiếu máy thật dùng emulator để tìm lỗi, giữ nghiệm thu máy thật mở. Loại hai luồng chào mừng Cloud và Sign in khỏi phạm vi.
  Tiến độ 25/12: chạy một phần Rust + Rust Companion trên máy Samsung thật, xem [bằng chứng](../verification/baselines/2026-12-24-phone-android/README.md). Đã sửa lỗi điện thoại không xem được ảnh đã gửi (403); lúc 06:34 ảnh đã hiện trên máy thật. Khóa màn hình hơn 4 phút: câu trả lời lưu đủ, một bản; chủ dự án tự xem máy và thấy tin nhắn hiển thị bình thường. Còn: đổi Wi-Fi và mạng di động, revoke khi đang stream, ghi mã trả lời của mọi request, ảnh nhỏ trên desktop, các tổ hợp với Node, standalone và iPhone.
- [ ] **P3 · Đo trước khi tối ưu.** Chốt workload, ngưỡng, số mẫu và chu kỳ lấy mẫu trước khi đo. Chạy xen kẽ Node/Rust cùng máy, dữ liệu và phản hồi provider. Đo startup, idle, chat, stream, Stop, Noise pairing, reconnect, truyền tệp, import, lịch, tải dài và phục hồi. Ghi RSS đồng thời, CPU, throughput, độ phản hồi và p50/p95/p99/p99.9. Áp dụng khoảng tin cậy bootstrap 95% trong kế hoạch gốc.

## 25 gói công việc cho 55 nhóm

Mỗi ID dưới đây trỏ đến một mục trong inventory. Với từng mục, kiểm tra toàn bộ behavior, callers, contracts và acceptanceTests liên quan. Trạng thái ban đầu gồm 54 mục `unverified` và 1 mục `enterprise-excluded`. Ô trống nghĩa là chưa chốt bằng chứng cuối cho toàn gói. Tận dụng test đã xanh, chỉ sửa phần còn lệch.

- [ ] **A1 · Khởi động và SSE** — Tách dữ liệu config của owner và client. Phát khi từng nguồn hoàn tất. So toàn bộ payload, thứ tự, cursor, reconnect, snapshot lớn và giới hạn client chậm với Node.
  Tiến độ 22/12: Rust đã phát config sau khi làm mới cache Claude. Node phát một frame cho mỗi lượt làm mới đã chạy, kể cả lượt đọc không lưu gì; kết luận ngược lại ở [bằng chứng cũ](../verification/baselines/2026-12-22-startup-frame-sources/README.md) là sai. Rust nay phát đủ 9 frame như Node, gồm Hermes và gói ChatGPT chưa đọc model. File replay khởi động đạt 45/45, cursor và frame khởi động của phiên typed-code khớp Node, mutant bị bắt ([bằng chứng](../verification/baselines/2026-12-22-startup-frames-every-refresh/README.md)). Giới hạn luồng mặc định trên Linux đã sửa ở `3f43bf55` ([bằng chứng](../verification/baselines/2026-12-22-linux-thread-default/README.md)). Các lượt đọc không chạy process nay gửi frame xong trước khi Rust mở cổng, lượt chạy CLI vẫn chạy nền, số frame sau khi mở cổng khớp Node. Test link và ghim tin nhắn trên format 2 và 3 từ 0/20 lên 20/20 trên macOS ([bằng chứng](../verification/baselines/2026-12-22-startup-frames-before-listening/README.md)). Còn: đọc model Hermes và gói ChatGPT, độ mới theo từng instance của Codex native, chạy lại bản sửa trên Linux, reconnect, snapshot lớn, và client chậm: trên Linux `all slots are in use while the client is stalled` trả 200 thay vì 503, chưa rõ nguyên nhân, trên Mac test này đạt.
  Đợt ba 22/12: ba test chỉ lỗi trên Linux đã sửa và đạt trên macOS, chưa chạy lại trên Linux ([bằng chứng](../verification/baselines/2026-12-22-linux-only-tests/README.md)).
  Tiến độ 25/12: cursor, reconnect, snapshot lớn, client chậm và số client cùng lúc khớp Node trên macOS; đã bỏ giới hạn 16 luồng mà Node không có, cũng là nguyên nhân bài chỉ lỗi trên Linux. Hermes dùng tài khoản hosted đã đọc model lúc khởi động ([bằng chứng](../verification/baselines/2026-12-25-startup-stream/README.md)). `/api/events` qua WebSocket khớp Node; Hermes không trả lời thì không giữ cổng và không để lại process ([bằng chứng](../verification/baselines/2026-12-25-event-socket/README.md)). Danh sách model Claude khi tìm thấy CLI mà chưa lưu gì chỉ được đọc khi bật `OMB_CLAUDE_DISPATCH=1`: có bật thì 9 frame như Node, không bật thì 8. Còn: Linux, model của gói ChatGPT, độ mới của Codex theo từng instance.

  `live-events`, `workspace-configuration`

- [ ] **A2 · Provider và model** — Hoàn thiện /api/instances, trạng thái đăng nhập, refresh theo thời gian và khi đổi provider. Kiểm tra catalog nóng, cũ, CLI thiếu và model mặc định trên cả hai layout. Chạy một lượt với CLI giả cho từng provider được hỗ trợ, so với Node.

  Tiến độ 22/12: làm mới catalog lúc khởi động khớp Node cho Pi, Kimi, Qwen, Cline chưa cấu hình, Droid chưa cài, Grok, Grok Build chưa đăng nhập và claudeApi dựng sẵn ([Qwen](../verification/baselines/2026-12-22-qwen-startup/README.md), [Grok](../verification/baselines/2026-12-22-grok-startup/README.md), [claudeApi](../verification/baselines/2026-12-22-claude-api-startup/README.md)). Không khởi động CLI Claude cho instance chưa có catalog lưu. Droid đã cài và Hermes không cần tài khoản cũng đã khớp ([bằng chứng](../verification/baselines/2026-12-22-droid-hermes-models/README.md)); hai fuzz target mới chưa chạy vì máy thiếu cargo-fuzz. Còn: Cline đã cấu hình, Hermes dùng tài khoản hosted, Grok Build đã đăng nhập.

  Quyết định 24/12: chủ dự án chuyển lượt chạy thật của từng provider sang R4, bắt buộc trước khi phát hành; A2 được đóng bằng CLI giả. Mục vẫn mở: ngoài ba trường hợp trên, Rust hiện chỉ có phần chạy lượt cho Claude (tắt mặc định, #9726). Các provider khác mới có danh sách model hoặc trạng thái, chưa có phần chạy lượt nên CLI giả chưa có gì để kiểm.

  Tiến độ 25/12 (Codex): Rust chạy được một lượt Codex với app-server giả, khớp Node ở 40 tình huống: trả lời, hỏi quyền, câu hỏi, dừng, chen lời, thử lại, nối lại phiên và các lỗi ([bằng chứng](../verification/baselines/2026-12-25-codex-driver/README.md)). Phần thứ hai thêm 105 tình huống, tổng 145, đều khớp: nhà Codex riêng nối vào tài khoản đã đăng nhập (chỉ thử bằng tài khoản giả), MCP của người dùng, ảnh, tắt skill, biểu mẫu và quyền dùng app dạng thẻ, dựng lại phiên ([bằng chứng](../verification/baselines/2026-12-25-codex-driver-2/README.md)). Chưa nối vào hội thoại. Khi nối, chỉ nhận mức luôn hỏi trong lúc #9726 còn mở. Còn: nối vào hội thoại, công cụ của OpenMausBot trong lượt Codex, nén ngữ cảnh, giữ tiến trình ấm, thử tài khoản thật.

  Tiến độ 25/12 (Codex trong hội thoại): khi bật `OMB_CLAUDE_DISPATCH=1`, bot Codex ở mức Ask trò chuyện, hỏi quyền, dừng, chen tin, xếp hàng và sửa tin như Node với app-server giả ([bằng chứng](../verification/baselines/2026-12-25-codex-chat/README.md)). Đã viết, chưa so với Node: báo chưa đăng nhập, một dòng cho mỗi lỗi, ảnh đính kèm, đổi model của một hội thoại ở mức Ask ([bằng chứng và danh sách bài](../verification/baselines/2026-12-25-codex-rest/README.md)). Còn: dùng lại tiến trình, nén ngữ cảnh, model của gói ChatGPT, model mặc định của bot và chuyển sang bot dự phòng.
  Tiến độ khuya 25/12 (Codex, phần còn lại): đã viết, chưa so với Node: giữ tiến trình cho lượt sau, nén hội thoại qua tiến trình đó, ảnh của tin cũ và tin xếp hàng, đổi model mặc định của bot, danh sách model của gói ChatGPT và từng Codex riêng ([bằng chứng](../verification/baselines/2026-12-25-codex-rest/README.md)). Còn: chuyển sang engine dự phòng khi hết hạn mức hoặc mất đăng nhập, nén bằng bản tóm tắt của máy chủ, lượt chạy của gói ChatGPT.
  Tiến độ khuya 25/12 (engine khác): đã viết, chưa so với Node: phần chạy lượt của 17 engine ACP (Gemini, Grok, Kimi, Droid, Qwen, Hermes, Cline, Copilot, Command Code, MiniMax Code, Qoder, Kiro, Devin, Mistral Vibe, OMP, OpenCode, tự đặt) và Pi ([bằng chứng](../verification/baselines/2026-12-25-a2-acp/README.md)). Chưa nối vào hội thoại. OMP, OpenCode, engine tự đặt và Pi chạy lệnh mà không hỏi nên bị từ chối theo quyết định luôn hỏi. Còn: engine gọi API qua HTTP, DeepSeek Harness, Antigravity, Grok Build, Muse Code. Lượt cuối thêm `acp-driver` (143 ca, cần build `--examples`).
  Lượt cuối cần chạy, chưa chạy trên bản gộp tối 25/12: `codex-chat`, `codex-chat-tools`, `codex-chat-lifetime`, `codex-driver`, `task-writes`, `handoff-run*`.

  `engine-adapters`, `model-catalog-feeds`

- [ ] **B1 · Tạo và chọn task** — Dùng kết quả availability từ A2 để giải quyết model đã lưu, provider bị xóa, project, cwd, prepared task và caller đã pair. Kiểm tra tạo và chọn nguyên tử, retry trùng, lỗi ghi, restart và Node mở lại.
  Đợt ba 22/12: tạo và chọn task khớp Node trên format 2 và 3 cho thư mục, project, chế độ yên lặng, model đã lưu và điện thoại qua Companion ([bằng chứng](../verification/baselines/2026-12-22-task-select/README.md)). Còn: task chuẩn bị sẵn, model đã lưu của provider khác Claude, điện thoại ghép trực tiếp, lỗi ghi trên format 2.

  `tasks-and-threads`

- [ ] **B2 · Workspace và lưu trữ** — Xác định nguồn dữ liệu có thẩm quyền ở format 2 và 3. Kiểm tra lease cha/con, cạnh tranh Node/Rust, repair journal, crash, file tạo từ đường dẫn động và phục hồi không mất dữ liệu.

  Tiến độ 22/12: đối chiếu lại [mô hình WorkspaceLease](../verification/formal/RESULTS.md) với Rust hiện tại và Node `7e949472`. File lease của Node không đổi so với mốc cũ, giao thức Rust chỉ thêm kiểm tra chỉ đọc. TLC chạy lại: hai cấu hình Rust đạt, race của Node vẫn tái hiện. Bỏ kiểm tra sau `linkat` thì test unit bắt được. Z3 5.5.0: 8 định lý `unsat`, 3 ca kiểm tra không rỗng `sat` như ghi chú, vị từ `dead` khớp `prove_dead` từng nhánh, bỏ một giả định thì định lý an toàn thành `sat`. Parent nhả lease hoặc chết khi child đang khởi động, và reaper bị giết ở 5 điểm của giao thức, nay có test với tiến trình thật: không có hai bên cùng giữ lease, thư mục luôn dùng lại được ([bằng chứng](../verification/baselines/2026-12-22-lease-crash/README.md)). Quyết định khi PID bị tái sử dụng trên Linux mới thử với danh tính giả lập. Mỗi lần crash để lại một file candidate, không chặn khởi động.

  Quyết định 24/12: chủ dự án ưu tiên macOS và Windows, làm xong macOS trước rồi mới tới Windows; điều kiện Windows của các mục vẫn giữ. Chạy thật trên Linux được hoãn và chưa là điều kiện đóng mục này; Linux vẫn chưa được kiểm. Mục vẫn mở vì còn: (1) Windows chưa chạy được: khóa thư mục và đọc ghi workspace của Rust hiện chỉ có trên Unix; (2) nhóm `workspace-access` còn quyền của thành viên hosted và lượt kiểm tra trọn đường vào production; (3) nhóm `workspace-storage` còn khởi động và phục hồi production trên mọi layout được hỗ trợ.

  `workspace-access`, `workspace-storage`

- [ ] **B3 · Vòng đời bot** — Tạo, đổi, pause, chuyển máy và resume. Khi xóa bot đang chạy, so Stop, queue, đường dẫn journal còn lại, tombstone và undo sau restart.
  Đợt ba 22/12: điện thoại quản trị giữ, chuyển và nhả bot được; Rust nhận bot chuyển đến (`arriving`), chỉ khi máy chủ có một người dùng ([bằng chứng](../verification/baselines/2026-12-22-bot-link/README.md)). Phần `botLink` không cần nơi khác, phía nhận ghép nối và phía nhận đồng bộ đã khớp Node, thử với Node thật. Còn: gửi file, phía chủ động gọi và nhận việc chạy thật của `botLink`, bot có lịch, webhook hoặc việc đang chờ, `move`; `paired` vẫn đỏ vì chưa báo ba khả năng này.
  Tiến độ 24/12 (`move`): ghi chú, nhật ký, điều bot đã học và About me được đọc và gộp như Node trên format 2 và 3; file có mà không đọc được thì Rust báo lỗi, không ghi đè ([bằng chứng](../verification/baselines/2026-12-24-move-memory/README.md)). Còn: cài đặt riêng của bot khi chuyển máy (`PUT kind` với khóa `bot:`), chờ thư viện skill và E2.
  Tiến độ 25/12 (`move`): cài đặt riêng của bot chuyển đến (ẩn, ghim, dự án, model dự phòng, skill được gán) được nhận như Node trên format 2 và 3; bản ghi không thể đổi model hay quyền của bot ([bằng chứng](../verification/baselines/2026-12-25-move-kinds/README.md)). Còn: skill, đăng nhập, lịch và webhook của bot chuyển đến, và bot là MausBot hoặc Chief of Staff.
  Tiến độ tối 25/12 (`move`): skill riêng và skill thư viện của bot chuyển đến, và kiểm dấu vết khóa đăng nhập ([bằng chứng](../verification/baselines/2026-12-25-move-kinds/README.md)); bài `move-skills`, `move-kind-bot*`, `move-changes`, `move-summary`, `move-verify-secrets` cần chạy lại ở lượt cuối.
  Tiến độ khuya 25/12 (`move`): lịch và webhook của bot chuyển máy, skill nhập ngoài, thẻ file sau trích dẫn, danh sách và HTML, dấu vết khóa của máy chủ MCP: đã viết, chưa so với Node; danh sách bài ở cùng README. Còn: ghi chú chờ 30 giây và `closesAt`, dòng chat webhook khi bot tới, app event và lượt chờ, lịch đã từng chạy.

  Đợt bốn mở 23/12, chia ba phần. `paired` chỉ xanh khi cả ba xong và Rust báo được cùng lúc `botLink: 3`, `botMove: 1`, `move: 1`: (1) `botLink` gọi đi, giao và chạy việc thật, gửi file; (2) `botMove` cho bot có lịch, webhook, app event hoặc việc đang chờ; (3) `move`, tức `cloud-send` của Node, chưa có gì trong Rust.
  Tiến độ 23/12: phía nhận đã nhận file qua liên kết như Node trên format 2 và 3 ([bằng chứng](../verification/baselines/2026-12-23-bot-link-work/README.md)). Bản mặc định chưa chạy lượt bot nào, nên không nhận được việc máy khác giao: `paired` còn phải chờ #9726 (D1), ngoài ba phần trên. Trước đó, việc nhận từ máy khác chỉ làm và thử với `OMB_CLAUDE_DISPATCH=1` và engine giả.
  Tiến độ 23/12 (`botMove`): bot chuyển đến với MCP server, webhook, app event và các cài đặt khi tạo khớp Node trên format 2 và 3 ([bằng chứng](../verification/baselines/2026-12-23-bot-move-rest/README.md)). Bot đang bật lịch, webhook, app event hoặc có việc đang chờ vẫn bị từ chối, cho đến khi Rust có phần chạy chúng.
  Tiến độ 23/12 (`botLink`): Rust tự kết nối sang server và máy khác qua http, https, giữ và nối lại liên kết như Node ([bằng chứng](../verification/baselines/2026-12-23-bot-link-work/README.md)). Rust ghi assignment của một việc được giao vào `runtime.db` như Node (11 tình huống so từng dòng), và với `OMB_CLAUDE_DISPATCH=1` cùng engine giả thì chạy được việc đó, trả kết quả, hủy và dừng khi ngắt liên kết ([bằng chứng](../verification/baselines/2026-12-23-handoff-run/README.md)). Chỉ nhận từ máy mà desktop đã cho chạy lệnh, và bot ở mức Ask. Rust nhận được file đi kèm việc, và việc đang chờ không chạy nữa khi quyền bị rút hoặc liên kết bị tắt ([bằng chứng](../verification/baselines/2026-12-23-handoff-out/README.md)). Còn: desktop chưa chuyển tin cấp quyền sang Rust, bot mức khác, Chief of Staff, gửi file kết quả, giao việc đi (bộ điều phối `coordinate_bots`: đã ghi được các dòng phía bot giao và chạy lượt báo kết quả như Node, việc dở khi tắt máy được đóng kèm lý do; 24/12: hai bot mức Ask cùng máy giao việc trọn vòng và xem được trạng thái ([bằng chứng](../verification/baselines/2026-12-23-coordinator/README.md)); bấm Stop, xóa bot và tắt máy giữa chừng đã xử lý ([bằng chứng](../verification/baselines/2026-12-24-handoff-edges/README.md)); giao cho nhiều bot, giao tiếp theo chuỗi, giao lại, bot bận, bị tạm dừng hoặc đang chuyển máy đã khớp ([bằng chứng](../verification/baselines/2026-12-24-handoff-many/README.md)); 25/12: hỏi ý kiến, thư mục dự án, Chief of Staff mức Ask và giới hạn luồng của bot nhận đã khớp ([bằng chứng](../verification/baselines/2026-12-24-handoff-rest/README.md)); gửi file kèm, trả file về và công cụ `attach_file` đã khớp ([bằng chứng](../verification/baselines/2026-12-25-handoff-files/README.md)), trừ ảnh; còn phòng, ảnh kèm khi giao việc, và mức trên Ask thì chờ #9726), bot của máy khác trong phòng, đồng bộ trọn vẹn qua https chưa thử.
  Tiến độ 23/12 (`move`): ngoài phần đọc, Rust đã có khóa máy khi bot chuyển đi (`/api/move/freeze`), nhận file của bot theo từng phần và ghi nguồn của bot được sao chép, khớp Node trên format 2 và 3 ([bằng chứng](../verification/baselines/2026-12-23-move-writes/README.md)). Khi máy đang khóa, không lượt nào của bot bắt đầu, kể cả việc giao qua liên kết. File đính kèm của hội thoại cũng nhận được ([bằng chứng](../verification/baselines/2026-12-23-move-chats/README.md)). Tin nhắn được thêm vào hội thoại có ở cả hai máy như Node, và phải chờ khi bot đang chạy ([bằng chứng](../verification/baselines/2026-12-23-chat-merge/README.md)). Hội thoại mới của bot, tên chủ trên tin của họ, và quyền, tạm ẩn, dự án mà hội thoại chưa có cũng được nhận như Node. Phòng có ở cả hai máy nhận tin mới, tên chủ và giới hạn thời gian còn thiếu. 24/12: tạo phòng, hội thoại mới trong phòng, thu hẹp nhóm người xem và đường dẫn từ máy Windows đã khớp Node ([bằng chứng](../verification/baselines/2026-12-24-move-rooms/README.md)). Còn trả 501: chọn model đang cấu hình, thẻ file đính kèm nằm trong định dạng phức tạp, ghi `kind`, gộp bộ nhớ thật, skill và lịch chạy. Danh sách tổng, `manifest` và `changes` khớp Node khi máy không có skill, bộ nhớ, lịch chạy, khóa hay kết nối, còn lại từ chối ([bằng chứng](../verification/baselines/2026-12-24-move-manifest/README.md)). `scope`, `home`, `lease`, `arrived` đã khớp; `kind`, `memory`, `verify-secrets` khớp khi máy chưa có dữ liệu loại đó, còn lại từ chối và không ghi gì ([bằng chứng](../verification/baselines/2026-12-24-move-routes/README.md)).
  Tiến độ 23/12 (`move`): máy nguồn cho đọc hội thoại và file của bot như Node trên format 2 và 3 ([bằng chứng](../verification/baselines/2026-12-23-cloud-send/README.md)). Còn: bảng so sánh, danh sách thay đổi, bộ nhớ, và mọi bước ghi hoặc khóa máy khi chuyển.

  Tiến độ 22/12: quy tắc chọn file khi chuyển bot khớp Node trên khoảng 1.000 đường dẫn sinh ra, gồm loại secret, `github/`, `providers/` và tên Windows dành riêng ([bằng chứng](../verification/baselines/2026-12-22-bot-move-files/README.md)). Route `GET /api/bot-moves/:bot/size` đã có sẵn nhưng lệch Node khi thư mục bot là liên kết, thư mục không đọc được, cây quá sâu và câu trả lời khi từ chối. Nay route dùng chung quy tắc trên và khớp Node trên format 2 và 3 ([bằng chứng](../verification/baselines/2026-12-22-bot-move-size/README.md)). Khác Node: Rust dừng ở 500.000 mục thư mục. Chưa thử mức trần 200.000 file. Các trạng thái chuyển khớp Node trên format 2 và 3, và bot đang chuyển không chạy lượt nào từ tin mới, tin sửa hay hàng chờ ([bằng chứng](../verification/baselines/2026-12-22-bot-move-states/README.md)). Bot có lịch, webhook, app event hoặc việc đang chờ thì Rust từ chối chuyển. Còn: các trường hợp bị từ chối đó, `botLink`, chép sang máy khác và `move`.

  `bot-registry`, `compute-placement-and-moves`

- [ ] **B4 · Lịch sử** — Đối chiếu fork, chỉnh sửa, retry, rewind, leaf, tìm kiếm, tệp và phân trang. Kiểm tra đúng nhánh, quyền và receipt khi đổi hội thoại giữa lượt.
  Đợt ba 22/12: file đính kèm, xuất hội thoại, mở file đính kèm trong tin nhắn, và điện thoại sửa tin hoặc chọn phiên bản đã khớp Node ([bằng chứng](../verification/baselines/2026-12-22-history/README.md)). Tách hội thoại của bot khớp Node trên cả hai định dạng. Còn: tách từ câu hỏi phụ và trong phòng, file bot liên kết từ workspace, xem trước, đổi hội thoại giữa lượt.
  Tiến độ 25/12: rẽ nhánh hội thoại bot, phòng, câu hỏi bên lề và hội thoại dài, thư mục được chia sẻ, link phát media và xuất Markdown khớp Node trên format 2 và 3 ([bằng chứng](../verification/baselines/2026-12-25-b4-history/README.md)). Còn: file bot liên kết từ workspace và Markdown phức tạp (chờ crate `markdown`), và đổi hội thoại khi lượt đang chạy (`claude_dispatch*`).
  Tiến độ tối 25/12: link và file bot nhắc trong tin nhắn đọc bằng crate `markdown` ([bằng chứng](../verification/baselines/2026-12-25-b4-markdown/README.md)). Sau khi gộp với phần Codex và cổng Bot API chưa chạy lại: `history`, `history-switch`, `markdown-links`, `media-file`, `desktop-readiness`, `move-freeze`.

  `conversation-branch`, `conversation-edit-and-retry`, `conversation-assets-and-search`

- [ ] **C1 · Companion** — Tách quyền thiết bị và server. Kiểm tra pair mới/cũ, direct standalone, revoke, lọc trường, body chậm, read mark khi đang stream, chỉnh task và reconnect mã hóa.
  Tiến độ 22/12: đã có timeline T1, T2 và T3 bằng client tham chiếu. Điện thoại qua Companion của Node giờ gửi, dừng, duyệt và hủy hàng đợi được trên Rust ([bằng chứng](../verification/baselines/2026-12-21-v0.1.213-parity/README.md)). Thu hồi thiết bị khi đang stream và mất kết nối rồi nối lại khớp Node trên T1, T2, T3 bằng client tham chiếu ([bằng chứng](../verification/baselines/2026-12-22-companion-revoke-reconnect/README.md)). Còn: app phát hành trên máy thật, gồm đổi mạng thật. Trả lời một tin và trả lời muộn cho câu hỏi đã khớp Node ([bằng chứng](../verification/baselines/2026-12-22-replies/README.md)). Thẻ duyệt không còn chặn việc đọc engine ([bằng chứng](../verification/baselines/2026-12-22-open-cards/README.md)).
  Tiến độ 25/12: các route điện thoại theo danh sách cho phép của Companion ([bằng chứng](../verification/baselines/2026-12-25-c1-companion/README.md), [route thêm](../verification/baselines/2026-12-25-phone-routes/README.md)). Route thêm: đã viết, chưa so với Node.

  `mobile-direct`, `mobile-standalone-pairing`, `mobile-data-boundary`

- [ ] **C2 · Relay và push** — Thử LAN, VPN và relay tự quản với dịch vụ chính thức bị chặn. Ghi rõ đường nào đánh thức được app đã khóa, đường nào còn phụ thuộc nhà cung cấp.
  Tiến độ 25/12: đăng ký push của điện thoại và file khóa relay khớp Node; relay tự quản và đường LAN đã thử ([bằng chứng](../verification/baselines/2026-12-25-c2-relay/README.md)). Còn: gửi push khi có thông báo (Rust chưa tạo thông báo), đánh thức app đã khóa và VPN thật (cần máy thật). `serve --relay` để Gap theo quyết định 25/12.

  `mobile-hosted-delivery`

- [ ] **D1 · Cách ly bot** — Thực thi sandbox từ lúc spawn cho cả cây tiến trình. Tách HOME, temp, config, session và secret. Đạt đủ 12 tình huống trong quyết định #9726, kể cả từ chối chạy khi sandbox lỗi.
  Tiến độ 22/12: Rust loại thêm hai biến môi trường chứa khóa mà v0.1.213 mới có, test đối chiếu trực tiếp danh sách của Node. Sandbox vẫn chỉ ghi log, #9726 còn mở, dispatch Claude vẫn tắt mặc định. Launcher Seatbelt cho engine đã có trong Rust: mặc định chặn, chỉ ghi được workspace, HOME và temp của bot, không mạng, môi trường rỗng, không có đường chạy ngoài sandbox. Với engine giả, 9 test đạt gồm một property test; tắt chặn hoặc bỏ xóa môi trường thì test bắt được ([bằng chứng](../verification/baselines/2026-12-22-seatbelt-launcher/README.md)). Chưa nối vào dispatch: việc nối làm sau cùng, khi các phần khác xong, anh cung cấp tài khoản Claude thử và duyệt allowlist mạng, Keychain (quyết định 22/12).
  Tiến độ 25/12: Vault, đăng nhập đã lưu, quy tắc lệnh, thẻ khóa bí mật và lớp cách ly từng bot: đã viết, chưa so với Node; lớp cách ly chưa nối vào lượt chạy ([bằng chứng và danh sách bài](../verification/baselines/2026-12-25-d1-secrets/README.md)). Còn: proxy ra mạng và `keyChanged`.

  `credentials-and-sandbox`

- [ ] **D2 · Gửi, duyệt và dừng** — Đối chiếu gửi mới, resume, queue, steer, approval race, Stop đúng/sai ID, timeout và crash. Mỗi lượt chỉ có một kết quả cuối. So SSE, SQLite, journal, che secret xuyên fragment và dọn tiến trình trên macOS/Linux.
  Tiến độ 22/12: gửi tin khi Stop chưa xong, chen tin bị engine từ chối, chen tin có trích dẫn và trả lời thẻ hỏi sau Stop đã có test trên format 2 và 3 ([bằng chứng](../verification/baselines/2026-12-22-steer-gaps/README.md)).

  `chat-turns`

- [ ] **D3 · API và công cụ nội bộ** — So quyền Bot API, rotate/revoke key, hook, MCP, ACP và phạm vi tool theo bot. Giải thích chênh lệch MCP data trong log merge bằng fixture có và không có quyền.
  Đợt ba 22/12: đã kiểm kê công cụ nội bộ của bot và quyền gọi từng route. `list_bots`, `list_rooms`, `tool_result_read`, `session_read` và `session_search` trong hội thoại khớp Node, gồm bot lưu trữ, quy tắc phòng ban và token hết hạn ([bằng chứng](../verification/baselines/2026-12-22-agents-tools/README.md)). Còn: các công cụ đọc và ghi khác, cổng nhận Bot API từ ngoài (kiểm tra khóa, giới hạn tần suất).
  Tiến độ 25/12: cổng Bot API nhận gọi từ ngoài đã có, kiểm tra khóa, giới hạn 10 lần mỗi phút, xoay và thu hồi khóa, đọc lại câu trả lời như Node; quyền gọi của mọi route nội bộ khớp Node ([bằng chứng](../verification/baselines/2026-12-25-d3-bot-api/README.md)). Gọi hợp lệ vẫn trả 501 vì chưa có điểm vào chạy lượt bot. Còn: công cụ đọc và ghi nội bộ khác, hợp đồng hook, MCP và ACP, chênh lệch MCP data.

  `bot-api`, `internal-agent-contracts`

- [ ] **E1 · Ba module còn ở unit test** — Gắn riêng từng route cache, chẩn đoán và thông báo vào runtime. So quyền, phản hồi, tác dụng phụ và dữ liệu nhạy cảm qua HTTP release cho từng route.
  Tiến độ 22/12: trên máy cá nhân Node không phục vụ quản trị cache, nên Rust trả đúng câu 404 và các từ chối của Node. Thông báo khớp Node khi đã tắt, gồm 405 cho phương thức khác ([bằng chứng](../verification/baselines/2026-12-22-admin-routes/README.md)). Khi không tắt, Node tải thông báo từ raw.githubusercontent.com, Rust không tải và luôn trả lời như đã tắt. Quyết định 22/12: giữ không tải. Còn: toàn bộ chẩn đoán hiệu năng, vì Rust chưa có bộ ghi số liệu, bộ lấy mẫu tiến trình và bản ghi khởi chạy.

  `cache-administration`, `performance-diagnostics`, `announcements`

- [ ] **E2 · Tự động hóa** — Chạy lịch, webhook, thông báo và Sentinel qua restart. So trạng thái bật/tắt, retry, chống lặp, quyền và kết quả khi nguồn lỗi.
  Tiến độ 25/12: lịch, webhook và Sentinel đã quản lý được như Node ở phía chủ máy: tạo, sửa, bật tắt, xóa, kiểm tra webhook gửi đến, và Sentinel quét tiếp sau khi khởi động lại ([bằng chứng](../verification/baselines/2026-12-25-e2-automation/README.md)). Chưa chạy lượt bot nào: bộ hẹn giờ, chạy bù sau khởi động lại, chống chạy hai lần, webhook gọi bot, thông báo và `kill -9` giữa lượt còn chờ điểm vào chạy lượt từ B3, A1 và A2. Còn trả 501: lịch cron, lịch theo giới hạn dùng, app trigger, phòng, và người gọi không phải chủ máy.
  Tiến độ tối 25/12: khi bật `OMB_CLAUDE_DISPATCH=1`, webhook, nút thử, chạy ngay, lịch một lần và lịch hằng ngày khởi động được bot ở mức Ask, có báo kết quả và thông báo. Đã viết; bài so với Node chạy trên bản trước khi thêm thông báo, chưa chạy lại ([bằng chứng và danh sách bài](../verification/baselines/2026-12-25-turn-entry/README.md)). Còn: giới hạn thời gian chạy, thử lại, chạy bù, lịch theo khoảng, sự kiện, frame `routine`, và các bài từ chối.

  `routines`, `webhooks`, `notifications`, `sentinel`

- [ ] **E3 · Cộng tác** — Thử room nhiều bot, mention, ủy quyền, hold, chia sẻ và undo trên board. So thứ tự sự kiện và chứng minh người ngoài không đọc hoặc sửa được.

  `rooms-teams-and-delegation`, `conversation-sharing`, `collaboration-board-and-undo`

- [ ] **E4 · Skill và bộ nhớ** — Kiểm tra thứ tự ưu tiên skill, quyền gọi tool, memory từng bot và lịch sử chạy skill nhiều bước, kể cả khi ngắt giữa chừng.
  Tiến độ 24/12: bộ nhớ và skill đã nối vào server đang chạy cho mọi loại người gọi, khớp Node trên format 2 và 3 ([bằng chứng](../verification/baselines/2026-12-24-wiring/README.md)). Còn: nhập skill, thư viện, skill nhiều bước (`run_workflow`), dọn bộ nhớ, và thẻ tạo, sửa, đổi tên skill.
  Tiến độ 25/12: đã gộp phần thư viện skill, chia sẻ skill đã học, lô `skill_manage`, thêm skill từ thư mục hoặc mẫu, `workflow_edit` và Undo, bước file và trang web ([bằng chứng](../verification/baselines/2026-12-24-e4-skills-memory/README.md)). Route thư viện, Share và bước chuyển hoặc hoàn lại thư viện lúc khởi động đã nối vào server ([bằng chứng](../verification/baselines/2026-12-25-skills-wiring/README.md)). Còn: nhập từ GitHub, bật cho mọi bot, trả lời thẻ tạo hoặc sửa skill, ngôn ngữ khác tiếng Anh, lượt chat khi bật thư viện. Còn chưa port hoặc chờ #9726: xem mục 3 của bằng chứng.

  `skills-and-tools`, `agent-memory`, `skill-burgers`

- [ ] **E5 · Gói cộng đồng** — Kiểm tra gói lỗi trước ghi. Import cả định dạng cũ, dùng, export, nhập lại, kiểm tra thư viện tổ chức và kênh xuất bản do quản trị viên kiểm soát trong môi trường thử.

  Quyết định 23/12: bot cài từ gói giữ quyền `ask`, dù Node cho `full` ([quyết định](rust-migration-master-plan.md#quyết-định-của-chủ-dự-án)). Giữ khác biệt này trong test đối chiếu và ghi vào sổ khác biệt khi gộp E5.
  Tiến độ 25/12: nguồn import, export đầy đủ, import đội và link GitHub ([bằng chứng](../verification/baselines/2026-12-25-e5-rest/README.md)). Còn lỗi: một bài `github-link-import` và một bài `task-writes`.

  `community-packages`, `community-publishing`, `org-library`

- [ ] **E6 · Trình duyệt và app cục bộ** — Đối chiếu cấp và thu hồi quyền extension, browser, computer và app trong chat. Thử sai origin, đổi session và hủy thao tác.

  `browser-and-computer`, `browser-extension-access`, `chat-and-local-apps`

- [ ] **E7 · Tích hợp ngoài** — Kết nối, dùng và thu hồi connector, email và Netlify trong tài khoản thử được phép. So lỗi khi mất mạng hoặc hết quyền, kiểm tra dữ liệu gửi đi.
  Tiến độ 25/12: email, trang xuất bản, đăng nhập Google và GitHub, connector, iCloud, Postiz và X ([bằng chứng](../verification/baselines/2026-12-25-e7-integrations/README.md)). Phần nối tiếp: đã viết mục 1, chưa so với Node, còn mục 2 đến 5 và bài thử tiến trình con không thấy `OMB_MCP_SIGN_IN_KEY` ([danh sách](../verification/baselines/2026-12-25-e7-rest/README.md)).

  `connected-apps`, `netlify-publishing`, `email-integrations`

- [ ] **E8 · Media và cuộc họp** — Thử ảnh, video, giọng nói, ghi chú họp, quyền tệp, hủy và mở lại kết quả từ client.
  Tiến độ 25/12: xem trước ảnh, phát video và âm thanh từ tin nhắn theo từng đoạn khớp Node trên format 2 và 3 và sau khởi động lại ([bằng chứng](../verification/baselines/2026-12-25-e8-media/README.md)). Còn: cài đặt và công cụ giọng nói, ảnh, video, và toàn bộ cuộc họp.

  `media-and-voice`, `meetings`

- [ ] **E9 · Data workspace** — Đối chiếu từng nguồn dữ liệu trong inventory, bảng, sheet, chart và quyền truy cập qua MCP. Kiểm tra mở lại và từ chối nguồn ngoài quyền.
  Tiến độ 24/12: trang Data và công cụ Data của bot đã nối vào server khi build với `--features data`; bản mặc định chưa có ([bằng chứng](../verification/baselines/2026-12-24-wiring/README.md)). Còn: `data_load` theo thư mục hội thoại, tin báo `data` trực tiếp.

  Tiến độ 24/12: nạp file, bảng, chart và xuất csv, parquet khớp Node trong test sau cờ biên dịch `data` ([bằng chứng](../verification/baselines/2026-12-24-e9-charts/README.md)). Còn: nối vào backend đang chạy, ảnh chart, chart viết tay; Excel, SQLite và URL tạm chặn theo quyết định 24/12.

  `data-workspace`

- [ ] **E10 · Giao diện và sử dụng** — So cấu hình hiển thị, theme, số liệu sử dụng và giới hạn sau đổi cấu hình, reconnect và restart.

  `workspace-appearance`, `usage-accounting`

- [ ] **F1 · Standalone** — Chặn endpoint chính thức khi cài, nâng cấp, chạy và lỗi. Xác nhận không tự gửi telemetry hoặc lấy cờ storage, credential hosted không cấp quyền local và listener tuân cấu hình.
  Tiến độ 22/12: trên macOS, backend release chạy, chat với engine giả, khởi động lại và tắt mà không kết nối ra ngoài; cách chặn có đối chứng dương ([bằng chứng](../verification/baselines/2026-12-22-standalone-network/README.md)). Còn: Linux, cài đặt, nâng cấp, updater và kết nối của engine thật.
  Tiến độ 25/12: đã rà mọi tiến trình được gọi và mọi đích mạng, có bài canh khi thêm đích mới ([bằng chứng](../verification/baselines/2026-12-25-f1-f4-audit/README.md)). Còn: `OMB_LAN=1` bị Rust bỏ qua, và không tìm thấy `claude` khi mở app từ Finder.

  `hosted-sign-in-and-cloud`, `automatic-service-requests`, `standalone-network-exposure`, `remote-storage-flag`

- [ ] **F2 · Backup và restore** — Khôi phục bản sao độc lập, so transcript, receipt, cấu hình, quyền, thiết bị và pending work. Kiểm tra backup hỏng không ghi đè dữ liệu tốt.
  Đợt ba 22/12: file mã hóa và bản sao lưu do Rust tạo được Node khôi phục ([bằng chứng](../verification/baselines/2026-12-22-workspace-backup/README.md)). Khóa tạo từ mật khẩu dùng crate `scrypt`, cần 128 MB trong lúc chạy. Rust cũng đọc và kiểm tra bản sao lưu vào thư mục tạm, chấp nhận hoặc từ chối 42 bản hỏng hoặc độc hại giống Node. Fuzz đã chạy lượt ngắn, một phút mỗi target, không lỗi ([bằng chứng](../verification/baselines/2026-12-23-fuzz/README.md)). Còn: áp dụng bản khôi phục, route, quyền, hồ sơ trình duyệt đã lưu, fuzz dài. Tiến độ 24/12: đã gộp phần áp dụng bản khôi phục lúc khởi động và các route tạo, tải về, tải lên, xem trước. Rust giữ workspace trong lúc sao lưu và từ lúc xác nhận khôi phục tới khi khởi động lại, từ chối khi bot đang chạy, và có đủ route chạy nền, gửi file từng phần của trang Backup. Khởi động lại sau khôi phục đã chạy được và sao lưu tiếp được, trên cả hai định dạng ([bằng chứng](../verification/baselines/2026-12-23-workspace-restore/README.md)). Còn: hồ sơ trình duyệt đã lưu, fuzz dài, chưa thử bằng chính app desktop.

  `workspace-backup`

- [x] **F3 · Loại Enterprise** — Kiểm tra nguồn, license, dependency và nội dung gói cuối. Chứng minh bản OSS không chứa mã Enterprise trái phép.

  Tiến độ 23/12: server bundle, gói desktop, gói npm và Docker không còn lớp Enterprise ([bằng chứng](../verification/baselines/2026-12-23-f4-packaging/README.md)).

  Đóng 24/12: chủ dự án build trực tiếp, không qua Docker, nên bỏ điều kiện build thử image Docker ngày 24/12; image này chưa được build. Nguồn, license, dependency và nội dung gói npm, gói desktop macOS arm64 đã kiểm ([bằng chứng](../verification/baselines/2026-12-24-f3-enterprise/README.md)). Bước đóng gói tự dừng nếu có đường dẫn `enterprise`, nên gói ký, Windows và Linux sẽ được kiểm khi build ở F4 và R2–R4.

  `enterprise-adapter`

- [ ] **F4 · Electron và CLI** — CI build React, đóng gói Electron, CLI và binary Rust. Dùng lại tài nguyên giao diện khi đầu vào không đổi. Kiểm tra từng engine, MCP và helper được hỗ trợ có gọi node, npm hoặc npx hay không. Xử lý phụ thuộc còn lại và kiểm tra lại trên máy sạch trước khi xác nhận hỗ trợ. Kiểm tra khởi động, IPC, private stdin, lease, đổi port, shutdown và khả năng quay lại bản Node đã đóng gói, mỗi lần chỉ một backend giữ quyền ghi. Thử CLI, installer và app đã đóng gói qua entry point thật. Chuyển launcher cuối cùng.

  Tiến độ 23/12: gói desktop có kèm `omb-backend`, Node vẫn là mặc định, Rust chỉ chạy với `OMB_DESKTOP_BACKEND=rust`; đã thử chuyển Node → Rust → Node → Rust bằng Electron trên format 2 và 3, macOS arm64 ([bằng chứng](../verification/baselines/2026-12-23-f4-packaging/README.md)). macOS chỉ còn bản Apple silicon. Còn: ký, công chứng, bộ cài và cập nhật, mở app đã đóng gói, Windows, Linux, và rà các engine, MCP, helper còn gọi node, npm hoặc npx.

  `desktop-bootstrap`, `cli-and-packaging`

## Tích hợp và phát hành

- [ ] **R1 · Từng thay đổi.** Áp dụng [ma trận kiểm thử và chứng minh theo phạm vi](rust-migration-master-plan.md#52-chọn-kiểm-tra-theo-hành-vi-thay-đổi). Worktree riêng, một người sửa mỗi file chung tại một thời điểm. Chạy test Rust liên quan trên máy phát triển. Với ca cần Node, chạy trên CI ngay từ bước tái hiện. Fixture ghi sẵn giúp lặp nhanh tại máy, còn kết quả đối chiếu trực tiếp trên CI quyết định hành vi có khớp hay không. Lưu test tái hiện, bản sửa, test xanh, một lỗi chủ động mà test bắt được và cập nhật registry. So status, body, sự kiện, thứ tự và dữ liệu lưu. Trên mỗi máy chỉ build một bản release với `CARGO_BUILD_JOBS=4`. Khi đổi dispatch, chạy lại tool result 12 MiB và CPU watchdog.
  Tiến độ 22/12: 6 lỗi của [lần chạy đầy đủ](../verification/baselines/2026-12-22-startup-writes-full-run/README.md) chỉ có 3 nguyên nhân. `paired`, `workspace` và `startup` là ba phần của một test typed-code. Threads corpus là race port trong harness: Node nay thử port mới khi bị chiếm, có test đỏ với mutant và xanh với bản sửa ([bằng chứng](../verification/baselines/2026-12-22-corpus-port-retry/README.md)). Replay khởi động, `startup` và `workspace` xanh sau A1. Còn đỏ: `paired`, chờ `botLink`, `botMove` và `move` của B3.
- [ ] **R2 · Ứng viên tích hợp.** Trên CI, tách binary mặc định khỏi bản contract-fixture. Chạy lint, rustfmt, ma trận Clippy, cargo deny, kiểm tra SQLite và bộ differential đầy đủ trên cùng SHA. Kiểm tra bản release mặc định qua CLI, Companion và Electron đóng gói. Dùng tài khoản thử có phép cho provider thật. Đóng mọi lỗi nghiêm trọng hoặc mức cao. Lưu bằng chứng cho từng hành vi phụ thuộc hosted hoặc xin quyết định khi thiếu phương án tương đương.
  Tiến độ 23/12 (đợt bốn): 1.013 test so với Node chỉ còn `paired` đỏ, quay về Node 7/7 ([bằng chứng](../verification/baselines/2026-12-23-wave-four-gate/README.md)).
  Tiến độ 23/12: toàn bộ kiểm tra sau đợt ba trên macOS chỉ còn `paired` đỏ ([bằng chứng](../verification/baselines/2026-12-23-wave-three-gate/README.md)). Còn: thiết bị và tài khoản thật, lặp lại đủ bộ kiểm tra local trên cùng SHA; Linux hoãn (24/12).
- [ ] **R3 · Rollback.** Từ checkout sạch, cài mới, nâng cấp, ngắt giữa chừng rồi phục hồi. Trên từng layout, Node ghi → Rust đọc và ghi → Node tiền nhiệm đọc và ghi → Rust mở lại. So cả approval, pending turn, receipt, secret, device trust và cấu hình. Lặp lại trên gói cuối sau lần diễn tập sớm.
  Tiến độ 22/12: diễn tập sớm với bản release mặc định và gói Node 0.1.213 trên format 2 và 3, không mất dữ liệu trong các bước đã thử. Đã sửa lỗi Node trả lời lại lượt Rust đã trả lời ([bằng chứng](../verification/baselines/2026-12-22-production-rollback/README.md)). Còn: gói Electron, Linux, kill -9 ở từng bước, và lặp trên gói cuối.
- [ ] **R4 · Nghiệm thu backend.** Trên máy sạch, xác nhận bản đóng gói chạy các luồng F4 mà không tải thêm Node, gọi Node hệ thống hoặc yêu cầu cài công cụ build. Chạy lại P2 và P3 trên ứng viên cuối. Chạy một lượt thật ngắn cho từng provider được hỗ trợ bằng tài khoản thử (chuyển từ A2 theo quyết định 24/12). Tổng RSS đỉnh đồng thời backend, Companion và helper bắt buộc ≤ 30.000.000 byte. Không có hồi quy phía client. Đo chưa kết luận thì giữ mở. Kiểm tra macOS arm64 trước, rồi Windows x64; VPS Linux hoãn tới sau đó (quyết định 24/12). Lặp đầy đủ trên từng nền tảng công bố. Tách quyết định phát hành opt-in và bật mặc định. [#9726](../verification/sandbox-decision.md) còn mở thì không bật Claude mặc định.
- [ ] **R5 · Sau khi backend đạt.** Đo tăng dần đến 34 bot thực sự chạy chồng thời gian. Mỗi bot có trạng thái, quyền, credential, lịch chạy và phục hồi độc lập. Gây lỗi một bot và kiểm tra 33 bot còn lại. Tính mọi tài nguyên bắt buộc kể cả engine và sandbox trong giới hạn 1.000.000.000 byte. Nếu vượt, giữ cách ly và ghi chi phí thực. Chạy lại tất cả điều kiện trên cùng bản tích hợp và duy trì kiểm tra với upstream.
- [ ] **R6 · Mốc desktop riêng.** Chỉ khởi động D0 khi backend và Companion hoàn tất và có ủy quyền. Theo [kế hoạch Dayfold và Nếp](../docs/plans/desktop-host-migration/README.md).

Theo dõi sau mỗi lần tích hợp bằng ID, SHA, người phụ trách, test còn đỏ, link log, thời gian chờ build và bước tiếp theo. Đếm nhóm có bằng chứng production và điều kiện phát hành còn mở. Không suy ra phần trăm hoàn thành từ số test hoặc số commit.
