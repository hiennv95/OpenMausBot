# Tauri 2 as the OpenMausBot desktop host

Verdict: **Tauri 2 cannot replace Electron as it is used today.** The spike showed that the host-to-backend
path works. It spawns `omb-backend`, sends the owner credential over stdin only, checks the PID through
`/api/health` and loads an authorized page. Three things block a full replacement. The browser panes need
Chromium DevTools Protocol (CDP) control, and WKWebView does not offer it. The WebView cannot get the owner
header injected on `http:`/`ws:` requests, so Server-Sent Events (SSE) and WebSockets have no authorization
path that keeps the credential away from JavaScript. Electron's `safeStorage`, `powerMonitor` and
`desktopCapturer` have no official Tauri equivalent. See the [recommendation](#recommendation).

Checked on 2026-12-14 against Tauri `2.13.1`, wry `0.58.2`, tao `0.38.0` and the official plugins `2.x`.
The crate sources come from `~/.cargo/registry/src/index.crates.io-*/` and the plugin list from
`tauri-apps/plugins-workspace@v2/README.md`. The Electron inventory comes from `electron/` at `0674580ef`.
The backend is `backend/rust` from branch `codex/rust-production-reads` (`cb13860aa`), because `backend/rust`
does not exist on `main`. It was built from a `git archive` export in `/tmp`.

## 1. Spike measurements

Machine: Apple M3 with 16 GB RAM, macOS 27.2.1, rustc/cargo 1.100.0, with a logged-in GUI session.

| Step | Result |
|---|---|
| `cargo build --manifest-path backend/rust/Cargo.toml --locked --release` | Built in 64 s. `omb-backend` is 4.3 MB. |
| Spike `cargo build --release --locked`, clean target, crates already downloaded | Built in 43.6 s. The binary is 10.2 MB and was not bundled. |
| Owner WebView (`omb://localhost/`) `GET /api/auth/session` | **200** `{"kind":"loopback","scopes":["admin","client"],"environmentId":…}`, the same result as the Electron probe |
| Same-window second WebView loading `http://127.0.0.1:<port>/` directly | **401** `serverError.auth.browserNotSignedIn`: the header cannot be injected |
| That second WebView calling `fetch("omb://localhost/api/auth/session")` | Delivered to the Rust scheme handler. The handler refused it by webview label (`proxy-refused` logged). JS got `TypeError: Load failed`. |
| `document.cookie` in both WebViews | Empty. The token never reaches JS, cookies, argv, env or files. |
| `typeof window.__TAURI_INTERNALS__` in both WebViews, including the one loading an http page | `"object"`, even with `withGlobalTauri: false` |

Timings are in milliseconds from `exec`, over 5 consecutive runs. Run 1 was the first launch of a freshly
linked binary. Runs 2–5 are warm.

| Event | Run 1 | Runs 2–5 |
|---|---|---|
| `main()` entered | 576 | 5–6 |
| backend spawned → listening → health PID matched → owner accepted | 679 → 687 → 688 → 689 | 79–85 → 81–87 (≈2 ms) |
| **first window created** | **718** | **108–115** |
| owner WebView created | 794 | 173–184 |
| owner page `load` finished (served by the backend through the proxy) | 915 | 279–295 |
| authorized `/api/auth/session` result reported | 965 | 326–344 |

Memory was sampled 1 s after both pages reported, with 2 WebViews in 1 window. `ps -o rss` is in KB.
WebKit helpers are launchd-parented XPC services. They were attributed as the `com.apple.WebKit.*` PIDs that
appeared after launch.

| Process | RSS (5 runs) | `footprint` (phys, 1 run) |
|---|---|---|
| Tauri host `omb-tauri-spike` | 109,648–110,160 KB | 26 MB |
| `omb-backend` | 3,728–3,760 KB | 1.7 MB |
| `com.apple.WebKit.WebContent` ×2 (one per WebView) | 28.4–28.8 MB + 31.1–31.2 MB | 17 MB + 22 MB |
| `com.apple.WebKit.Networking` | 14.8–16.1 MB | 8.8 MB |
| `com.apple.WebKit.GPU` | 23.2–23.9 MB | 69 MB |
| **Sum** | **211–214 MB** | ≈145 MB |

The host's RSS includes shared WebKit and system framework pages. Its phys footprint is 26 MB. The pages
were tiny test pages, not the React UI. I did not measure the real UI or the Electron app on this machine,
so this run makes no Tauri-versus-Electron comparison.

To reproduce:
`CARGO_TARGET_DIR=/tmp/omb-tauri-eval/target cargo build --release --locked`, then
`python3 -I measure.py <spike-binary> <absolute omb-backend> 5`.

### What the spike does

The code is in `src/main.rs`. The order of operations is:

1. Spawn `omb-backend` with a cleared environment containing only `OMB_DESKTOP_PARENT=1`, `OMB_PORT=0`, a
   temporary `OMB_DATA_DIR` and `OMB_STATIC_DIR=static/`. stdin and stdout are piped.
2. Parse `openmausbot server on http://127.0.0.1:<port>` from stdout.
3. Poll `GET /api/health` until `app == "openmausbot"`, `pid == child.id()` and `static == true`.
4. Write `{"type":"openmausbot:desktop-mutation-token","token":…}\n` to stdin and close it.
5. Wait until `/api/auth/session` accepts the owner header.

The UI loads from the custom scheme `omb://localhost/`, which is registered with
`register_asynchronous_uri_scheme_protocol`. The scheme handler proxies each request to
`http://127.0.0.1:<port>`. It adds `x-openmausbot-desktop-owner`, `sec-fetch-site: same-origin`, and an
`Origin` on non-GET requests. It **refuses every webview whose label is not `main`**
(`UriSchemeContext::webview_label`). The spike measured that a second WebView can send requests to the
scheme. Without the label check, a page in that WebView could have sent a POST with the owner credential
attached. CORS blocks only reading the response, not sending the request. On exit the spike sends SIGTERM,
waits 2 s, then sends SIGKILL, and removes the temporary data directory.

The spike does not cover the following:

- Workspace-lease delegation (`OPENMAUSBOT_INTERNAL_DATA_DIR_LEASE`). The backend took its own standalone
  lease. A Tauri host would have to port `electron/data-dir-lease.mjs` to Rust: lease file, capability
  `v1:<pid>:<uuid>`, boot/machine identity, reaper election. The child checks that capability against
  `getppid()`, so the host process itself must hold the lease.
- Windows and Linux. On those platforms the scheme becomes `http://omb.localhost`.
- SSE, WebSockets and write routes.

## 2. Blockers, measured or read in source

1. **Browser panes rely on CDP. WKWebView has no CDP.** `electron/browser-pane-main.mjs` and
   `browser-pane-capture.mjs` use:
   - `webContents.debugger.attach("1.3")`;
   - `sendCommand` for `Runtime.evaluate`, `Page.getFrameTree`, `Emulation.setUserAgentOverride`,
     `Page.addScriptToEvaluateOnNewDocument`, `Page.handleJavaScriptDialog` and `Page.getLayoutMetrics`;
   - `capturePage`.

   Tauri/wry 0.58.2 has none of these on macOS: no debugger, no page capture (`grep` for
   snapshot/capture in `wry/src` finds only iOS code) and no per-request User-Agent. Multiple webviews in
   one window exist only behind the **`unstable`** cargo feature (`#[cfg(all(desktop, feature = "unstable"))]`
   on `Window::add_child`, `tauri/src/window/mod.rs:1235`). The spike compiled and ran it.

   Per-pane proxies need `proxy_url` with the `macos-proxy` feature, macOS 14+ only. Cookie isolation per
   pane uses `profile_identifier`. The bot-driven browser therefore needs a separately shipped Chromium
   driven over CDP, which gives up most of the size and memory savings.
2. **The owner header cannot be injected into WebView `http:`/`ws:` requests.** The spike measured a 401.
   - `on_web_resource_request` runs only inside Tauri's own `tauri://` protocol
     (`tauri/src/protocol/tauri.rs:188`).
   - `WebViewBuilder::with_headers` and `load_url_with_headers` apply only to the top-level navigation
     (`wry/src/lib.rs:1250,2280`).
   - Upstream issue [wry#1087](https://github.com/tauri-apps/wry/issues/1087) ("How to intercept an HTTP API
     request from webview?") is still open.
   - The backend refuses any non-empty session cookie (`desktop.rs` `loopback_request` →
     `UnknownSession`), so a cookie cannot replace the header.

   The workable route is the custom-scheme proxy the spike uses.
3. **The custom-scheme proxy cannot stream.** `RequestAsyncResponder::respond` takes one complete
   `Response<Cow<'static,[u8]>>` (`wry/src/lib.rs:440-455`). The streaming PR
   [wry#667](https://github.com/tauri-apps/wry/pull/667) is closed. WebKit does not run WebSockets over
   custom schemes. SSE (`EventSource`) and WebSockets therefore need one of two redesigns:
   - the host re-emits events over a Tauri `ipc::Channel`, which changes the UI's transport;
   - the backend accepts a short-lived, single-connection ticket that JS holds. This weakens the "never
     exposed to the renderer" invariant.
4. **The IPC bridge is injected into untrusted pages.** `__TAURI_INTERNALS__` was `"object"` in the WebView
   that loaded an http origin. Access is still governed by capabilities (`remote.urls`), but every browser
   pane would carry the IPC surface. Electron panes have no preload.

## 3. Capability inventory and mapping

Source key:

- **[src]**: crate source, `tauri-2.13.1`/`wry-0.58.2`, with file:line.
- **[pw]**: official plugin listed in `plugins-workspace@v2/README.md`, version from `cargo info`.
- **[spike]**: measured by the spike.

### Preload bridge (`electron/preload.cjs`, 260 paths in `electron/bridge-contract.json`)

| Namespace (paths) | What it needs from the host | Tauri 2 | Status |
|---|---|---|---|
| `cloudAccount` (29), `cloudAdd` (9), `cloudPlan` (11), `cloudSendPage` (11), `organization` (9), `companionAccount` (7), `home` (8), `environments` (11), `workspaces` (15), `twoPlaces` (5), `remoteClient` (5), `localControl` (5), `companyBackups` (10), `computerSharing` (10), `companion` (10) | Request/response and `on*` events into main-process logic. That logic is Node code in `electron/*.mjs`. | `#[tauri::command]` + `Emitter::emit` / `ipc::Channel` (core) | **Supported mechanism. All ~200 handlers must be rewritten in Rust**, since they cannot be reused from Node. |
| `app` (3), `platform`, `getCapabilities`, `onCapabilitiesChanged`, `relaunch`, `exportDiagnostics` | version, platform, restart | core `AppHandle::restart`, `tauri-plugin-os 2.4.0`, `tauri-plugin-process 2.4.0` [pw] | supported |
| `windowControls` (6), `windowFrame` (3), `rail` (8), `applySkin`, `screenFrame` | frameless window, maximize events, traffic lights | `Window::minimize/toggle_maximize/close`, `WindowEvent::Resized`, `title_bar_style` (`window/mod.rs:778`) [src] | supported (`traffic_light_position` exists in the runtime trait, `tauri/src/test/mock_runtime.rs:538`; not exercised) |
| `desktopWorkspace` (6), `desktopViewer` (5) | extra `WebContentsView`s with their own partitions | `Window::add_child` behind `unstable` [src][spike], `profile_identifier` | **partial (unstable API)** |
| `androidDevice` (4) | frames and input forwarded from main | commands + `ipc::Channel` | supported mechanism, rewrite |
| `speechStart/Stop/Finish`, `onSpeechEnd/Transcript`, `permRequestMic`, `permStatus`, `permOpenSettings`, `talkShortcut` (3), `callActive` | native speech helper child, mic permission, `systemPreferences.askForMediaAccess`, accessibility trust | child process (std/`tauri-plugin-shell 2.6.0`), `on_permission_request` (`webview/webview_window.rs:475`) [src]. No API for TCC media status or `isTrustedAccessibilityClient`. | **partial**: needs `objc2-av-foundation` / `AXIsProcessTrusted` FFI |
| `openExternal`, `openFolder`, `revealInFolder`, `openLogsFolder`, `openHtmlInBrowser`, `openInstallTerminal` | shell.openExternal / showItemInFolder | `tauri-plugin-opener 2.7.3` (`open_url`, `reveal_item_in_dir`) [pw] | supported |
| `pickFolder`, `saveFile`, `confirm`, `computerSharing.chooseFolder` | dialogs | `tauri-plugin-dialog 2.9.0` [pw] | supported |
| `copyText` | clipboard | `tauri-plugin-clipboard-manager 2.5.0` [pw] | supported |
| `getPathForFile` | `webUtils.getPathForFile` (dropped File → path) | `DragDropEvent::Drop { paths }` (core) | partial: paths come from a window event, not from a `File` object, so the UI must change |
| `setCredential` | `safeStorage.encryptStringAsync` | none in core or plugins. `stronghold` [pw] is its own encrypted vault, not the OS keychain. | **missing**: third-party `keyring` crate or Keychain/DPAPI/libsecret FFI |
| `openAtLogin` (3) | `setLoginItemSettings` with args | `tauri-plugin-autostart 2.7.0` [pw] | supported (macOS LaunchAgent/AppleScript modes, args supported) |
| `updater` (6), `updatesConsent` (3) | electron-updater feeds, staged install | `tauri-plugin-updater 2.14.1` [pw] | **partial**: a different signed manifest format. Existing installs need a final Electron release that migrates them. |
| `setUnreadCount` | `app.setBadgeCount` | `Window::set_badge_count` (`window/mod.rs:2042`) [src] | supported |
| `routines` (3), `companion.keepAwake` | `powerSaveBlocker` | none | **missing**: needs `IOPMAssertionCreateWithName` / `SetThreadExecutionState` FFI or a `keepawake` crate |
| `desktopNotices`, `desktopAnalytics`, `desktopLanguage`, `desktopProfile`, `alwaysOnHome`, `approvals`, `beginScreenPreviewIntent`, `onChatLink`, `onOpenAppSettings`, `onPackageInstall` | app state + events | commands/events | supported mechanism, rewrite |

### Main-process capabilities

| Electron capability (where) | Tauri 2 | Status | Source |
|---|---|---|---|
| `WebContentsView` browser panes, multiple per window (`browser-pane-main.mjs`, `main.mjs:161,1358`) | `Window::add_child` | **partial (unstable)** | [src] `window/mod.rs:1235`, [spike] two WebViews in one window |
| CDP `debugger.*`, `capturePage` (browser panes) | none on macOS (WKWebView) | **missing (blocker 1)** | [src] wry has no debugger or snapshot API on macOS |
| Per-pane `session.setProxy({socks5})` (`browser-pane-main.mjs:443`) | `WebviewBuilder::proxy_url` + feature `macos-proxy` | partial (set at build time, macOS 14+) | [src] `webview/mod.rs:1189` |
| Per-pane UA per request (`onBeforeSendHeaders`) | `user_agent` (per webview, static) | partial | [src] `webview/mod.rs:1115` |
| Owner header injection, `defaultSession.webRequest.onBeforeSendHeaders` (`server-session.mjs:35`) | none for http/ws. Custom-scheme proxy instead. | **missing natively; workaround works for request/response, not SSE/WS (blockers 2, 3)** | [spike] 200 vs 401; [src] `wry/src/lib.rs:440-455`, `tauri/src/protocol/tauri.rs:188` |
| Block other sessions from reaching the server (`onBeforeRequest` cancel) | `on_navigation` covers navigations only. Subresource fetches cannot be blocked. | partial | [src] `webview/mod.rs:630` |
| `setPermissionRequestHandler` | `on_permission_request` | supported | [src] `webview_window.rs:475`; wry WKUIDelegate media capture |
| `will-download` | `on_download` | supported | [src] `webview/mod.rs:747` |
| `setWindowOpenHandler` | `on_new_window` | supported | [src] `webview/mod.rs:687` |
| `safeStorage` (`main.mjs:375-396,790,876`) | none | **missing** | [pw] list has no keychain plugin |
| `Tray` (`system-tray.mjs`, `lending-indicator.mjs`) | `tray::TrayIconBuilder` (feature `tray-icon`) | supported | [src] `tauri/Cargo.toml` feature `tray-icon` |
| `globalShortcut` (`talk-shortcut.mjs`) | `tauri-plugin-global-shortcut 2.4.1` | supported | [pw] |
| `Notification` (`desktop-notifications.mjs`, `cloud-*.mjs`) | `tauri-plugin-notification 2.8.1` | supported for show; click handling and images on desktop not verified | [pw] |
| Deep links `setAsDefaultProtocolClient("openmausbot")`, `open-url` (`main.mjs:2833`) | `tauri-plugin-deep-link 2.6.3` | supported (macOS needs the scheme in the bundle's Info.plist) | [pw] |
| `requestSingleInstanceLock` + `second-instance` (`main.mjs:188`) | `tauri-plugin-single-instance 2.5.5` | supported | [pw] |
| `autoUpdater` / electron-updater (`updater.mjs`) | `tauri-plugin-updater 2.14.1` | partial (feed migration) | [pw] |
| `Menu` app menu, context menus, `popup` | `tauri::menu::{Menu, MenuBuilder}`, `Window::popup_menu` | supported | [src] `tauri/src/menu`, `window/mod.rs:1568` |
| `dialog.showOpenDialog/showSaveDialog/showMessageBox` | `tauri-plugin-dialog 2.9.0` | supported | [pw] |
| Drag-drop paths (`webUtils.getPathForFile`) | `DragDropEvent` | partial (UI change) | [src] |
| `desktopCapturer.getSources` + `setDisplayMediaRequestHandler` (`main.mjs:2165,2862`) | none | **missing**: needs ScreenCaptureKit FFI | [src] no API in tauri/wry |
| Computer use / CUA, pointer and speech helpers (`cua.mjs`, `build-pointer-helper.mjs`) | separate native helpers spawned as children | supported (process spawn is std Rust) | helpers are already native |
| `utilityProcess.fork` server/companion child (`main.mjs:1112`, `companion.mjs:237`) | `std::process::Command` with stdin/stdout pipes | supported | [spike] PID-matched health, stdin token |
| Workspace lease delegation (`data-dir-lease.mjs`) | must be ported to Rust in the host | not provided by Tauri (app code) | env name `OPENMAUSBOT_INTERNAL_DATA_DIR_LEASE` |
| `powerMonitor` resume / lock-screen / on-ac (`updater.mjs`, `server-status.mjs`, `cloud-sync-main.mjs`) | none | **missing**: `NSWorkspace` notifications / `WM_POWERBROADCAST` FFI | [src] no power events in tauri/tao |
| `powerSaveBlocker` | none | **missing** | — |
| `setContentProtection`, `setAlwaysOnTop(…,"screen-saver")`, `setVisibleOnAllWorkspaces` (`point-panels.mjs`, `talk-panel.mjs`) | `set_content_protected`, `set_always_on_top` (bool only, no level), `set_visible_on_all_workspaces` | partial (no window level) | [src] `window/mod.rs:1932,2222,2235` |
| `app.dock` icon/hide, `setBadgeCount` | `set_activation_policy`, `set_dock_visibility`, `set_badge_count` | supported | [src] `app.rs:769,789` |
| `systemPreferences.isTrustedAccessibilityClient`, `getMediaAccessStatus` | none | **missing** (FFI) | — |
| `nativeTheme` | `Window::theme`, `ThemeChanged` event | supported | [src] |
| `screen.getAllDisplays`, `getCursorScreenPoint` | `available_monitors`, `cursor_position` | supported | [src] `window/mod.rs:1735,1862` |
| `clipboard` | `tauri-plugin-clipboard-manager 2.5.0` | supported | [pw] |
| Accessibility of web content | native WebView accessibility (WebKit AX tree) | supported by the platform; not measured | — |

## Recommendation

**Do not adopt Tauri 2 as an Electron replacement now.** If the gaps below are closed first, it could
become the host for the main UI only, with these steps:

1. Run browser panes in a separately shipped Chromium driven over CDP. This is required for
   `debugger.*`, `capturePage`, per-request UA and per-pane proxies on macOS.
2. Choose an owner-authorized transport for SSE and WebSockets: an IPC `Channel` bridge or a host-minted
   single-use ticket. Then route all request/response traffic through the custom-scheme proxy, and keep
   the proxy's label check as a tested security invariant.
3. Port `data-dir-lease.mjs` to the Rust host.
4. Write native code for the keychain, power events and power-save assertions, ScreenCaptureKit, and the
   TCC/accessibility status calls.
5. Rewrite the ~200 Node main-process handlers behind the 260 bridge paths as Rust commands.
6. Migrate the updater feed.

What the spike measured for:

- The process model and the backend contract work on Tauri without change.
- Host startup is fast: first window 108–115 ms warm, 718 ms on first launch.
- The host's own footprint is small: 26 MB.
- WebKit helpers still cost about 100 MB RSS for two WebViews.

What the spike measured against: the two security-sensitive Electron features the desktop depends on most,
CDP-driven panes and header injection below JavaScript, are absent from WKWebView. Their replacements need
new protocol design, not porting.
