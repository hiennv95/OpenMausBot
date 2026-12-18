# P0 Gate 3: published Android app 3.0.2 against the default Rust release

Date 2026-12-18. Device: Samsung SM-S901E (Android 14) over USB, `com.openmausbot.companion` 3.0.2 (versionCode 30003), Google Play build, driven only with `adb` (input, uiautomator dumps, screencap).

## Setup (isolated)

- Binary: default release build of this branch (HEAD daad0be1 + this folder), sha256 in `binary-gate3.sha256`, built through `cargo-slot.sh` (`cargo-build-release-gate3.log`).
- Started by `gate3-server.mjs` through `spawnRustServer` (owner token on stdin, as the Electron host does), `OMB_CLAUDE_DISPATCH=1`, `OMB_COMPANION_DIR` set, port 8810.
- Data: a copy of a Node-created format-2 fixture dir; `config.json` points `instances.claude` at a fake Claude CLI wrapper (`gate3-claude-wrapper.sh.txt`, launches in `gate3-fake-claude-launches.jsonl`). No user data, no real Claude.
- Pairing: `POST /api/companion/pairing` (owner header) -> `verification/pairing-link.mjs` -> `openmausbot://pair` link opened on the phone with `am start -d` over temporary `adb reverse tcp:8810`. The mapping was removed at the end (`adb reverse --list` empty).
- Pre-existing pairing on the phone: only the dead disposable fixture "Rust USB 78636950" (Dec 16), shown "Not connected". No real desktop was paired. Nothing was cleared or uninstalled; the new pairing was added next to it. The phone is now also paired to "Rust gate3 fixture" (127.0.0.1:8810, now dead).

## Results

| Step | Result | Evidence |
|---|---|---|
| Pair from the app's link handler | PASS: app opened the Fixture Starter conversation; device record `SM-S901E` added (3 devices in `devices.json`) | `11-after-link.png` |
| Send 1 and reply | PASS: reply arrived in the app and in `server-thread-final.txt` (`turnSucceeded` true) | `android-turn1-final.png` |
| Reply streams | PASS: the bubble grows "Hello from t" -> "...streams i" -> "...phone ca" -> full | `android-turn5-stream-montage.png` (turn 5, frames 3/6/9/12 of 14) |
| Stop a second turn | PASS: slow fake turn, Stop button (square) tapped, composer returned to idle at once, fake Claude process gone; server marks the request `requestCancelled` and the bot turn `turnSucceeded` false | `android-turn2-running.png`, `android-turn2-after-stop-*.png`, `server-thread-after-stop.txt` |
| Force-stop and reopen the app | PASS: both stopped-turn and earlier messages are still in the thread; no new device record (still 3) | `android-relaunch.png/.xml` |
| Send again after reopen | PASS: turn 3 and later replies arrive and stream | `android-turn3-final.png`, `server-thread-final.txt` |

## Notes and gaps

- The Stop result on the phone shows the partial bot bubble ("hello from fake claude") and an idle composer; I did not see a "You stopped this" label like the desktop. Server state is the evidence of cancellation.
- Android keeps the paired fixture host after the server is gone ("Not connected" read-only mode), as on Dec 16.
- Fake Claude only: no real-engine behaviour, tool calls or permissions were exercised.
- uiautomator needed the Message field tapped each time; text entry used `adb shell input text` (no spaces issue: `%s`).
