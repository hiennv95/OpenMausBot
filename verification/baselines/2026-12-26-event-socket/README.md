# A1 follow-ups: startup config frames, /api/events over WebSocket, silent `hermes acp`, fixture port race

Pinned Node: OpenMausBot v0.1.213, commit 7e949472. Rust: default release build. macOS only; nothing here ran on Linux.

## 1. Nine config frames against eight

The seeded workspace has one instance `claude` (driver `claudeAgent`, CLI present, no saved list). Node refreshes five
engine model files (`claude`, `claudeApi`, `cline`, `grok`, `grokBuild`) and sends nine `config` frames. Rust refreshed
four and sent eight: `refresh_claude` leaves a found CLI with no saved list unread unless `OMB_CLAUDE_DISPATCH=1`.
With the switch on Rust writes the same five files and sends the same nine frames. Both are pinned in
`backend/rust/tests/differential/event-stream.test.mjs` ("every engine's startup list refresh…" and "with the dispatch
switch off…"); five runs each, all pass. The registry row holds only with the switch on.

## 2. /api/events over WebSocket

`backend/rust/tests/differential/event-socket.test.mjs`, seven tests against pinned Node: cookie sessions get hello, live
and replayed frames equal to Node; the refusal matrix (own page, upper-case origin, no/foreign/null origin, bearer,
ticket, desktop owner, anonymous, unknown credentials); client messages (any data message ends the stream, over 128 bytes
closes with 1009, close frames echoed, ping answered); revoked session and the 15 s ping frame; a stalled client; server
stop; invalid handshakes. Red first: `logs/red-before-websocket.log` (7 of 7 fail). Green: 7 of 7, five runs.

Differences: handshake version 8 (Node's `ws` accepts it) gets 400 in Rust (axum needs 13); Rust closes a revoked
session's socket at once, Node at its next heartbeat; no write deadline on upgraded sockets; "member" is a client-scope
cookie session (Rust has no Team Cloud).

## 3. `hermes acp` that never answers

`backend/rust/tests/hermes_startup.rs`: a fake `hermes` that records its pid, starts a child and reads stdin forever.
With `HERMES_ACP_MODELS_TIMEOUT_MS=2000` the port is announced while it is read, the process and its child are gone
after the timeout, and the saved list holds the config entry. Stopping the server (SIGTERM) during the read ends both
processes and the server exits. Red first (`logs/red-hermes-never-answers.log`, without the one-line change to `listed_cli`): the port was not announced
until the read ended, and with the 2 s timeout it came after the read. `listed_cli` now counts Hermes as a CLI-dependent
read where `hermes acp` would run (`hermes_catalog::runs_acp`), so the read follows the announcement. Green:
`logs/green-hermes-never-answers.log`. `ProbeProcess` already ends the group on
drop; a guard of my own was tried and shown unneeded.

## 4. "did not seed exactly one starter bot"

Qwen "has no settings" 40 of 40 passes (20 plain, 20 under CPU load); no repeat. Cause by reading
`scripts/control-omb.ts` and `server/testing/ports.ts`: the fixture probes a port and frees it, and its readiness check
trusts any `/api/health` answer. A program that takes the port in between yields exactly that error.
`verification/fixture-port-race.test.mjs` reproduces it deterministically (decoy servers on a forced `OMB_TEST_PORTS`
range): the pinned launcher fails; `verification/upstream-source.mjs` now tries up to three times. Red:
`logs/red-fixture-port-race.log`. The pinned fixture itself is not edited.

## Commands

    node verification/with-upstream.mjs node --test <file>      # OMB_RUST_*_BIN set to this tree's builds
    cargo test --locked --no-fail-fast                           # through verification/with-upstream.mjs
    cargo clippy --locked --all-targets -D warnings              # default, --all-features, --no-default-features, --features data
