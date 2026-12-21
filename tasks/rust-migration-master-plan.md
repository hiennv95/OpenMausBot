# Master plan migration Rust toàn diện — OpenMausBot

## 1. Kiến trúc đích và mục tiêu

Chuyển toàn bộ backend, Companion, agent runtime và desktop host sang Rust. Giao diện desktop sử dụng Slint native với Rust bindings.

### Quyết định kiến trúc đã chốt

| Thành phần | Hiện tại | Kiến trúc đích |
|---|---|---|
| Backend | Node.js + Rust đang migration | Rust |
| Companion | Node.js + Rust đang migration | Rust |
| Agent runtime | Engine integration hiện tại | Rust orchestration và runtime độc lập |
| Desktop host | Electron | Rust |
| Desktop UI | React + TypeScript | Slint `.slint` |
| UI logic | TypeScript | Rust |
| Native integration | Electron APIs | Rust và OS APIs |
| Browser pane | Electron Chromium | Browser process riêng, Rust điều khiển qua CDP |
| Storage | SQLite + JSON | Giữ tương thích định dạng hiện tại |
| Desktop build | Electron Builder | Cargo và native packaging |
| Mobile | App đã phát hành | Giữ nguyên client và protocol |
| Web UI | React | Giữ cho workflow trình duyệt được hỗ trợ |

Thay đổi quyết định C++ trước đây trong `tasks/plan.md`, `docs/plans/desktop-host-migration/README.md` và `rollout.md`. Lưu kết quả đánh giá Tauri trước đây làm bằng chứng kiến trúc.

Không sử dụng Tauri hoặc embedded WebView cho giao diện desktop mới. Các binding hệ điều hành đặc thù chỉ được dùng khi Rust API chưa đáp ứng được.

### Kiến trúc tổng thể

