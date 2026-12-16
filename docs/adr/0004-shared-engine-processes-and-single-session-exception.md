# Share engine processes by spawn contract and report single-session engines apart from the 34-bot budget

The goal requires 34 bots running turns at the same time in at most 1,000,000,000 bytes, and it preserves the approved external engines. Measured at 34 concurrent runtimes with one process each, Claude Code 2.1.332 used about 194 MB per runtime and Codex 0.177.1 about 96 MB. Gemini 0.33.1 used about 420 MB at N=8. No engine fits 34 separate processes in the budget ([results](../../verification/baselines/2026-12-14-pinned/engine-concurrency/RESULTS.md)).

Codex `app-server` and ACP engines can hold several sessions in one process. Pinned Node already does this for OpenCode, at about 100 MB a session against about 450 MB a process. Claude Code holds one session per process.

Decision:

- Bot sessions that have the same spawn contract (engine, account, home, configuration and permissions) may share one engine process. Bots with different spawn contracts never share one.
- If a shared engine process crashes, each bot session in it ends its turn with a clear error and keeps its stored messages. The next turn resumes the saved cursor. Bots with other spawn contracts are not interrupted. A turn that was running is not retried automatically, as in Node.
- The 34-bot gate measures 17 Codex bots and 17 ACP bots, each split into two spawn contracts. All 34 turns must overlap, and the measured peak includes the backend and every engine process.
- Single-session engines, Claude Code today, are an approved exception. Their memory is measured and published as a separate class and does not count toward the 1,000,000,000-byte limit.

Sharing processes changes Codex and ACP engines other than OpenCode from Node's one process per thread. Differential tests must show that replies, cursors and permissions match Node.

The cost: a deployment of only Claude bots has no memory guarantee at this scale.
