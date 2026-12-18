# Kế hoạch triển khai Dayfold và Nếp

Dayfold và Nếp là tên của cùng một ứng dụng desktop native bằng C++ và Slint, thay toàn bộ Electron, React và WebView nhúng trong desktop app. D0 khóa riêng package Electron đối chứng và package Electron tiền nhiệm. Phép so sánh host dùng cùng backend, Companion, dữ liệu và workload. Phép rollback dùng bản tiền nhiệm đã chỉ định. **Trạng thái desktop: chưa bắt đầu.** D0–D6 chờ mốc migrate Rust backend và Companion hoàn tất theo [kế hoạch backend](../../../tasks/plan.md#implementation-sequence). Việc tạo repo, dựng CI, khóa release Rust và làm spike desktop đều bắt đầu sau mốc đó.

Dùng C ở ranh giới ABI khi thư viện hoặc hệ điều hành yêu cầu. Toàn bộ giao diện desktop, gồm shell và browser pane, dùng Slint với API C++. D1 kiểm backend Winit của Slint trên macOS arm64 và Windows x64. Giao diện không nhúng WebView. Khả năng giữ workflow browser qua một tiến trình riêng được kiểm ở D1. [Slint Winit backend](https://docs.slint.dev/latest/docs/slint/guide/backends-and-renderers/backend_winit/)

- [Ma trận nghiệm thu và cách đo](acceptance.md)
- [Runbook chuyển đổi và rollback](rollout.md)
- [Kế hoạch backend hiện tại](../../../tasks/plan.md#implementation-sequence)
- [ADR 0003 và giới hạn của Tauri spike](../../adr/0003-keep-electron-until-a-rust-host-passes.md)

## Hai repo và hợp đồng artifact Rust

| Repo | Phần sở hữu |
| --- | --- |
| `dayfold-desktop` | Repo private dùng chung cho Dayfold và Nếp. Chứa mã và spike C++/Slint, native bridges, kiểm thử desktop, CI, installer, ký và updater. |
| Repo hiện tại | Sở hữu mã Rust backend, Rust Companion, hợp đồng và kiểm thử tương thích. CI của repo này build và cung cấp artifact Rust release theo nền tảng. Electron cũ, fixture và bằng chứng đối chứng tiếp tục nằm ở đây. |

Khi bắt đầu tích hợp với Rust trong mỗi đợt triển khai, lấy **latest release đã phát hành chính thức** từ nguồn release của repo Rust. Ghi thời điểm chọn theo UTC, release tag hoặc ID và nguồn tra cứu. Chuyển tham chiếu `latest` thành định danh artifact cố định và cập nhật `rust-artifacts.lock.json` trong `dayfold-desktop`. Nếu release đó thiếu artifact backend hoặc Companion cho một nền tảng yêu cầu, ghi blocker cho nền tảng đó và chờ bổ sung đúng release. Mỗi mục ghi component, OS/kiến trúc, phiên bản release, SHA commit nguồn, định danh hoặc URL artifact cố định và **SHA-256 của artifact tải về**. Nếu phát hành dưới dạng archive, khóa thêm SHA-256 của từng executable cần giải nén. Khóa đầy đủ macOS arm64 và Windows x64. Với cấu hình hiện tại, backend và Rust Companion chạy từ cùng binary mặc định, nên hai vai trò có thể tham chiếu cùng một artifact. Chỉ thêm mục executable riêng khi release Rust thực sự tách chúng. [Cấu hình Rust Companion hiện tại](../../../backend/rust/README.md)

Build sạch của desktop chỉ lấy artifact Rust release từ lockfile. CI xác minh phiên bản, nền tảng, kiến trúc và SHA-256 trước khi chạy test tích hợp hoặc đóng gói. Thiếu mục khóa, nguồn tải thiếu hoặc digest sai thì dừng build phát hành. Chỉ bước tạo lockfile tra `latest`. Sau đó build, kiểm thử và đóng gói dùng đúng lockfile, kể cả khi có release mới trong lúc chạy. CI desktop dùng artifact release đã khóa. Installer đi kèm binary đã xác minh để app có đủ thành phần ngay khi cài xong.

Khi bắt đầu đợt triển khai mới, dùng PR thay lockfile nếu latest release đã đổi. Chạy lại kiểm thử hợp đồng, package và rollback bị ảnh hưởng trước khi phát hành. Release manifest ghi commit desktop, revision lockfile, nguồn và digest artifact Rust đầu vào, digest executable cuối trong bundle, hash gói phát hành và ID bản build App Store Connect nếu phát hành qua Store. Nếu ký lại làm executable thay đổi byte, giữ riêng hai digest trước và sau ký để đối chiếu đúng artifact. Giữ lockfile và các package đã phát hành trong cửa sổ rollback.

## Tên sản phẩm theo thị trường

| Thị trường | Tên hiển thị |
| --- | --- |
| Quốc tế | **Dayfold** |
| Việt Nam | **Nếp** |

Dùng đúng tên theo thị trường trên app, bộ cài, About, màn hình cập nhật, trang tải và tài liệu phát hành. Giữ dấu trong tên **Nếp**. Mỗi tên đứng độc lập. OpenMausBot chỉ xuất hiện khi cần gọi đích danh bản đối chứng hoặc bản tiền nhiệm, hướng dẫn nhập dữ liệu và rollback, hoặc ghi nhận nguồn gốc kỹ thuật và giấy phép. Kiểm các bề mặt phát hành theo M12.

Giữ UI/UX hiện tại theo M11, với phần nhận diện được kiểm theo M12. D0 khóa thị trường theo cấu hình phân phối của bản cài. Đổi ngôn ngữ UI chỉ đổi bản dịch. Nó không đổi tên sản phẩm, thị trường hay kênh update. Ở kênh dùng updater riêng, chỉ nhận manifest đã xác minh chữ ký và khớp thị trường, kênh, OS và kiến trúc của bản cài. Bản Mac App Store dùng luồng cập nhật của Apple.

Đơn vị phát hành là **thị trường × nền tảng**. D0 lập bốn tổ hợp Dayfold và Nếp trên macOS arm64 và Windows x64. D5 diễn tập trên artifact ký. D6 quyết định go riêng cho từng tổ hợp.

## Nhập dữ liệu lần đầu và quay về bản cũ

| Tình huống | Hành vi đã chốt |
| --- | --- |
| Lần mở đầu tìm thấy dữ liệu cũ | Hỏi một lần **Bạn có muốn nhập dữ liệu từ ứng dụng cũ không?** Chỉ vào thẳng workspace mới khi xác nhận không có nguồn cũ. Trên bản Store, thiếu quyền đọc là trạng thái riêng. |
| Người dùng chọn **Có** | Tự phát hiện nguồn và nhập bot, hội thoại, tệp đính kèm và cấu hình workspace tương thích sang workspace mới. Người dùng chỉ cần xác nhận, không chọn tệp hay nhập lại dữ liệu. Đọc nguồn ở chế độ chỉ đọc và giữ nguyên dữ liệu gốc. Lấy snapshot nhất quán của lịch sử, cấu hình và các tệp đính kèm, gồm các ghi SQLite đã commit còn trong WAL tại thời điểm snapshot. |
| Người dùng chọn **Không** | Mở workspace mới trống và lưu lựa chọn để các lần mở sau không tự hỏi lại. |
| Nhập lỗi hoặc gián đoạn | Chỉ kích hoạt workspace mới sau khi bản sao được kiểm tra hoàn tất. Nếu nguồn đang thay đổi và không thể lấy snapshot nhất quán, xử lý như một lần nhập lỗi. Dọn bản sao dang dở, giữ nguyên nguồn và cho người dùng chọn **Thử lại** hoặc **Bắt đầu với workspace trống**. Khi app mở lại sau gián đoạn, tiếp tục xử lý ca lỗi đang dở thay vì hiện lại câu hỏi Có/Không. |
| Đăng nhập và ghép đôi | Thiết lập riêng trong Dayfold/Nếp. Phiên đăng nhập nhà cung cấp, thông tin xác thực và dữ liệu tin cậy của điện thoại ở lại app cũ. Người dùng đăng nhập nhà cung cấp và ghép đôi điện thoại lại nếu sử dụng. |
| Quay về bản desktop cũ | Electron mở dữ liệu gốc của nó. Nội dung phát sinh trong Dayfold/Nếp vẫn ở workspace mới và có thể mở lại trong Dayfold/Nếp. Đồng bộ hoặc gộp ngược lịch sử nằm ngoài đợt đầu. |

Hai workspace có profile và lease riêng. Mỗi workspace vẫn chỉ có một writer. Rollback desktop ở M08 kiểm việc quay về **workspace gốc** và giữ an toàn bản sao mới. Backend switchback theo [ADR 0001](../../adr/0001-require-rollback-after-rust-writes.md) vẫn dùng **cùng workspace fixture** nếu đợt phát hành đổi backend.

## Nền tảng phát hành đợt đầu

- **macOS Apple silicon (arm64).** Chạy trên máy Apple silicon và kiểm cả app lẫn helper ở arm64.
- **Windows (x64).** Dùng x64 cho đợt đầu theo installer Electron hiện tại. Chạy nghiệm thu trên Windows x64 với package đã ký. [Cấu hình desktop đối chứng](../../../electron-builder.yml)

macOS Intel, Linux và Windows ARM64 nằm ngoài đợt phát hành đầu tiên. D0 khóa bản hệ điều hành tối thiểu, toolchain và bộ package chính thức cho hai target trong phạm vi. Mỗi tổ hợp phát hành có bằng chứng và quyết định go riêng.

## Mục tiêu Mac App Store

Mac App Store là kênh phát hành cho macOS Apple silicon. Chuẩn bị bundle tự chứa bằng Xcode, dùng App Store Connect để nộp bản build và TestFlight để kiểm beta. Các bản cập nhật macOS đi qua Store. D0 lập danh mục executable theo từng workflow Store, gồm backend, Companion, browser, engine CLI và tool helper. Ghi component khởi chạy, nguồn và đường dẫn trong bundle, cách ký, entitlement và quyền runtime. Rà đường tải hoặc cài executable theo mục 2.4.5. D1 chạy bundle có App Sandbox với các binary đã khóa. Chứng minh một lượt đăng nhập → stream → gọi tool có approval → Stop trên engine đại diện. D5 lặp lại với mọi workflow bắt buộc dùng executable, bằng build TestFlight. Nếu workflow cần CLI ngoài phạm vi được phép hoặc chưa có bằng chứng trên bundle ký, giữ gate Store mở để quyết định phạm vi hoặc cách đóng gói. [Apple App Review Guidelines](https://developer.apple.com/app-store/review/guidelines/#hardware-compatibility) · [TestFlight](https://developer.apple.com/help/app-store-connect/test-a-beta-version/testflight-overview/) · [Đóng gói Slint trên macOS](https://docs.slint.dev/latest/docs/slint/guide/platforms/desktop/packaging/macos/#distribute-through-the-mac-app-store)

Kiểm import trên bundle ký có App Sandbox với ba trạng thái riêng: không có nguồn, nguồn đọc được và nguồn có thật nhưng chưa được cấp quyền. Khi quyền bị từ chối hoặc chưa thể xác định nguồn, ghi nhận trạng thái truy cập riêng. Ca từ chối quyền đạt khi nguồn được giữ nguyên và app cho phục hồi. Luồng một lần bấm Có giữ M08 pending đến khi có bằng chứng tiến trình nhập đọc nguồn hợp lệ hoặc có ngoại lệ UX đã duyệt và kiểm chứng. Nếu cần chọn thư mục để cấp quyền, phải duyệt ngoại lệ UX trước khi đưa vào bản Store. D1 xác định tiến trình đọc nguồn. Nếu dùng helper, kiểm quyền tại chính helper hoặc để app đọc rồi chuyển dữ liệu trong phạm vi được cấp. Quyền người dùng cấp sau khi app chạy không tự truyền qua sandbox inheritance. [Apple về truy cập tệp](https://developer.apple.com/documentation/security/accessing-files-from-the-macos-app-sandbox) · [Apple về sandbox inheritance](https://developer.apple.com/library/archive/documentation/Miscellaneous/Reference/EntitlementKeyReference/Chapters/EnablingAppSandbox.html)

Ở D0, kiểm cách hiện Dayfold/Nếp trên từng storefront. Apple bản địa hóa tên theo ngôn ngữ và locale, nên cần xác minh kết quả khi người dùng ở Việt Nam đặt máy bằng tiếng Anh và khi người dùng ở ngoài Việt Nam đặt máy bằng tiếng Việt. [App Store Connect localization](https://developer.apple.com/help/app-store-connect/manage-app-information/localize-app-information/)

## Giữ UI/UX của bản Electron

Bản Slint phải giữ thiết kế và trải nghiệm desktop hiện tại. Dùng cùng layout, màn hình, nội dung, theme, typography, mật độ, icon chức năng, thứ tự thao tác, menu và shortcut. Giữ focus, hành vi bàn phím, IME, screen reader và các trạng thái loading, empty, error, permission và reconnect. Dùng [DESIGN.md](../../../DESIGN.md) và package Electron làm đối chứng. Với dialog do OS vẽ, giữ cùng ý nghĩa, lựa chọn và kết quả thao tác.

Mọi khác biệt có thể nhìn thấy hoặc ảnh hưởng đến thao tác đều cần bằng chứng đối chiếu và review trước khi chấp nhận. Kiểm theo M11 trên từng OS và kiến trúc phát hành. Áp dụng các heuristic liên quan của Nielsen Norman Group trong review thiết kế và kiểm thử với người dùng đại diện. Khi chọn một mẫu tương tác hoặc xử lý ngoại lệ so với Electron, ghi nguồn cụ thể, phần đã đọc, điều kiện áp dụng và bằng chứng kiểm thử. [NN/g Reports](https://www.nngroup.com/reports/) · [NN/g Articles](https://www.nngroup.com/articles/) · [Quy trình review và usability test](acceptance.md#review-uiux-theo-nielsen-norman-group)

## Kiến trúc và giấy phép Slint

| Hạng mục | Bằng chứng cần có |
| --- | --- |
| Slint C++ và build | Khóa phiên bản Slint C++, backend Winit, renderer, toolchain và nguồn package. Xác nhận dependency thực tế của bundle không kéo Qt hoặc WebView vào đường chạy. Kiểm theo M10. |
| Browser panes | Tái sử dụng lớp điều khiển browser hiện có nếu đạt yêu cầu. Thử điều khiển trình duyệt ở tiến trình riêng qua CDP và hiển thị khung hình trong pane Slint native. Gửi input qua cùng phiên. Kiểm phân vùng profile, capture, popup, tải file, đóng pane, CPU và RSS. Kiểm proxy theo pane khi hoạt động, khi bị ngắt và khi phục hồi theo M03. Đây là phương án thử của D1. |
| Owner transport | Dùng client native cho các luồng backend mà desktop sử dụng qua HTTP, SSE và WebSocket. Chứng minh credential owner ở trong phần tin cậy của app và nằm ngoài browser process, frame, profile và log. |
| Giao diện native | Khai báo layout và trạng thái UI bằng `.slint`, xử lý logic trong C++. Dựng lát sidebar và chat có stream, Stop và approvals. So keyboard, focus, screen reader, IME và độ trễ với Electron. |

D0 ghi phiên bản Slint đã khóa, giấy phép được chọn và cách ghi công tương ứng. Nếu dùng Slint Royalty-free 2.0, chọn `AboutSlint` trong About mở được từ menu cấp cao hoặc badge Slint dễ thấy trên trang công khai. D5 lập danh mục theo bundle ký thực tế cho cả Dayfold và Nếp trên macOS và Windows. Ghi phiên bản, nguồn, giấy phép, bằng chứng quyền phân phối và vị trí notice của Slint, binary Rust, browser, helper, font và asset tái sử dụng. Đối chiếu `LICENSE` và `NOTICE` của nguồn được đóng gói. M10 pending nếu thiếu bằng chứng quyền phân phối, notice bắt buộc hoặc ghi công trên bề mặt đã chọn. [Giấy phép Slint Royalty-free](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md) · [LICENSE](../../../LICENSE) · [NOTICE](../../../NOTICE)

Sau D1, ghi ADR về kết quả Slint trên hai nền tảng, App Sandbox, cách vận hành browser process, cách phát hành bản vá browser engine, ranh giới IPC, phạm vi OS và số đo so với Electron. Nếu chưa có phương án browser pane native đạt M03, giữ release gate mở. [ADR 0003](../../adr/0003-keep-electron-until-a-rust-host-passes.md) ghi lại kết quả đánh giá Tauri trước đây.

## Thứ tự PR

```mermaid
graph LR
    BE["Mốc migrate backend hoàn tất"] --> D0
    D0 --> D1
    D1 --> D2
    D2 --> D3
    D2 --> D4
    D3 --> D5
    D4 --> D5
    D5 --> D6
```

Sau khi mốc migrate backend hoàn tất và công việc desktop được khởi động, D0 bắt đầu từ revision được chọn cho mốc desktop. D3 và D4 có thể phát triển song song từ D2. Dùng [ma trận nghiệm thu](acceptance.md) để gắn bằng chứng với từng PR. D3, D4 và D5 cần review trực tiếp các tương tác có thay đổi trước khi merge. D6 cần quyết định go riêng cho từng tổ hợp phát hành.

### D0. Chuẩn bị repo desktop, khóa baseline và danh tính

- [ ] Sau khi mốc migrate backend hoàn tất, dựng repo private `dayfold-desktop` và khung CI macOS arm64, Windows x64. Chốt giao diện cung cấp artifact với repo Rust hiện tại.
- [ ] Khi bắt đầu tích hợp với Rust, chọn latest release chính thức lúc đó rồi khóa phiên bản và SHA-256 trong `rust-artifacts.lock.json`. Ghi blocker cho nền tảng chưa có artifact của đúng release. Thực hiện bước khóa này khi tích hợp Rust bắt đầu trong D0.
- [ ] Ghi riêng ba vai trò trong baseline manifest. Ghi revision, version, nguồn và SHA-256 cho từng artifact cùng OS, kiến trúc và cấu hình áp dụng.
  - **Electron đối chứng** dùng để so hành vi, UI/UX và hiệu năng. Ghi backend, Companion và fixture dùng chung cho bài so host. Dùng đúng cấu hình này trong D1 và M09.
  - **Electron tiền nhiệm** là package desktop được cài lại trong M08. Ghi backend và Companion đi kèm hoặc được launcher chọn. Một package có thể giữ cả hai vai trò Electron nếu bằng chứng xác nhận từng vai trò.
  - **Node tiền nhiệm của backend** dùng cho backend switchback khi rollout đổi backend. Ghi danh tính riêng theo [ADR 0001](../../adr/0001-require-rollback-after-rust-writes.md) và [checklist chỉ định binary](../../../tasks/todo.md).
- [ ] Khóa hợp đồng danh tính trước D2–D4. Ghi cho từng tổ hợp phát hành app ID, profile và workspace riêng của từng app, khóa lease theo workspace, credential store và scope quyền, protocol handler, login item, nguồn update và kênh. Khóa cách phát hiện nguồn cũ, danh sách trường nhập được, quy tắc bỏ qua thông tin xác thực và dữ liệu tin cậy điện thoại, và cơ chế kích hoạt bản sao sau kiểm tra. Ca hai app cùng cài phải trỏ về đúng workspace của từng app. Mỗi workspace chỉ có một writer. D2 dùng hợp đồng cho supervisor và lease. D4 dùng hợp đồng cho OS bridges. D5 xác minh bằng package ký.
- [ ] Đối chiếu `electron/bridge-contract.json` với preload, handler, caller trong `src/` và các cơ chế native. Gắn quyền và ca nghiệm thu cho từng nhóm.
- [ ] Chạy các phần đối chứng của M01–M07 trên package Electron cô lập, gồm [baseline recovery Windows x64](acceptance.md#baseline-recovery-trên-windows-x64). Ghi bằng chứng fixture riêng. Với M08, ghi kết quả cài, mở và ghi dữ liệu bằng Electron tiền nhiệm để xác nhận artifact đầu vào. Giữ M08 ở trạng thái pending đến rehearsal bằng package Slint ký ở D5.
- [ ] Chạy baseline M09 và M11. Ghi đơn vị mẫu, số mẫu, chỉ số, ngưỡng pass/fail và quy tắc pending theo ma trận trước khi đo Slint. D0 hoàn tất khi cả hai baseline nền tảng có bằng chứng hợp lệ, hợp đồng danh tính được ghi và CI desktop lấy được artifact Rust release đã khóa trên cả hai nền tảng.

### D1. Kiểm chứng UI native và browser pane

- [ ] Sau D0, đặt code thử nghiệm trong `dayfold-desktop`. Chạy fixture đối chứng từ revision đã khóa của repo hiện tại. Dựng spike C++/Slint với backend Winit. Dùng cùng backend và data seed với Electron. Chạy một lát chat native và hai browser pane do Slint vẽ để đo toàn bộ đường hiển thị. Trên macOS, dùng bundle ký bật App Sandbox để kiểm quyền của tiến trình nhập, snapshot M08, danh mục executable và lượt agent đại diện trước khi chốt ADR.
- [ ] Chạy thử M01–M05 và M10 trên spike. Quan sát partial text trước settlement, reconnect, Stop, approvals, capture và input độc lập giữa hai pane. Chạy ca mất và phục hồi proxy M03 trên macOS arm64 và Windows x64 trước khi chốt ADR. Ghi lại kết quả thao tác bàn phím, IME và screen reader trên lát chat native.
- [ ] Đo thời gian tới view dùng được, đỉnh RSS toàn bộ process và package size, theo M09. Công bố bảng pass, fail hoặc thiếu bằng chứng. Ghi ADR xác nhận kết quả Slint, cấu hình renderer và các luồng Store đã chứng minh trước khi tạo các adapter production.

### D2. Supervision, quyền owner và workspace lease

- [ ] Sau D1, chạm host C++ và fixture desktop trong `dayfold-desktop`. Nối launch, health, shutdown, crash/restart và lease với backend release từ lockfile theo hợp đồng D0. Truyền owner credential qua private inherited channel.
- [ ] Unit kiểm trạng thái supervisor và quyền theo caller. Chạy M01–M02 bằng app thật với PID sai, port bận, crash, stale lease và graceful quit. Đạt khi chỉ đúng child trở thành ready, không có writer chồng nhau và các ca vượt quyền bị từ chối.
- [ ] So startup, restart và idle RSS với D0 theo M09.

### D3. Giao diện Slint native, IPC và browser panes

- [ ] Sau D2, chạm adapter host, browser pane, fixture và giao diện Slint native. Port workflow shell, chat, settings và cửa sổ phụ theo từng lát. Làm luồng nhập tự động lần đầu và màn hình Thử lại/Bắt đầu với workspace trống theo M08. Dùng Electron và `DESIGN.md` làm đối chứng về hành vi, ngôn ngữ UI và accessibility.
- [ ] Chạy unit contract, M02–M05, M10 và M11 trên app thật. Bao gồm hai pane độc lập, chat partial → settlement, Stop đúng turn, reconnect, approvals, remote workspace và browser navigation.
- [ ] So first partial, input latency và RSS khi mở pane theo M09. Thu bằng chứng hình ảnh và thao tác cho review UI.

### D4. OS bridges và desktop integration

- [ ] Sau D2, chạm native adapters, resource manifest và fixture. Kiểm credential store, quyền mở folder, keychain, permissions, tray, deep link, autostart và helper lifecycle theo hợp đồng D0.
- [ ] Chạy unit cho denied, cancelled, revoked và retry. Chạy M06–M07 trên OS thật, gồm setting permission từ chối rồi cấp lại. Test quyền và credential bằng tài khoản OS dùng thử.
- [ ] So idle/active CPU, RSS và helper tồn dư sau quit với D0 theo M09.

### D5. Cài đặt, cập nhật và rollback

- [ ] Sau D3 và D4, chạm cấu hình package, CI, updater và runbook của `dayfold-desktop`. Build từ checkout sạch với binary đã xác minh theo lockfile, rồi đóng gói với tên Dayfold hoặc Nếp đúng theo thị trường. Xác nhận artifact tuân theo hợp đồng danh tính và kiểm tra nguồn gốc binary theo M10. Rehearse cài song song, nhập tự động sang workspace riêng, giữ nguyên nguồn, đăng nhập và ghép đôi lại, rồi kiểm deep link, login item, lease và quyền OS theo hợp đồng.
- [ ] Test logic xác minh update và replay an toàn. Chạy M08–M12 bằng package đã ký cho từng tổ hợp phát hành. M12 kiểm đổi ngôn ngữ. Kênh dùng updater riêng thử từ chối manifest sai thị trường dù chữ ký hợp lệ. Bản Mac App Store kiểm storefront và cập nhật qua Apple. Kiểm cài mới và quay lại Electron trên workspace gốc sau khi Dayfold/Nếp đã ghi vào workspace mới. Thử nguồn thiếu quyền, dữ liệu đã commit trong WAL, app cũ đang ghi, import bị gián đoạn và retry theo M08. Nghiệm thu giấy phép trên bundle ký theo M10. Kiểm update và chữ ký sai theo kênh.
- [ ] Ghi số đo startup, package size, thời gian update và tổng RSS so với D0. Chạm UX cài hoặc update thì lấy review trực tiếp trước khi merge.

### D6. Phát hành theo thị trường và nền tảng

- [ ] Sau D5, chạm release manifest và ghi nhận quyết định. Chạy lại M01–M12 trên đúng artifact và cấu hình thị trường dự kiến phát hành. Khóa release manifest, hash gói phát hành, phiên bản backend và Companion, bản tiền nhiệm, cửa sổ rollback và người phụ trách. Trên macOS ghi thêm bundle ID, version, build number và ID build App Store Connect.
- [ ] Rehearse theo runbook và xác nhận artifact, update channel, managed state và evidence. Dùng TestFlight cho opt-in macOS và chỉ phát hành production qua Mac App Store sau khi qua App Review. Mở opt-in Windows cho tổ hợp đủ gate. Quyết định đổi mặc định sau khi xem kết quả opt-in.

## Điểm bắt đầu

Chỉ bắt đầu D0 khi mốc migrate backend đã hoàn tất và có yêu cầu triển khai desktop. Đề xuất dùng macOS Apple silicon làm nền tảng spike đầu vì đã có Electron và Tauri evidence trên nền tảng này. Đó là thứ tự thử nghiệm. Dựng và chạy spike Windows x64 trước khi chốt ADR của D1. Kiểm M01–M12 cho từng tổ hợp phát hành trước khi mở opt-in tương ứng.