```mermaid
flowchart TB
    subgraph Desktop["Native desktop"]
        UI["Slint UI"]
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
| Node.js | Không cần cài trên máy người dùng |
| Rust development | Build và test Rust thuần không cần Node |
| Desktop | Rust + Slint native |
| Desktop platforms | macOS arm64 và Windows x64 |
| Server platforms | macOS arm64 và Linux VPS trước |
| Rollback | Khôi phục được trên artifact thực tế |
| Mobile | Tương thích app phát hành |
| Standalone | Không phụ thuộc bắt buộc vào dịch vụ chính thức chưa được chấp thuận |

---

## 2. Tổ chức 4 agent và lịch sprint

### 2.1. Phân công cố định

| Agent | Vai trò | Giai đoạn backend | Giai đoạn desktop |
|---|---|---|---|
| **Agent A** | Core engineer | Storage, HTTP, SSE, workspace | Rust host, application state, IPC |
| **Agent B** | Runtime engineer | Engine, sandbox, concurrency | Browser process, OS integration |
| **Agent C** | Client engineer | Companion, mobile, integrations | Slint UI, workflow, accessibility |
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
| P7 | Rust desktop foundation | S43–S48 | 6 | 96 |
| P8 | Slint UI migration | S49–S60 | 12 | 192 |
| P9 | Packaging và release | S61–S68 | 8 | 128 |
| **Tổng** | **272 task chính** | **68 sprint** | **68** | **1.088** |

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
| Rust desktop foundation | S48 |
| Hoàn thành Slint UI | S60 |
| Native desktop release | S68 |

**68 tuần là dự toán theo khối lượng, không phải deadline.** Tái ước lượng sau S04 và sau mỗi phase. Nếu một phần Rust hiện tại đã đạt nghiệm thu, đóng task bằng bằng chứng và chuyển capacity sang phần còn thiếu.

---

## 3. Backlog chi tiết 68 sprint

Mỗi ô trong bốn cột agent là một task chính, có ID theo mẫu `S01-A`, `S01-B`, `S01-C`, `S01-D`. Mỗi task được cấp tối đa 4 agent-days, bao gồm kiểm thử liên quan.

Các task cùng hàng chạy song song khi không phụ thuộc kết quả của nhau. Các bước tích hợp cần kết quả trong cùng sprint sử dụng fixture hoặc contract đã khóa để triển khai trước.

### Phase 0 — Baseline và verification

**Mục tiêu:** Xác định chính xác phần Rust hiện có, phần còn thiếu và cách chứng minh migration thành công.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S01 | Build Rust sạch không Node | Audit sandbox #9726 | Tái hiện mobile streaming | Khóa upstream, predecessor và artifact |
| S02 | Tách Rust-only test | Audit engine environment | Baseline mobile T1–T5 | Audit 55 nhóm inventory |
| S03 | Ghi fixture HTTP, SSE, SQLite | Xác định policy từng bot | Kiểm tra relay, VPN và push | CI differential và inventory omission test |
| S04 | Replay startup và cache Claude | Prototype sandbox enforcement | Timeline partial, Stop, reconnect | Benchmark baseline và rollback sớm |

**Checklist nghiệm thu P0**

- [ ] Build Rust từ checkout sạch.
- [ ] Có tập test Rust thuần được xác nhận.
- [ ] Node đối chứng được dựng độc lập tại SHA `0674580efe916bd6853dcaa52ec452f4b052f10b`.
- [ ] Binary Node tiền nhiệm 0.1.204 được xác nhận riêng.
- [ ] Inventory phát hiện được module bị bỏ sót.
- [ ] Có test tái hiện sai khác startup config.
- [ ] Có bằng chứng ban đầu cho #9726.
- [ ] Có số đo RSS, startup, streaming và reconnect.
- [ ] Đã ghi nhận những giới hạn của mobile app phát hành.
- [ ] Cập nhật quyết định kiến trúc desktop Rust + Slint trong tài liệu kế hoạch.

**Đầu ra:** Baseline có thể tái lập và backlog được hiệu chỉnh theo khoảng cách thực tế.

---

### Phase 1 — Rust core và persistence

**Phụ thuộc:** P0.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S05 | Startup config và SSE ordering | Provider availability | Workspace format 2/3 | Startup differential suite |
| S06 | SSE retention và reconnect | Model catalog và login refresh | Workspace lease và stale lease | Snapshot race và slow-client test |
| S07 | Saved model và task selection | SQLite transaction và receipt | Bot create, update, pause | Storage fault injection |
| S08 | Prepared task và atomic create | Journal repair và crash recovery | Bot placement và move | Node/Rust switchback hai layout |
| S09 | Fork, branch, edit và retry | Bot deletion, Stop và tombstone | Search, pagination, attachment | Backup consistency và WAL |
| S10 | Rewind và conversation switching | Undo và interrupted operations | Read mark và asset authorization | Restore và full data integrity audit |

**Checklist nghiệm thu P1**

- [ ] SSE không mất event trong lúc snapshot.
- [ ] Cursor reconnect hoạt động đúng.
- [ ] Client chậm không làm tăng bộ nhớ không giới hạn.
- [ ] Provider bị xóa và saved model khác mặc định được xử lý đúng.
- [ ] Không có task được tạo một phần khi SQLite lỗi.
- [ ] Mỗi workspace chỉ có một writer.
- [ ] Format 2 và 3 đều hoạt động.
- [ ] Retry không ghi trùng operation.
- [ ] Crash recovery giữ transcript và receipt.
- [ ] Node tiền nhiệm đọc và ghi tiếp được dữ liệu Rust.
- [ ] Backup hỏng không ghi đè workspace tốt.

**Module chính:** `events`, `workspace`, `workspace_lease`, `registry`, `engine`.

---

### Phase 2 — Engine và security

**Phụ thuộc:** P1 cho production integration. Security audit và prototype bắt đầu từ P0.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S11 | Authorization theo ingress | Sandbox macOS từ spawn | Tách HOME, temp và config | Tự động hóa test #9726 |
| S12 | Resource grant và session revoke | Sandbox Linux | Credential và network isolation | Secret exposure và permission audit |
| S13 | Send, queue và turn lifecycle | Engine invocation parity | Desktop/mobile stream delivery | Fake-engine differential |
| S14 | Settlement, resume và steer | Stream parser và redaction | Approval Allow/Deny | Provider thật và tool-result benchmark |
| S15 | Bot API, rotate và revoke | Stop và process-tree cleanup | Approval race và timeout | Kill, crash và orphan verification |
| S16 | MCP, ACP và hooks | Engine recovery và resume | Reconnect và pending approval | Full security matrix và deviation review |

**12 ca bắt buộc cho #9726**

- [ ] Đọc `.env` của bot khác bị từ chối.
- [ ] Đọc ngoài workspace qua shell bị từ chối.
- [ ] Đọc Git history của project khác bị từ chối.
- [ ] Không thoát phạm vi qua symlink.
- [ ] Subprocess chịu cùng giới hạn.
- [ ] Không kế thừa credential ngoài quyền.
- [ ] Không đọc config hoặc session của bot khác.
- [ ] Không gọi dịch vụ chưa được cấp quyền.
- [ ] Sandbox khởi động lỗi thì bot không chạy.
- [ ] Bot đọc và ghi workspace của mình được.
- [ ] Engine startup, authentication và resume hoạt động.
- [ ] 34 bot không rò dữ liệu chéo.

**Checklist nghiệm thu engine**

- [ ] Một turn chỉ có một kết quả cuối.
- [ ] Stop đúng turn ID.
- [ ] Stop sai ID không ảnh hưởng turn khác.
- [ ] Không còn process con sau khi đã xác nhận dừng.
- [ ] Không tự cấp lại approval sau restart.
- [ ] Secret không xuất hiện khi bị chia thành nhiều fragment.
- [ ] Tool result 12 MiB và CPU watchdog đạt kiểm tra.
- [ ] Mỗi provider được hỗ trợ có bằng chứng chạy thật.

Giữ Claude dispatch tắt cho người dùng trong khi còn blocker bắt buộc. Ca 34 bot kiểm tra isolation sớm tại S16 và xác nhận lại cùng ngân sách bộ nhớ ở P6.

---

### Phase 3 — Rust Companion và mobile

**Phụ thuộc:** Core authorization, stream và engine lifecycle.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S17 | Device và backend session authority | Noise pairing và reconnect | Desktop pairing workflow | Mobile topology T1–T3 |
| S18 | Mobile routes và response filtering | Device trust, revoke và registry recovery | Standalone pairing | Mobile topology T4–T5 |
| S19 | Mobile task, transcript và attachment | Hosted credential, telemetry và listener | LAN, VPN, relay và push | Physical mobile acceptance |
| S20 | Read mark và SSE reconnect | Standalone network audit | Network switching và background recovery | Mobile regression và hosted decision |

**Ma trận kiểm thử**

| ID | Backend | Companion | Mục đích |
|---|---|---|---|
| T1 | Node | Node | Đối chứng |
| T2 | Rust | Node | Xác định sai khác backend |
| T3 | Rust | Rust | Nghiệm thu Companion |
| T4 | Node | Standalone | Đối chứng direct |
| T5 | Rust | Standalone | Nghiệm thu direct |

**Checklist nghiệm thu P3**

- [ ] Pair thiết bị mới.
- [ ] Kết nối thiết bị đã pair.
- [ ] Revoke có hiệu lực.
- [ ] Mobile hiển thị partial trước settlement.
- [ ] Stop giữa stream hoạt động.
- [ ] Approval từ điện thoại hoạt động.
- [ ] Upload và download đúng quyền.
- [ ] Reconnect khi đổi mạng.
- [ ] Đánh giá push khi màn hình khóa.
- [ ] Có bằng chứng từ app thật trên thiết bị vật lý.
- [ ] Không phát sinh request hosted ngoài phạm vi cho phép.

Emulator và reference client dùng để chẩn đoán khi chưa có điện thoại. Nghiệm thu thiết bị thật vẫn phải thực hiện.

---

### Phase 4 — Hoàn thành tính năng OSS

**Phụ thuộc:** Rust core và engine contract.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S21 | Cache administration | Scheduler và routines | Notifications | Scheduler recovery |
| S22 | Diagnostics và announcements | Webhook và Sentinel | Appearance và usage | Admin API differential |
| S23 | Room và membership | Delegation và lifecycle | Collaboration board | Multi-bot integration |
| S24 | Mention và conversation sharing | Hold, resume và cancellation | Undo và room event sync | Authorization và isolation |
| S25 | Skill discovery và precedence | Tool permission và skill execution | BotMRR import | Import privacy audit |
| S26 | Agent memory và skill history | Multi-step skill recovery | Team export và org library | Community publishing verification |
| S27 | Connected apps | Browser và computer permission | Extension access | Outbound-data audit |
| S28 | Email và Netlify | Origin, session và cancellation | Local apps và app grants | Offline và expired-grant test |
| S29 | Data sources, table và sheet | SQL và MCP data access | Image, video và voice | Data compatibility |
| S30 | Chart, persistence và reopen | Data cancellation và memory bounds | Meeting notes và recovery | Full inventory reconciliation |

#### S21–S22. Automation và administration

- [ ] Gắn ba module đang ở mức unit test vào production runtime.
- [ ] Kiểm tra cache administration qua HTTP thật.
- [ ] Đảm bảo diagnostics không lộ secret.
- [ ] Routines không chạy trùng sau restart.
- [ ] Webhook giữ đúng authentication và retry.
- [ ] Sentinel, notifications, usage limit và theme khớp hành vi.

#### S23–S24. Collaboration

- [ ] Room nhiều bot.
- [ ] Membership và responder selection.
- [ ] Mention.
- [ ] Delegation.
- [ ] Hold và resume.
- [ ] Conversation sharing.
- [ ] Board và undo.
- [ ] Không có quyền đọc chéo ngoài phạm vi.

#### S25–S26. Skills và community

- [ ] Skill precedence.
- [ ] Tool grant.
- [ ] Bộ nhớ độc lập từng bot.
- [ ] Skill nhiều bước.
- [ ] Recovery khi bị ngắt.
- [ ] Import legacy và BotMRR v2.
- [ ] Export personal và team.
- [ ] Round trip giữ room, bot, skill và routine.
- [ ] Org library.
- [ ] Phương án community publishing được kiểm chứng và chấp thuận.

#### S27–S28. Integrations

- [ ] Connected apps.
- [ ] Browser và computer.
- [ ] Browser extension.
- [ ] Local apps.
- [ ] Email.
- [ ] Netlify.
- [ ] Revoke, expired permission và offline.
- [ ] Audit dữ liệu gửi ra ngoài.

#### S29–S30. Media và data

- [ ] Image, video và voice.
- [ ] Meeting notes.
- [ ] Data sources theo inventory.
- [ ] Table, sheet và chart.
- [ ] MCP data operations.
- [ ] Save, reopen và cancel.
- [ ] File access đúng quyền.

**Gate P4:** Tất cả 55 nhóm đều có disposition rõ ràng và bằng chứng tương ứng. Những hành vi chưa có phương án thay thế được giữ mở trong registry.

---

### Phase 5 — Production Rust backend

**Phụ thuộc:** P1–P4.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S31 | Electron supervisor và Rust child | Audit Node runtime dependency | Build Electron + Rust package | CI release matrix |
| S32 | Private stdin, PID và shutdown | Loại dependency Node hệ thống | CLI và installer | License và OSS artifact audit |
| S33 | Upgrade từ Node 0.1.204 | Profile RSS và allocations | macOS arm64 acceptance | Paired benchmark |
| S34 | Interrupted upgrade và rollback | Buffer và sustained-load optimization | Linux VPS acceptance | Full differential matrix |
| S35 | Đóng lỗi core còn tồn | Đóng blocker engine và sandbox | Physical mobile regression | Clean-checkout release verification |
| S36 | Final storage switchback | Nghiệm thu 30 MB | Final installer acceptance | Release evidence và opt-in decision |

**Checklist nghiệm thu P5**

- [ ] Release binary không chứa fixture route.
- [ ] Electron gọi Rust backend đúng PID.
- [ ] Owner credential đi qua private channel.
- [ ] Port conflict, crash, restart và quit hoạt động.
- [ ] Khởi động trên máy không có Node.js hệ thống.
- [ ] CLI không đòi Rust toolchain.
- [ ] Package không chứa thành phần Enterprise ngoài quyền.
- [ ] Cài mới và nâng cấp thành công.
- [ ] Rollback sau khi Rust ghi dữ liệu thành công.
- [ ] Backend peak RSS đồng thời không vượt 30.000.000 byte.
- [ ] Không có performance regression đã xác nhận.
- [ ] Các provider, desktop và mobile cần thiết đều được kiểm chứng thật.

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

- [ ] 34 bot có thời gian thực thi chồng nhau.
- [ ] Không tuần tự hóa để đạt giới hạn RAM.
- [ ] Không chia sẻ mutable state trái phép.
- [ ] Một bot crash không làm sai trạng thái 33 bot còn lại.
- [ ] Tính đủ engine, helper, sandbox và tài nguyên bắt buộc.
- [ ] Tổng mức sử dụng đáp ứng 1.000.000.000 byte.
- [ ] Không giảm bảo mật để đạt giới hạn.

**Milestone M2: Independent agent runtime đạt nghiệm thu.**

---

### Phase 7 — Rust desktop foundation

**Phụ thuộc:** M1 và quyết định bắt đầu desktop. Lịch cơ sở triển khai sau P6 vì cùng dùng bốn agent.

#### Kiến trúc desktop đề xuất

```text
dayfold-desktop/
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── rust-artifacts.lock.json
├── build.rs
├── src/
│   ├── main.rs
│   ├── app.rs
│   ├── supervisor/
│   ├── transport/
│   ├── state/
│   ├── browser/
│   ├── platform/
│   └── import/
├── ui/
│   ├── app.slint
│   ├── components/
│   ├── screens/
│   ├── dialogs/
│   └── theme/
├── tests/
├── packaging/
└── .github/workflows/
```

Đây là cấu trúc đích dự kiến. Khởi tạo một Cargo package và chỉ thêm module khi có contract thực tế. Không tạo trước workspace nhiều crate hoặc framework nội bộ.

**Ranh giới trách nhiệm**

| Thành phần | Trách nhiệm |
|---|---|
| `.slint` | Layout, component, binding hiển thị và interaction |
| Rust application state | Dữ liệu UI, navigation và lifecycle |
| Rust supervisor | Start, stop, restart Rust backend |
| Rust transport | HTTP, SSE, WebSocket |
| Rust browser controller | CDP, capture, input và profile |
| Rust platform | Native integration macOS, Windows |
| Rust import | Phát hiện và nhập workspace cũ |

Giữ backend và Companion dưới dạng release artifact riêng để giữ đúng ownership, khả năng nâng cấp và rollback hiện có.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S43 | Rust desktop package và Slint build | Rust platform capability audit | Inventory toàn bộ React UI | Desktop CI và baseline manifest |
| S44 | Rust artifact lock và launch | Browser process inventory | Electron screenshot baseline | Windows recovery và M09 baseline |
| S45 | Native Rust HTTP/SSE client | CDP frame capture prototype | Slint sidebar và chat prototype | Signed macOS sandbox spike |
| S46 | Rust WebSocket và reconnect | Hai browser pane độc lập | IME, keyboard và screen reader | So hiệu năng và chốt ADR |
| S47 | Production Rust supervisor | Owner credential và IPC boundary | Slint shell states | M01/M02 validation |
| S48 | Lease, shutdown và crash recovery | Origin và process security | Remote workspace và reconnect | Desktop foundation gate |

**Checklist nghiệm thu P7**

- [ ] Rust host build được trên macOS arm64 và Windows x64.
- [ ] Slint sử dụng Rust bindings.
- [ ] Version Slint, Rust toolchain, Winit và renderer được khóa sau prototype.
- [ ] Không có embedded WebView.
- [ ] Rust release artifact được xác minh SHA-256.
- [ ] Private credential không xuất hiện trong UI hoặc browser process.
- [ ] Chat streaming, Stop và approval hoạt động.
- [ ] Hai browser pane có profile độc lập.
- [ ] Kiểm chứng được CDP capture, input và proxy recovery.
- [ ] Có kết quả App Sandbox trên bundle ký.
- [ ] Có benchmark so với Electron.
- [ ] ADR xác nhận tính khả thi trước khi mở rộng UI production.

Nếu browser prototype hoặc sandbox không đạt, dừng phần desktop phụ thuộc và giữ Electron cho tới khi giải quyết được.

---

### Phase 8 — Full React to Slint migration

**Phụ thuộc:** Rust desktop foundation đạt nghiệm thu.

| Sprint | Agent A | Agent B | Agent C | Agent D |
|---|---|---|---|---|
| S49 | Rust application state | Window controls và menu | Slint design tokens | Visual baseline harness |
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

Mỗi màn hình thực hiện lần lượt:

1. Ghi lại hành vi React và ảnh đối chứng.
2. Xác định dữ liệu, action và trạng thái cần thiết.
3. Tạo Rust state và callback.
4. Dựng component `.slint`.
5. Nối Rust transport và action.
6. Kiểm tra interaction bằng app thật.
7. So ảnh, keyboard, IME và accessibility.
8. Review trực tiếp trước khi merge.

Không chuyển đổi JSX sang Slint bằng cách sao chép một cách máy móc. Dùng `DESIGN.md` và ứng dụng Electron đóng gói làm chuẩn trải nghiệm.

### 8.2. Nhập dữ liệu từ ứng dụng cũ

- [ ] Khi phát hiện dữ liệu cũ, hỏi người dùng một lần về việc nhập.
- [ ] Nếu đồng ý, nhập tự động sang workspace mới.
- [ ] Nếu từ chối, tạo workspace trống và lưu lựa chọn.
- [ ] Giữ nguyên workspace nguồn.
- [ ] Nhập bot, conversation, attachment và cấu hình tương thích.
- [ ] Bao gồm các transaction SQLite đã commit còn nằm trong WAL.
- [ ] Không nhập credential, token hoặc device trust.
- [ ] Yêu cầu đăng nhập và ghép đôi lại.
- [ ] Xử lý thiếu quyền đọc và source đang được sử dụng.
- [ ] Retry khi import bị gián đoạn không tạo dữ liệu trùng.
- [ ] Electron vẫn mở được workspace gốc.
- [ ] Desktop native giữ được dữ liệu phát sinh sau import.

**Milestone M3: Desktop Rust + Slint đạt feature parity và UI parity.**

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
| M11 | UI/UX parity |
| M12 | Branding, locale và distribution |

### Ma trận release

| Sản phẩm | OS | Kiến trúc | Kênh |
|---|---|---|---|
| Dayfold | macOS | arm64 | Mac App Store |
| Dayfold | Windows | x64 | Signed installer |
| Nếp | macOS | arm64 | Mac App Store |
| Nếp | Windows | x64 | Signed installer |

Mỗi tổ hợp phải có quyết định phát hành riêng. Thực hiện TestFlight và App Review cho macOS theo kế hoạch phân phối đã ghi trong repo.

**Milestone M4: Desktop Rust + Slint thay thế Electron trong bản phát hành đạt nghiệm thu.**

---

## 4. Quy trình làm việc cho 4 agent

### 4.1. Chu kỳ một sprint

| Ngày | Công việc |
|---|---|
| Thứ hai | Chốt task, dependency, baseline và test tái hiện |
| Thứ ba | Triển khai và unit test |
| Thứ tư | Hoàn thiện implementation và integration |
| Thứ năm | Differential, runtime verification và benchmark |
| Thứ sáu | Cross-review, merge, regression và cập nhật backlog |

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

desktop/s43-a-rust-host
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

### 4.4. Trạng thái task

```mermaid
flowchart LR
    TODO --> READY
    READY --> IN_PROGRESS
    IN_PROGRESS --> IN_REVIEW
    IN_REVIEW --> VERIFIED
    VERIFIED --> DONE
    IN_REVIEW --> IN_PROGRESS
    IN_PROGRESS --> BLOCKED
    BLOCKED --> READY
