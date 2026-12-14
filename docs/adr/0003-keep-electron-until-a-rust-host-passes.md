# Keep Electron until a Rust desktop host passes the desktop gates

The goal prefers Tauri for the Rust desktop host if it is verified suitable. A Tauri 2 spike on macOS 27.2.1 (Apple M3) started the default Rust backend, handed it the owner token over private stdin, and matched health to the child PID in about 2–3 ms. The first window appeared in 108–115 ms warm. Host RSS was about 110 MB, and the WebKit helpers used 98–108 MB for two small pages. The [evaluation](../../verification/desktop-host-tauri.md) records the method and sources.

Tauri 2 is not suitable as a replacement for the current desktop yet:

- Pinned browser panes drive pages over the Chromium DevTools protocol, for example `debugger.sendCommand` in `electron/browser-pane-main.mjs` and `capturePage` in `electron/browser-pane-capture.mjs`. WKWebView has no equivalent.
- The owner credential must reach the backend below JavaScript. Tauri cannot add headers to WebView `http:` and `ws:` requests. A Rust custom-scheme proxy authorized requests in the spike, but its responder needs a complete body, so SSE and WebSocket traffic would need a new transport.
- Encrypted credential storage, power events and assertions, screen capture, and permission status have no Tauri 2 equivalent and need native code.

Decision: keep Electron and React as the shipped desktop host and compatibility reference while the backend migrates. Electron launches the Rust backend directly with a private channel for credentials, as the existing probes already verify. Before choosing a Rust host, measure a host that embeds Chromium, or Tauri for the main UI only with panes in a separately shipped Chromium, against the same gates: CDP-driven panes, owner-authorized streaming below JavaScript, delegated workspace lease, native bridges, and total desktop memory compared with Electron on the same workload. This decision can be reversed: the backend contract is independent of the host, and the spike is archived in `.muse/consolidation/pending/2026-12-14-tauri-spike.tar`.
