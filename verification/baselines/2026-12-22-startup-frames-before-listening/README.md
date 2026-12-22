# Startup model lists read before the port is announced, 22 December 2026

Base: `codex/rust-backend-replay-baseline` at afa2cb59. Upstream: `7e949472` (v0.1.213). macOS arm64, Node v26.13.0, Rust release builds with `CARGO_BUILD_JOBS=4`. Default binary SHA-256 before `c86238ca96ef074df5b404df2559b077e62f13e87ca84c395fcbf2c89c856f7d`, after `d55bc12b6bdabdcd98ae6462c6ce9840ba0e03a69be2ee6995d91eda1fb9cafb`.

Pinned Node starts every startup model read while it loads and does not wait for them before it listens. A read that runs no process settles within milliseconds, before the port opens; one that runs the engine's CLI settles after. Rust started all of them after announcing its port, so a snapshot taken at once had a cursor that then moved.

Rust now finishes every read that runs no process, saving its list and publishing its `config` frame, before it prints the port. Kimi, Grok, Qwen, Pi and Claude count as running a process when their CLI is found; those reads, the Codex login and the native Codex list stay in the background. The reads before the port run side by side, because each may wait up to 1.2 s for a model server on this computer that accepts a connection and does not answer.

With `OMB_CLAUDE_DISPATCH=1`, a Claude that is installed but has no saved list is now read, which gives the one frame Node sends after its port opens. With dispatch off its CLI stays unstarted, as `Claude dispatch stays off unless OMB_CLAUDE_DISPATCH is 1` requires, so that frame is still missing.

| Workspace | Node before / after the port | Rust, old | Rust, new |
| --- | --- | --- | --- |
| No config.json, no engine installed | 14 / 0 | 2 / 6 | 8 / 0 |
| Claude configured and installed | 8 / 1 | 4 / 4 | 8 / 1 |

Node's 14 include engines Rust does not refresh yet. The test's PATH holds nothing: with `/usr/bin` on it, Node on macOS runs `git` for its OpenCode read, and that frame arrives after the port (13 / 1).

| Log | Result |
| --- | --- |
| [order-red.log](order-red.log), [order-green.log](order-green.log) | The two new tests in `startup-catalog-replay.test.mjs`: 0 of 2 before, 2 of 2 after |
| [mutant-kimi-pi-late.log](mutant-kimi-pi-late.log) | Defect put in on purpose: Kimi, Grok, Qwen and Pi are read after the port as if installed. Five runs, filtered output: both tests fail every time, 3 frames after the port, or the 503 below |
| [mutant-claude-early.log](mutant-claude-early.log) | Defect: the installed Claude is read before the port. The Claude test fails, 0 frames after the port against 1 |
| [mutant-instant-reads-late.log](mutant-instant-reads-late.log) | Defect: only the reads that settle at once (Codex plan, Hermes, Cline, Grok Build, Droid) start after the port. **Not caught**: they finish before the first request is served, so a client sees no difference |
| [loop-before.log](loop-before.log), [loop-after.log](loop-after.log) | Conversation links and message pins on formats 2 and 3, 20 runs each: 0 of 20 before, 20 of 20 after, for all four |
| [startup-after.log](startup-after.log) | `startup-catalog-replay.test.mjs`: 47 of 47, the 45 earlier tests and the two new ones |
| [full-before.log](full-before.log) | Every Node-run test, all `OMB_RUST_*_BIN` set, old binaries: 351 tests, 329 pass, 16 fail, 4 skipped, 2 todo |
| [full-after.log](full-after.log) | New binaries: 343 pass, 2 fail, 4 skipped, 2 todo. Both failures are `paired` (the subtest and its parent): `botLink`, `botMove` and `move` are not ported |
| [cargo-test.log](cargo-test.log) | Rust tests through pinned Node, all features: 636 pass, 0 fail |
| [clippy.log](clippy.log) | Clippy `-D warnings` on five feature sets, clean with `-A clippy::nonminimal_bool`; clippy 0.1.93 reports that lint twice in `src/announcements.rs`, which this change does not touch |

The before runs used this change's test files, except `loop-before.log`, which used the earlier link and pin tests. The link test now waits until Claude's list is saved before its first snapshot: Rust saves the list and publishes the frame in one step.

Found on the way, not fixed here: `GET /api/bots` answers 503 when it arrives while another task holds the workspace lease, such as a background save of a model list (`try_lock_owned` in `src/workspace.rs`). It appeared in 2 of the 10 defect cases and in none of the runs of this change.

Not checked: this change on Linux.