```

### 4.5. Template bắt buộc của mỗi task

```markdown
# S07-A — Saved model và task selection

Phase: P1
Sprint: S07
Owner: Agent A
Reviewer: Agent D
Estimate: 4 agent-days
Depends on: S05-B, S06-B
Status: READY

## Goal

Tạo task sử dụng đúng saved model trên workspace
format 2 và format 3.

## Scope

- Model resolution
- Provider availability
- Task creation
- Atomic selection

## Implementation

- [ ] Đọc upstream behavior.
- [ ] Kiểm tra implementation Rust hiện có.
- [ ] Viết test tái hiện sai khác.
- [ ] Xử lý saved model khác mặc định.
- [ ] Xử lý provider đã bị xóa.
- [ ] Kiểm tra prepared task.
- [ ] Kiểm tra lỗi ghi SQLite.
- [ ] Kiểm tra retry và restart.

## Verification

- [ ] Rust unit test.
- [ ] Differential với Node.
- [ ] Production HTTP request.
- [ ] Format 2 và format 3.
- [ ] Fault injection.
- [ ] Node switchback.
- [ ] Benchmark.

## Acceptance

Task sử dụng đúng model.
Không tồn tại task ghi một phần.
Retry không tạo task trùng.
Node tiền nhiệm mở và ghi tiếp được.

