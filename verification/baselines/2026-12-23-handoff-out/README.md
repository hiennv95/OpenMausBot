# Work that crosses a link between the person's places: what Rust does, slice by slice

Pinned Node server v0.1.213 (commit 7e949472). Rust runs hand-offs only with `OMB_CLAUDE_DISPATCH=1`; the default build
is unchanged. Run from the repository root through `node verification/with-upstream.mjs node --test <file>`, with
`OMB_RUST_BIN` naming the binary under test. Paths in the logs show the account's home as `~`.

## 1. What the last slice left without a test

Test file: `backend/rust/tests/differential/handoff-run-edges.test.mjs` (formats 2 and 3 where the work touches a
thread store; 9 tests). The rig gained `startHold`: the engine process waits on a pipe before it runs, so a test acts in
the moment a turn has begun and no engine has answered (no sleep).

| Case | Result |
| --- | --- |
| A stop that arrives as the turn starts (engine started, nothing answered) | Rust equals Node: the far place gets `result` stopped, both rows cancelled, no engine prompt, nothing left live. Already green on the parent binary. |
| A bot held by a move (hold set before the hand-off arrives) | Rust equals Node: the place is told "<bot> is moving to Acme. It's ready there in a moment." and nothing starts. Already green. A bot that is answering cannot be held (409 "answering"), so a hold never meets work that waits; there is no such test. |
| A line on the parent port longer than 8192 bytes | Takes every grant back and ends reading: a later grant is ignored until the server restarts. Pinned by the test (green on the parent binary). |
| A line that is not JSON | Changes nothing, as Node's `receive` (a message that is not the desktop's word returns false). The earlier README said an unreadable line took the grants back; that was wrong, only a line that is too long, or the port closing, does. |
| A grant taken back while work waits | **Defect found and fixed.** The grant was read only when the hand-off arrived; work already waiting still started after the person withdrew it. Now work starts only while its place is let run commands (same reading as at arrival); otherwise its child fails with the engine refusal and the far place gets `result` failed with those words. |
| A waiting child that failed at launch left its root `waiting` for ever (also the paused-bot path) | **Defect found and fixed:** after a refusal at launch the queue is looked at again, as it is after a turn ends, so the root settles. `handoff-run-stop`'s pause test now checks that no row stays live. |

### What the desktop sends, and what a Rust backend must receive

Test (same file): `what the pinned desktop sends over the parent port is read by Rust as the pinned server reads it`.
It runs `electron/link-commands-fact.mjs` itself (`createLinkCommandsFact`, `observe` and `serverStarted`, no Electron
window; the file is identical at the pinned commit), takes the message it would post for 14 summaries of the person's
sharing (nothing, `{}`, terminal on and off, paused, `serverCommands` with strings, non-strings, empty strings,
duplicates, a string instead of a list, one place, three places), feeds that message to pinned Node's
`createLinkLimits(...).receive` and `commandsOff`, and sends the same line to Rust over its stdin. For each message the
three places (two computers and a server) are handed work; Rust takes it exactly when Node would not confine it. Not
covered by a live probe: a Cloud as the source (Rust cannot be linked to one as an accepting place); there the test
asserts Node's answer equals `on && places.cloud !== false`, which `desktop.rs`'s unit test holds Rust to.

What the desktop must do for a Rust backend to receive it (today it does not):

- `electron/rust-server-child.mjs` `spawnRustServer`: `child.postMessage` throws for every message but
  `openmausbot:desktop-mutation-token`, and `RUST_MISSING_BRIDGES` lists `openmausbot:link-commands` as having no
  receiver. `createLinkCommandsFact.send` catches the throw and logs `link commands fact sync failed`, so the server is
  never told and holds every place off (the fail-closed default). To deliver: write `JSON.stringify(message) + "\n"` to
  the child's stdin for that type, as for the owner message, and drop the entry from `RUST_MISSING_BRIDGES`.
- It must send the line again whenever the server starts (the desktop's `serverStarted()` does) because Rust forgets
  grants when it restarts.
- A line must stay under 8192 bytes: about 400 servers at `"s<8 hex>":true,` each. Longer, and Rust takes every grant
  back and stops reading.
- No other bridge is needed for this slice.

### Runs (slice 1)

- `edges-red.log`: the new file against the binary of the parent commit: 9 tests, 7 pass, 2 fail (the grant taken back, both formats). The other cases pass already: they pin behaviour the last slice had without a test.
- `edges-green.log`: this commit, `handoff-run-edges`, `handoff-run-stop` and `handoff-run` together: 47 tests, 47 pass, 0 skipped.
- `edges-defect-grant-not-checked.log`: the grant check at launch disabled: 7 pass, 2 fail (the same two).
- `gate-slice1.txt`: `cargo fmt --check` clean; clippy `-D warnings` clean for the default, `--all-features --all-targets` and `--no-default-features --all-targets`; `cargo test --bin omb-backend` (through the pinned oracle) 1 test and the library's 291 pass, 1 ignored; `cargo test --lib` 264 pass, 4 ignored; the differential set (`handoff-run`, `handoff-run-stop`, `handoff-run-edges`, `bot-link-*`, `runtime-record`, `bot-move-states`, `desktop-readiness`, `conversation-writes`, `verification/mobile-standalone-baseline`): 454 tests, 447 pass, 2 fail (`paired` and its parent), 3 skipped (not named by that run; see the next slice's gate, which names them).
