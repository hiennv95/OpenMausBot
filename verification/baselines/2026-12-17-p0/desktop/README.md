# Desktop on the Rust backend, 2026-12-17

Launch recipe (nothing touches the user's data):

1. Unzip the cached `electron-v43.8.13-darwin-arm64.zip`, copy `Electron.app` to `OpenMausBot.app`, rename `Contents/MacOS/Electron` to `OpenMausBot` and set `CFBundleExecutable` to match, so `app.isPackaged` is true. An unpackaged Electron never starts a server: it loads the Vite URL.
2. `Contents/Resources/app` links to the worktree (with `node_modules` linked in), `Resources/ui` to `vite build` output, `Resources/omb-backend` is a copy of `backend/rust/target/release/omb-backend` (sha256 in `binary.sha256`).
3. Run with `OMB_DATA_DIR`, `HOME` and `--user-data-dir` in a scratch directory and `--remote-debugging-port=9333`; `cdp-chat-check.mjs` reloads the page, records requests and takes `chat-ui.png`.

Results:

- Fresh data directory: Rust server ready, window on `http://127.0.0.1:8799/`, UI stuck on "Connecting to your bots…" because `/api/bots` is 404.
- Data directory seeded by the Node fixture (`scripts/control-omb.ts launch`, copied while running): `/api/bots` 200, the bot list and its history render (`chat-ui.png`). The 404 routes are in `chat-ui-requests.json`.
- Missing host bridges fail with `Feature not yet on the Rust backend: <feature>` in `electron-packaged-server.log`; none hang.
- Send and receive: not run, pending prod-dispatch.
- Electron's own log lines go to `~/Library/Logs/openmausbot/server.log`, which is outside the isolated directory; the file here holds only this run's lines.