## Evidence

Base SHA:
Candidate SHA:
Test command:
Failure before fix:
Passing result:
Runtime evidence:
Benchmark:
Remaining blockers:
```

---

## 5. Quality gates và verification

### 5.1. Definition of Done

Mỗi task code phải đáp ứng những kiểm tra áp dụng cho phạm vi thay đổi.

- [ ] Upstream behavior được xác định.
- [ ] Test tái hiện được lỗi hoặc chứng minh implementation hiện tại đã đúng.
- [ ] Thay đổi giới hạn trong phạm vi task.
- [ ] Unit test đạt.
- [ ] Integration test đạt.
- [ ] Differential test đạt.
- [ ] Workflow thật được chạy trên môi trường cô lập.
- [ ] Controlled fault được phát hiện đối với kiểm tra quan trọng.
- [ ] Không có regression hiệu năng đã xác nhận.
- [ ] Không làm giảm bảo mật.
- [ ] Cross-review hoàn tất.
- [ ] Inventory và deviation registry được cập nhật.
- [ ] Evidence có thể tái lập.

Test fixture không thay thế bằng chứng production. Những task thuần tài liệu hoặc kiểm kê sử dụng kết quả audit tương ứng.

### 5.2. Rust verification commands

Build release:

```bash
CARGO_BUILD_JOBS=4 cargo build \
  --manifest-path backend/rust/Cargo.toml \
  --locked --release
