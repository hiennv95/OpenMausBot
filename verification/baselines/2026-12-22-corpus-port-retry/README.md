# Pinned Node in the projection corpus starts again on a taken port, 22 December 2026

Base: `codex/rust-backend-replay-baseline` at 042276da. Upstream: `7e949472` (v0.1.213). macOS arm64, Node v26.13.0.

In `2026-12-22-startup-writes-full-run/full-after.log:370` pinned Node exited with `EADDRINUSE` before serving the threads corpus, and `projection-corpus.test.mjs` failed with "pinned Node exited before serving the workspace". `node --test` runs each file in its own process and `freePortBlock` only probes, so another file can take the port first. That test passed alone twice there (`threads-rerun.log`) and three more times at 042276da during triage; those three logs were not kept. No Rust change is involved.

`startNode` now picks a fresh port and starts Node again, up to three times, when Node exits before serving. A Node that keeps failing still fails the test.

| Log | Result |
| --- | --- |
| [mutant-no-retry.log](mutant-no-retry.log) | The new test against `startNode` throwing on the first exit, as before: fails |
| [green.log](green.log) | The new test `pinned Node moves to a fresh port when another process took its first one`: passes. It holds the first port with a listener, so Node fails to bind it and must move to the second |

Command:

```bash
node verification/with-upstream.mjs node --test --test-name-pattern="fresh port" backend/rust/tests/differential/projection-corpus.test.mjs
```
