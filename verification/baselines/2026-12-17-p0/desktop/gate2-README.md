# Gate 2: desktop chat on the Rust backend, 2026-12-18

Launch: the packaged-layout bundle from `README.md` in this folder, with `omb-backend` rebuilt at
`a5ba5e21` (`binary-gate2.sha256`, `cargo-build-release-gate2.log`), `OMB_CLAUDE_DISPATCH=1`, a copy of a
Node-created format-2 fixture directory (`data-format.json` format 2, bot with `claude-sonnet-5-5`), and
`config.json` pointing the `claude` instance at `gate2-claude-wrapper.sh.txt`, which runs
`server/testing/fake-claude-cli.ts` (streaming cadence 6 characters per 400 ms; `slow` mode for Stop).
`HOME`, `OMB_DATA_DIR` and `--user-data-dir` are scratch directories. Driven through the window's
DevTools port (`gate2-ui.mjs`, `gate2-send.mjs`, `gate2-stop.mjs`). Electron is started with
`--use-mock-keychain`: without it the first `safeStorage` call on the renamed test bundle raises a macOS
Keychain prompt and the host waits on it forever (`Opening your installation…`).

| Step | Result | Evidence |
| --- | --- | --- |
| Open the app, bot list and history load | Pass | `turn1-*.png`; `gate2-server.log` shows `server ready` |
| Send to the bot | Pass: `POST /api/bots/{id}/messages` 202 | `turn1-final.png` |
| Reply streams | Pass: the reply grew in 10 steps (27 to 98 characters) before it completed | `turn1-streaming-1.png`, `turn1-streaming-2.png`; the script prints the lengths |
| Second turn, Stop | Pass: the button "Stop this turn" showed, `POST /api/bots/{id}/interrupt` 200, button gone within 1 s, the thread reads "You stopped this." with Retry, no fake engine process left | `turn2-running.png`, `turn2-after-stop.png` |
| Restart the app | Pass: the child exited 0 and the lease was released; the relaunch reached `server ready` | `gate2-server.log`, `gate2-electron-stdout-*.log` |
| History intact after restart | Pass: 8 rows (greeting card, 2 user texts, 2 bot texts, 2 digests, 1 activity) and the stopped state read back the same | `after-restart.png`, `history-after-restart.txt` |
| Send after restart | Pass: a third message got a reply (`--resume` launch in `gate2-fake-claude-launches.jsonl`) | `turn3-final.png` |

Backend gaps seen (for the backend session, not fixed here):

1. `/api/instances` reports the Claude instance as `snapshot: {state: "unavailable", reason: "Engine status has not been checked"}`
   (`backend/rust/src/engine/provider_view.rs:174`). The UI then shows "Setup required", a "Connect an AI"
   card and "Connect an AI to start" under the chat although the send works. Node probes the CLI and reports a ready state
   (`instances-gate2.txt`).
2. `GET /api/bots?messages=200&tail=50` answers 501 with an empty body; `tail=20` (what the UI sends) and no
   `tail` answer 200. Node's behaviour for `tail=50` was not checked.
3. The routes in the registry row "Fixed-answer shell routes" still answer as listed there; the 17 desktop host bridges
   log `Feature not yet on the Rust backend` (`gate2-server.log`), none hung the host.

Not covered: reconnect of a second client (Android) and a Stop with a real engine tree.
