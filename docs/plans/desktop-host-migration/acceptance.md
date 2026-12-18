# Ma trận nghiệm thu Dayfold và Nếp

Đối chiếu package Electron đối chứng của D0 với package Slint trên cùng OS và kiến trúc. M08 dùng Electron tiền nhiệm đã khóa. Điểm quay về của desktop là workspace Electron gốc. Nếu rollout đổi backend, chạy thêm backend switchback với Node tiền nhiệm đã chỉ định trên cùng workspace fixture. Dùng cùng revision của backend, Companion và fixture trong phép so sánh host. Tái tạo workspace từ cùng seed trước mỗi lượt. Chạy mutation trong profile, home, credential store và workspace cô lập. Dùng máy hoặc tài khoản OS thử nghiệm cho permission, updater và installer.

Test app mới trên checkout `dayfold-desktop`. Các probe Electron và hợp đồng Rust dưới đây chạy từ revision đối chứng đã khóa của repo hiện tại. Mỗi candidate ghi commit desktop, revision `rust-artifacts.lock.json`, nguồn và thời điểm UTC tra latest release, release tag hoặc ID, phiên bản và SHA-256 artifact Rust theo nền tảng.

## Bằng chứng theo giai đoạn

Nghiệm thu desktop chưa bắt đầu. Tất cả giai đoạn D0–D6 chờ mốc migrate Rust backend và Companion hoàn tất. [Điều kiện bắt đầu](README.md#thứ-tự-pr)

| Giai đoạn | Bằng chứng ghi nhận |
| --- | --- |
| D0 | Baseline Electron cho các phần đối chứng của M01–M07, cùng số đo M09 và M11. Ghi riêng bằng chứng cài, mở và ghi dữ liệu bằng Electron tiền nhiệm để chuẩn bị M08. Xác minh CI desktop lấy và kiểm được artifact Rust release đã khóa cho hai nền tảng. Kết quả của Slint vẫn pending. |
| D1–D4 | Ghi kết quả spike và từng phần đã triển khai. Gắn phạm vi, OS, artifact và giới hạn của từng probe. |
| D5 | Rehearse M08–M12 bằng package Slint ký cho từng tổ hợp thị trường × nền tảng. M08 chỉ pass khi Electron tiền nhiệm mở và ghi tiếp trên workspace gốc, đồng thời dữ liệu phát sinh ở workspace mới vẫn đọc được bằng Dayfold/Nếp. |
| D6 | Chạy M01–M12 trên artifact và cấu hình phát hành đã chỉ định cho từng tổ hợp. Bản macOS chỉ phát hành production sau App Review. |

## Workflow bắt buộc

| ID | Chạy trên app thật | Điều kiện pass | Đối chứng trong repo |
| --- | --- | --- | --- |
| M01 | Fresh start, mở workspace có sẵn, port trùng, sai health PID, crash trước và sau ready, quit trong backoff. | Ready chỉ sau khi khớp PID child và health. Một writer giữ lease. Hết retry thì hiện lỗi có thể xử lý. Quit thu hồi child và helper. Transcript đã ghi còn nguyên và turn bị gián đoạn không tự gửi lại. | [Desktop server recovery](../../verification/desktop-server-recovery.md) · [Workspace lease](../../../electron/data-dir-lease.mjs) |
| M02 | Chạy HTTP, SSE và WebSocket sử dụng thật ở cửa sổ owner, pane và workspace từ xa. Thử caller sai, navigation đổi origin, popup và redirect. Kiểm log, argv, env, storage và renderer bằng credential tổng hợp. | Owner thực hiện được workflow đã cấp quyền. Caller khác bị từ chối. Credential owner ở ngoài renderer và các kênh quan sát được kể trên. Không có event hoặc native capability đi nhầm audience. | [Owner session](../../../electron/server-session.mjs) · [Desktop server connection](../../verification/desktop-server-connection.md) |
| M03 | Chạy hai pane native với hai profile và proxy riêng. Kiểm CDP, capture, input, popup, tải file, cookie và teardown. Trong fixture cô lập, dùng đích thử có log truy cập. Ngắt proxy của một pane trong khi proxy kia còn hoạt động, thử tải mới và retry, rồi phục hồi proxy. Chạy trên macOS arm64 và Windows x64. | Khi proxy lỗi, pane bị ảnh hưởng báo lỗi và log xác nhận không có traffic đi thẳng tới đích hoặc qua proxy của pane khác. Pane còn lại tiếp tục chạy. Sau khi proxy phục hồi, retry thành công qua đúng proxy. Capture, input, cookie, session và quyền vẫn tách theo pane. | [Browser live](../../verification/browser-live.md) · [Egress của Electron](../../../electron/browser-pane-main.mjs#L442) · [Capture](../../../electron/browser-pane-capture.mjs) |
| M04 | Mở hội thoại cũ, gửi với attachment, nhận partial, reconnect, Stop trong lúc stream, approve và deny. Sau đó mở lại app. | Partial xuất hiện trước settlement. Thứ tự event và nội dung đã lưu khớp. Stop nhắm đúng turn. Approval có đúng scope và hết hiệu lực khi bị thu hồi. Không gửi trùng khi reconnect. | [Hướng dẫn verification](../../verification/README.md) · [Bridge contract](../../../electron/bridge-contract.json) |
| M05 | Pair và chuyển workspace local/remote, vào từ deep link, kiểm menu, focus, shortcut, screen reader, IME, light/dark và cửa sổ hẹp. Trên bản desktop có Companion, thử kết nối bằng pairing cũ rồi ghép đôi điện thoại lại và chạy send/reconnect. | Chọn đúng workspace. Focus quay về đúng control và text nhập, đọc được. Pairing cũ chỉ truy cập app cũ. Pairing mới có đúng quyền và hoàn thành send/reconnect trên Dayfold/Nếp. Thao tác bị từ chối giữ trạng thái phục hồi được. | [Desktop server connection](../../verification/desktop-server-connection.md) · [Desktop chat links](../../desktop-chat-links.md) · [UI rules](../../../DESIGN.md) |
| M06 | Kiểm credential store độc lập, đăng nhập mới vào nhà cung cấp, rotate và revoke. Seed thông tin xác thực tổng hợp trên app cũ để kiểm chúng không được nhập. Thử mic, screen capture, Accessibility và local network ở nền tảng có hỗ trợ. | Provider yêu cầu người dùng đăng nhập lại trên app mới. Quyền lấy đúng từ OS. Deny/revoke có hiệu lực. Nếu OS yêu cầu cấp lại, app hướng dẫn rõ. Credential test không xuất hiện ở plaintext trong log hoặc profile. | [App permissions](../../../electron/app-permissions.mjs) · [Desktop viewer](../../verification/desktop-viewer.md) |
| M07 | Kiểm tray, notification, global shortcuts, login item, sleep/wake, dialogs, drag/drop, file picker, desktop viewer và helper theo OS. | Launch, resume, foreground và quit đúng hành vi tham chiếu. Helper thoát đúng lúc, không chiếm thiết bị sau quit. Input và đường dẫn chỉ tới các thành phần được phép. | [Tray](../../../electron/system-tray.mjs) · [Desktop viewer](../../verification/desktop-viewer.md) |
| M08 | Cài mới và kiểm các ca nhập dữ liệu lần đầu bên dưới. Khi Dayfold/Nếp đã ghi dữ liệu mới, quay về đúng Electron tiền nhiệm và chạy app cũ cạnh app mới trong fixture. Thử cập nhật qua kênh tương ứng. Với kênh có updater riêng, thử ngắt update và artifact sai chữ ký. Chạy backend switchback riêng nếu rollout đổi backend. | Nguồn giữ nguyên sau import. Đích chỉ mở sau khi lịch sử, cấu hình và attachment khớp snapshot. Electron tiền nhiệm mở và ghi vào workspace gốc. Dayfold/Nếp mở lại và đọc được dữ liệu mới trong workspace riêng. Mỗi workspace chỉ có một writer. Ở kênh có updater riêng, update lỗi giữ bản đang cài dùng được. | [Luồng nhập dữ liệu](#ca-nhập-dữ-liệu-lần-đầu) · [Hợp đồng D0](README.md#d0-chuẩn-bị-repo-desktop-khóa-baseline-và-danh-tính) · [Runbook](rollout.md) |
| M09 | Chạy matched benchmark trên hai package, gồm startup, idle, chat streaming, hai pane đang tải và shutdown. Dùng quy trình bên dưới. | Ghi đủ process và mẫu, phân biệt desktop RSS và backend RSS; đạt ngưỡng đã khóa. Thiếu mẫu hoặc kết quả chưa phân định thì giữ gate mở. | [UI benchmark](../../../scripts/bench-desktop.ts) · [Backend workload và ngưỡng hiện tại](../../../tasks/todo.md) |
| M10 | Build sạch từ `dayfold-desktop`, xác minh hai vai trò Rust theo lockfile, rồi audit package và process đã nạp. Thử thiếu mục nền tảng, sai phiên bản, sai kiến trúc và artifact bị sửa làm sai SHA-256. Thử khi nguồn release có bản mới hơn sau lúc khóa. | Tất cả view desktop chạy native Slint. Kiểm manifest, thư viện đã link, executable bundle và runtime để xác nhận app dùng backend Slint đã khóa, không chứa Qt, Electron, React hoặc WebView nhúng. Build từ chối artifact thiếu hoặc sai trước khi cài hay chạy integration. Release mới sau lúc khóa không đổi binary của candidate. Bằng chứng package nối được SHA-256 artifact tải về, digest executable cuối và hash installer. Browser ở tiến trình riêng, nếu cần, được nhận diện và tính tài nguyên. Hồ sơ giấy phép theo bundle ký đầy đủ. | [Phạm vi desktop rewrite](README.md) · [Nghiệm thu giấy phép](#nghiệm-thu-giấy-phép-và-ghi-công) |
| M11 | Chụp Electron và Slint ở cùng OS, DPI, kích thước cửa sổ, locale, theme và dữ liệu. Đối chiếu ảnh và quay các luồng chat, sidebar, settings, browser pane, menus, approvals, permission và reconnect. Dùng cả chuột, bàn phím và screen reader. | Giữ layout, hierarchy, typography, màu, spacing, icon chức năng, nội dung, điểm vào, thứ tự thao tác, focus, shortcut, IME và accessibility. Đối chiếu thay đổi nhận diện theo M12. Đối chiếu cả light/dark, cửa sổ hẹp, loading, empty, error và nội dung dài. Hoàn thành review heuristic và usability test bên dưới. Review từng khác biệt về hình ảnh hoặc thao tác, kèm cặp ảnh hoặc video. | [Yêu cầu giữ UI/UX](README.md#giữ-uiux-của-bản-electron) · [UI rules](../../../DESIGN.md) |
| M12 | Chạy Dayfold và Nếp trên macOS arm64 và Windows x64. Kiểm tên trên app, About, bộ cài, hộp thoại OS, update, trang tải và tài liệu. Đổi ngôn ngữ UI trong mỗi bản cài. Ở kênh có updater riêng, thử manifest đúng tổ hợp và manifest ký hợp lệ của thị trường kia. Với Mac App Store, kiểm storefront, metadata và đường update của Apple. | Quốc tế hiện **Dayfold** và Việt Nam hiện **Nếp** đúng dấu. Đổi ngôn ngữ giữ nguyên tên, thị trường và kênh update. Ở kênh có updater riêng, updater nhận bản đúng điều kiện và từ chối bản sai thị trường trước khi tải payload hoặc cài. Bản Store cập nhật qua Apple. OpenMausBot chỉ xuất hiện ở phần đối chứng, migration, rollback hoặc ghi nhận nguồn gốc. M08 pass. | [Tên theo thị trường](README.md#tên-sản-phẩm-theo-thị-trường) · [Runbook](rollout.md) |

Đối với capability chưa xuất hiện trong bảng, thêm ca tương ứng khi audit bridge và native integrations ở D0. Ghi lý do có thể kiểm chứng nếu một ca không áp dụng cho một nền tảng.

## Ca nhập dữ liệu lần đầu

Dùng profile cô lập có bot, hội thoại, tệp đính kèm, cấu hình tương thích, thông tin đăng nhập tổng hợp và pairing cũ. Ghi vị trí, marker và digest nguồn lúc fixture không có writer khác. Trong ca chạy đồng thời, theo dõi lần ghi đã biết của Electron và xác minh importer không ghi nguồn. Kiểm trên package Dayfold/Nếp ký ở cả hai nền tảng.

| Ca M08 | Điều kiện pass |
| --- | --- |
| Nguồn có dữ liệu và người dùng chọn **Có** | App tự tìm nguồn, tạo workspace đích riêng và nhập đủ phạm vi dữ liệu đã chốt. App chỉ mở đích sau khi xác minh. Kiểm nội dung tệp đính kèm, lịch sử và digest nguồn. Kiểm thông tin đăng nhập và dữ liệu tin cậy điện thoại vẫn chỉ có ở nguồn. |
| Chọn **Không**, hoặc xác nhận không có nguồn | App mở workspace mới trống. Khi có nguồn, chỉ lần mở đầu hiện câu hỏi Có/Không. Lần mở lại không tự hỏi lại, kể cả khi nguồn vẫn còn. |
| Trên Store, nguồn có thật nhưng thiếu quyền đọc | Dùng bundle ký có App Sandbox. Kiểm từ chối hoặc hủy cấp quyền, và kiểm tiến trình thực sự đọc nguồn. App xử lý lỗi quyền riêng với ca không có dữ liệu. Nếu dùng helper, kiểm quyền tại helper hoặc bằng chứng app đọc và chuyển dữ liệu được phép. Giữ M08 pending nếu cần luồng chọn thư mục chưa được duyệt. |
| Nguồn có giao dịch đã commit trong SQLite WAL | Fixture có tin nhắn đã commit và attachment liên quan trước ranh giới snapshot, trong khi WAL chưa checkpoint. Import phải có tin nhắn và đúng bytes attachment. Đối chiếu cấu hình và tham chiếu. Nguồn giữ nguyên khi fixture không có writer khác. |
| App cũ đang ghi trong lúc nhập | Fixture sửa hội thoại, attachment hoặc cấu hình trong lúc import. Đích chỉ mở nếu khớp một snapshot hoàn chỉnh ở ranh giới đã ghi. Nếu không lấy được snapshot nhất quán, app báo lỗi có thể thử lại và giữ đích dang dở ngoài danh sách workspace. |
| Nhập lỗi, chọn **Thử lại** | Dừng giữa chừng trong fixture. App không mở bản sao dang dở, giữ nguyên nguồn và dọn dữ liệu tạm. Mở lại sau gián đoạn và thử lại với cùng nguồn. Thu được đúng một bản nhập hoàn chỉnh, không nhân đôi bot, hội thoại hay tệp. Thử cả lỗi có thể phục hồi khi app đang chạy và trường hợp mở lại sau gián đoạn. |
| Nhập lỗi, chọn **Bắt đầu với workspace trống** | App mở workspace trống, giữ nguyên nguồn và ghi nhận lựa chọn để lần mở tiếp theo không tự hỏi lại. |
| Mở Electron sau khi Dayfold/Nếp đã ghi | Dùng marker riêng cho mỗi workspace. Electron đọc được dữ liệu gốc, ghi marker của nó và không thấy marker chỉ có ở Dayfold/Nếp. Mở lại Dayfold/Nếp và xác nhận marker ở workspace mới còn nguyên, chưa gộp ngược. |

[SQLite về write-ahead log và snapshot đọc](https://www.sqlite.org/wal.html) · [Apple về quyền truy cập tệp trong sandbox](https://developer.apple.com/documentation/security/accessing-files-from-the-macos-app-sandbox)

## Nghiệm thu giấy phép và ghi công

D0 khóa phiên bản Slint, giấy phép và cách ghi công. D5 kiểm M10 trên package đã ký cho cả Dayfold và Nếp trên macOS và Windows. Đối chiếu danh mục đã duyệt với những gì thực sự có trong bundle. Ghi tên, phiên bản, nguồn, giấy phép, quyền phân phối và vị trí thông báo của từng thư viện, binary, browser/helper, font hoặc asset tái sử dụng. Xác minh `LICENSE` và `NOTICE` cần thiết có trong gói phát hành.

Với Slint Royalty-free 2.0, mở `AboutSlint` từ About qua menu cấp cao, hoặc xác minh badge trên đúng trang công khai đã chọn. Lưu bằng chứng cho từng tổ hợp phát hành. M10 chỉ pass khi danh mục bao phủ bundle, có bằng chứng quyền phân phối và các yêu cầu notice, ghi công đã được xác minh. [Giấy phép Slint Royalty-free](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md) · [LICENSE](../../../LICENSE) · [NOTICE](../../../NOTICE)

## Review UI/UX theo Nielsen Norman Group

Dùng [10 usability heuristics](https://www.nngroup.com/articles/ten-usability-heuristics/) để review mỗi lát UI ở D1 và D3. Ghi ca áp dụng, trạng thái trên Electron và Slint, hành vi quan sát được, mức ảnh hưởng và cách xử lý. Với nhóm heuristic chưa áp dụng, ghi lý do theo workflow.

| Áp dụng cho Dayfold và Nếp | Điều cần quan sát |
| --- | --- |
| Phản hồi trạng thái và ngôn ngữ quen thuộc | Khi bot đang stream, chờ quyền hoặc reconnect, người dùng biết app đang làm gì, workspace nào đang hoạt động và lượt chat đã kết thúc hay chưa. Dùng nhãn quen thuộc của sản phẩm. |
| Quyền kiểm soát và ngăn lỗi | Người dùng tìm được Stop, Cancel và Deny đúng lúc. Các hành động ảnh hưởng dữ liệu hoặc quyền hiển thị đúng đối tượng và phạm vi trước khi xác nhận. |
| Tính nhất quán, khả năng nhận ra thao tác và hiệu quả | Người dùng tìm được các thao tác thường dùng từ bố cục, menu hoặc control quen thuộc. Phím tắt, thứ tự focus và hành vi điều hướng phù hợp với desktop đối chứng và quy ước OS liên quan. |
| Nội dung cần thiết, phục hồi lỗi và trợ giúp tại chỗ | Giao diện ưu tiên nội dung liên quan đến tác vụ. Khi gửi lỗi, mất kết nối hoặc quyền bị từ chối, thông báo giải thích chuyện gì xảy ra và đưa ra bước phục hồi phù hợp. |

Tra [nhóm báo cáo Application Design](https://www.nngroup.com/reports/topic/applications/) khi cần một mẫu tương tác cho desktop. Chẳng hạn, phần giới thiệu [Application Design Showcase: 2012](https://www.nngroup.com/reports/best-applications-2/) nêu việc làm nổi các tác vụ chính và hỗ trợ nhiều đường thao tác. Chỉ dùng một case study làm căn cứ cho quyết định khi đã đọc phần liên quan và ghi lại đối tượng người dùng, tác vụ, bối cảnh và giới hạn áp dụng.

Chốt kịch bản ở D0, thử trên Electron để có baseline, rồi chạy lại trên bản Slint đóng gói trước khi mở opt-in. Mời người dùng đại diện, giao mục tiêu bằng lời trung tính và quan sát trước khi hỗ trợ. Kịch bản tối thiểu gồm chọn Có/Không khi nhập lần đầu và phục hồi một lần nhập lỗi, mở lại cuộc trò chuyện và tiếp tục sau mất kết nối, dừng một lượt đang stream, từ chối đúng yêu cầu cấp quyền, và trở về workspace local. Ghi hoàn thành không cần trợ giúp, lỗi, thời gian và điểm người dùng cần trợ giúp. Đổi thứ tự hai bản giữa các phiên khi cùng một người thử cả hai. [Usability Testing 101](https://www.nngroup.com/articles/usability-testing-101/) · [Task Scenarios](https://www.nngroup.com/articles/task-scenarios-usability-testing/) · [Product UX Benchmarks](https://www.nngroup.com/articles/product-ux-benchmarks/)

Ở D0, chốt cho từng tác vụ tiêu chí hoàn thành, thời điểm bắt đầu và kết thúc, đơn vị mẫu là một lượt của một người, số người tham gia theo nền tảng và locale, định nghĩa lỗi nghiêm trọng, ngưỡng so với Electron và cách xử lý dữ liệu thiếu. Đếm lượt bỏ cuộc hoặc cần gợi ý là không hoàn thành độc lập. Tính thời gian trên các lượt hoàn thành độc lập và báo tỷ lệ hoàn thành cùng số mẫu để tránh bỏ sót lượt thất bại.

Ngưỡng đề xuất để D0 khóa là tỷ lệ hoàn thành độc lập giảm tối đa **5 điểm phần trăm** và trung vị thời gian tăng tối đa **10%** cho từng tác vụ. Không chấp nhận lỗi mới chặn tác vụ, khiến nhầm đối tượng hoặc phạm vi quyền, hay làm mất cách Stop hoặc phục hồi. Dùng khoảng tin cậy 95% theo thiết kế mẫu đã khóa để so mức giảm tỷ lệ hoàn thành và mức tăng thời gian. Mỗi chỉ số pass khi cận trên của mức suy giảm nằm trong biên đã khóa, fail khi cận dưới vượt biên và pending khi khoảng còn cắt ngưỡng hoặc thiếu mẫu. M11 chỉ pass khi tất cả tác vụ bắt buộc đạt cả hai chỉ số và không có lỗi nghiêm trọng mới. Một lỗi nghiêm trọng mới quan sát được làm M11 fail ngay. Nếu lỗi đã có trên Electron, lưu bằng chứng trên cả hai bản. Mọi cải tiến UX vượt phạm vi giữ trải nghiệm hiện tại cần review riêng.

## Ma trận nền tảng

| Nền tảng đối chứng | Artifact Electron hiện có | Ca đặc thù của D5 |
| --- | --- | --- |
| macOS Apple silicon (arm64) | DMG và ZIP | Kiểm app và helper chạy arm64 trên máy Apple silicon. Đối chứng Electron dùng DMG/ZIP. Candidate Slint đi qua Xcode, App Store Connect và TestFlight. Kiểm theo các ca Mac App Store bên dưới. [Điều kiện Mac App Store](README.md#mục-tiêu-mac-app-store) |
| Windows x64 | NSIS và ZIP | Kiểm app và helper x64 trên máy Windows x64. Xác minh chữ ký, update qua installer, deep link, credential store và việc đóng child và helper khi quit. |

Lấy cấu hình đối chứng từ [electron-builder.yml](../../../electron-builder.yml) và [package scripts](../../../package.json). Đây là toàn bộ ma trận phát hành đợt đầu. Chốt danh sách artifact và baseline OS tại D0. Chạy M01–M12 cho mỗi tổ hợp thị trường × nền tảng. Bằng chứng gắn với artifact, cấu hình thị trường và môi trường đã đo.

## Ca Mac App Store

| Giai đoạn | Bằng chứng cần có |
| --- | --- |
| D0 | Ghi lựa chọn giấy phép Slint, phiên bản và cách ghi công nếu áp dụng. Khóa bundle ID, storefront dự kiến, cấu hình ngôn ngữ và các entitlement cần xác minh. Lập danh mục executable theo workflow, ghi nguồn binary, tiến trình khởi chạy, vị trí bundle, chữ ký và quyền runtime. |
| D1 | Dùng bundle Slint ký có App Sandbox để chạy backend/Companion, browser và helper. Trên engine đại diện, chứng minh đăng nhập → stream → gọi tool có approval → Stop. Lưu process, executable và quyền thực tế. Thử các ca M08 không có nguồn, đọc được, thiếu quyền, quyền tại helper và snapshot. Luồng dùng executable ngoài phạm vi được phép hoặc luồng import cần thao tác cấp quyền chưa được duyệt giữ gate Store mở. |
| D5 | Kiểm bundle ký bằng Xcode, ghi commit, input digest, digest gói upload, bundle ID, version, build number, ID build App Store Connect và entitlement của app/helper. Cài qua TestFlight, chạy M08–M12, thử nâng giữa hai beta build, kiểm không có updater riêng trong bản Store. Lặp lại các luồng bắt buộc dùng executable theo danh mục và các ca import M08 trên build TestFlight. Kiểm danh mục giấy phép và ghi công M10. Kiểm tên Dayfold/Nếp trên storefront cùng máy dùng locale khác nhau. |
| D6 | Chỉ phát hành production qua Mac App Store khi build qua App Review và còn đủ bằng chứng M08, M10 cùng các workflow sandbox bắt buộc. Kiểm cài bản phát hành. Quan sát đường cập nhật production khi có bản cập nhật đầu tiên và ghi bằng chứng tách khỏi rehearsal TestFlight. |

[Apple App Review Guidelines, mục 2.4.5](https://developer.apple.com/app-store/review/guidelines/#hardware-compatibility) · [TestFlight](https://developer.apple.com/help/app-store-connect/test-a-beta-version/testflight-overview/)

## Baseline recovery trên Windows x64

Tại D0, dùng package Electron đối chứng đúng hash trên máy Windows x64 với tài khoản và workspace cô lập. Chạy bốn ca có log và PID: port đã có listener, backend child crash sau ready, quit trong backoff và nhận lại workspace lease sau khi ứng dụng dừng. Ghi thời điểm và PID của listener, parent, child và helper trước/sau sự cố. Pass khi app nhận đúng child, không tạo writer thứ hai, không để child/helper tồn dư sau quit và mở lại được đúng workspace với transcript đã ghi. Khóa kết quả baseline này trước khi chấm Slint ở D1.

Fixture `verify-server-recovery.mjs` chỉ công bố hỗ trợ macOS và Linux, và không mở launcher Electron production. Ghi nhận kết quả đó dưới vai trò fixture. [Phạm vi fixture recovery](../../verification/desktop-server-recovery.md)

## Probe có sẵn trong repo hiện tại

```sh
pnpm test:electron
node scripts/verify-server-connection.mjs
pnpm build:server
node scripts/verify-server-recovery.mjs
node --experimental-strip-types scripts/bench-desktop.ts --only start,idle,stream,big
```

Probe Electron cung cấp dữ liệu đối chứng ở cấp mà từng script mô tả. `bench-desktop.ts` chạy Chrome headless để đo UI và server fixture. M09 cần probe riêng chạy hai desktop package thật và đo cả process phụ. [Quy trình fixture chung](../../verification/README.md)

## Đo tài nguyên và độ trễ

1. D0 khóa workload, đơn vị mẫu, số cặp, cửa sổ lấy mẫu RSS, số mẫu tối thiểu theo pha, chỉ số bắt buộc và ngưỡng. Dùng một lần launch độc lập cho một mẫu startup, một turn hoàn chỉnh cho một mẫu first partial, một thao tác cho một mẫu input latency và một pha workload cho CPU, peak RSS. Với số đo gần 0, khóa giới hạn tuyệt đối và đơn vị trước khi chạy.
2. Đề xuất dùng **5%** làm biên tăng tối đa cho startup, first partial, input latency và CPU so với Electron. Khóa trước tiêu chí peak RSS desktop theo mục tiêu chọn host ở D1. Với chỉ số càng thấp càng tốt, dùng khoảng tin cậy 95% ghép cặp của độ tăng: pass khi cận trên nằm trong biên, fail khi cận dưới vượt biên, pending khi khoảng còn cắt biên hoặc thiếu mẫu. Phân tích theo cặp chạy khi lấy nhiều quan sát trong cùng một phiên.
3. Chạy ít nhất năm cặp cùng cấu hình. Tách cold và warm start. Dùng cùng máy, OS, cấu hình, màn hình, provider xác định và bản sao dữ liệu. Tắt job build song song. Ghi timestamp mỗi pha và raw samples. Báo p50, p95, p99 và p99,9 khi đạt số mẫu đã khóa, với mức tối thiểu đề xuất là 10 quan sát ở phần đuôi tương ứng. Chỉ số bắt buộc thiếu mẫu giữ gate pending.
4. Ghi peak RSS đồng thời cho host, renderer Electron khi đo đối chứng, browser process riêng nếu có, GPU, network process, helper, backend và Companion. Ghi cách quy mỗi process về app. Loại lần chạy thiếu process bắt buộc. Tách desktop, backend và tổng workload. Trần 30.000.000 byte vẫn áp dụng cho workload backend đã cam kết. Ghi size installer và disk sau cài. [Workload backend M1](../../../tasks/todo.md)

## Bản ghi cho mỗi lần chạy

Ghi ID workflow, thị trường, kênh, OS, kiến trúc, SDK, commit desktop, revision lockfile, commit nguồn Rust, phiên bản và SHA-256 từng artifact, digest executable cuối trong bundle, hash gói phát hành, bundle ID/version/build number và ID build App Store Connect nếu áp dụng, vai trò artifact, fixture, bước tái lập, số mẫu, ngưỡng, kết quả, log hoặc video và quyết định pass, fail, pending hoặc không áp dụng. Khi thay artifact, ghi bằng chứng áp dụng cho artifact mới.

Tại thời điểm lập tài liệu, [Tauri spike](../../../verification/desktop-host-tauri.md) dùng hai trang nhỏ trên một máy Apple silicon. Spike đó chưa đo React và Electron theo cùng workload. Các gate của app Slint đang pending.