```

Kiểm tra Rust:

```bash
cd backend/rust

cargo fmt --check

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
```

Full integration trên CI có Node:

```bash
cargo test \
  --manifest-path backend/rust/Cargo.toml \
  --locked --release --all-features

node --test \
  verification/*.test.mjs \
  backend/rust/tests/differential/*.test.mjs
```

Khởi động fixture đối chứng:

```bash
node --experimental-strip-types scripts/control-omb.ts launch
```

Desktop Rust sau khi scaffold:

```bash
cargo fmt --check

cargo clippy --locked --all-targets -- -D warnings

cargo test --locked

cargo build --locked --release
```

### 5.3. Performance gate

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
| R03 | Mobile thiếu partial | High | Timeline T1–T5 | S01 |
| R04 | Backend vượt 30 MB | Critical | Profiling từng process | S04 |
| R05 | 34 bot vượt 1 GB | Critical | Early resource sizing và scaling test | S04, S37 |
| R06 | Relay và push phụ thuộc vendor | High | Kiểm chứng khả năng standalone | S03 |
| R07 | Community publishing cần hosted Admin | High | Xử lý ADR 0002 | S03, S26 |
| R08 | Rust Slint browser pane không đạt | High | CDP prototype | S45 |
| R09 | macOS App Sandbox chặn engine | High | Signed prototype | S45 |
| R10 | Slint thiếu workflow React | High | UI inventory và visual parity | S43 |
| R11 | Windows native behavior khác macOS | High | CI và prototype hai OS | S43 |
| R12 | Dependency license không phù hợp | High | Audit trước packaging | S31, S43 |
| R13 | Agent conflict trên file chung | Medium | Ownership và integration queue | Mỗi sprint |
| R14 | Disk đầy hoặc build quá nặng | Medium | Kiểm tra dung lượng và giới hạn build | Mỗi sprint |

Ba nguyên tắc không được đánh đổi:

1. Không giảm isolation để đạt mục tiêu RAM.
2. Không bỏ workflow OSS để đạt lịch dự kiến.
3. Không thay Electron trước khi native desktop đạt đầy đủ điều kiện nghiệm thu.

---

## 7. Bộ tài liệu cần tạo trong repo

Khi triển khai kế hoạch, tổ chức tài liệu như sau.

```text
tasks/rust-migration/
├── README.md
├── architecture.md
├── roadmap.md
├── backlog.md
├── dependencies.md
├── progress.md
├── risk-register.md
├── definition-of-done.md
├── verification.md
├── agents/
│   ├── agent-a-core.md
│   ├── agent-b-runtime.md
│   ├── agent-c-client.md
│   └── agent-d-integration.md
├── phases/
│   ├── 00-baseline.md
│   ├── 01-rust-core.md
│   ├── 02-engine-security.md
│   ├── 03-companion-mobile.md
│   ├── 04-feature-parity.md
│   ├── 05-production-release.md
│   ├── 06-independent-runtime.md
│   ├── 07-rust-desktop.md
│   ├── 08-slint-ui.md
│   └── 09-release.md
└── sprints/
    ├── S01.md
    ├── S02.md
    ├── S03.md
    ├── ...
    └── S68.md
```

Mỗi file sprint chứa bốn task chi tiết theo template, gồm dependency, owner, phạm vi code, checklist implementation, acceptance và evidence.

`backlog.md` là nguồn trạng thái duy nhất. Các tài liệu phase và sprint tham chiếu ID tương ứng.

### Dashboard tiến độ

| Phase | Task | Verified | Blocked | Trạng thái |
|---|---:|---:|---:|---|
| P0 | 16 | Chờ audit | Chưa xác định | Khởi đầu |
| P1 | 24 | Chờ audit | Chưa xác định | Đã có implementation một phần |
| P2 | 24 | Chờ audit | #9726 | Đã có implementation một phần |
| P3 | 16 | Chờ audit | Mobile streaming | Đã có implementation một phần |
| P4 | 40 | Chờ audit | Hosted dependencies | Đã có implementation một phần |
| P5 | 24 | Chờ audit | Phụ thuộc P1–P4 | Chờ |
| P6 | 24 | Chờ audit | Ngân sách RAM | Chờ |
| P7 | 24 | Chưa triển khai | Phụ thuộc M1 | Chờ |
| P8 | 48 | Chưa triển khai | Phụ thuộc P7 | Chờ |
| P9 | 32 | Chưa triển khai | Phụ thuộc P8 | Chờ |
| **Tổng** | **272** | | | |

Không tính phần trăm hoàn thành dựa trên số commit, số dòng Rust hoặc số test xanh. Theo dõi riêng số task đã verified, nhóm tính năng đã có bằng chứng production và release gate còn mở.

---

## 8. Sprint đầu tiên

Bốn agent có thể bắt đầu đồng thời với các nhiệm vụ sau khi chuyển sang chế độ thực thi.

| Agent | Task | Khối lượng | Kết quả phải bàn giao |
|---|---|---:|---|
| A | S01-A | 4 ngày | Bằng chứng clean build Rust không Node và danh sách test Rust thuần |
| B | S01-B | 4 ngày | Audit #9726, policy và test tái hiện bằng secret giả |
| C | S01-C | 4 ngày | Timeline lỗi mobile streaming và vị trí sai khác |
| D | S01-D | 4 ngày | Upstream lock, artifact digest, inventory baseline và hàng đợi tích hợp |

Sau S04, cập nhật toàn bộ 272 task theo bằng chứng thực tế và điều chỉnh số sprint còn lại.

### Tài liệu đối chiếu

- [Mục tiêu migration hiện tại](tasks/goal.md)
- [Điều kiện nghiệm thu migration](tasks/plan.md)
- [35 task cấp cao hiện tại](tasks/rust-execution-2026-12-21.md)
- [Rust backend architecture](docs/design/rust-backend-migration.md)
- [Inventory 55 nhóm](verification/upstream-features.json)
- [Security và deviation registry](verification/deviation-registry.md)
- [Sandbox #9726](verification/sandbox-decision.md)
- [Quy trình verification](docs/verification/README.md)
- [Desktop migration](docs/plans/desktop-host-migration/README.md)
- [Desktop acceptance M01–M12](docs/plans/desktop-host-migration/acceptance.md)
- [Pstack multi-phase plan](https://github.com/cursor/plugins/blob/main/pstack/skills/poteto-mode/playbooks/multi-phase-plan.md)

Kế hoạch áp dụng **Sequence Work into Verifiable Units** để mỗi task có kết quả kiểm chứng riêng và **Outcome-Oriented Execution** để giữ kiến trúc đích Rust + Slint xuyên suốt migration.

**Tổng kết:** 4 agent, 10 phase, 68 sprint một tuần, 272 task chính, 1.088 agent-days dự kiến. Toàn bộ desktop host và UI mới sử dụng Rust + Slint. Thời lượng sẽ được hiệu chỉnh theo khối lượng đã xác minh, không ép deadline.

Bản kế hoạch đã cập nhật trong cuộc trò chuyện. Chưa tạo file hoặc thay đổi repository trong Plan Mode.
