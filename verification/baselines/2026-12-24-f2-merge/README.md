# Workspace backup and restore merged with community packages and Data, 24 December 2026

Tested code: `690ecce64` (F2 with the workspace hold, backup jobs and uploads in parts; base `3274abf54`). macOS arm64 only.

| Check | Result |
| --- | --- |
| Clippy with default, all and no features, warnings as errors; oxlint on the differential tests | clean |
| Rust tests without Node | 751 passed, 0 failed |
| Rust tests with Node | 860 passed, 0 failed |
| Against pinned Node, 989 tests: workspace-backup-routes, community-packages, agents-tools, steer-gaps, move-*, cloud-send-*, bot-move-*, bot-link*, handoff-run*, runtime-*, coordinat*, desktop-readiness, conversation-writes, mobile-standalone-baseline | 979 passed, 5 failed, 2 todo, 3 skipped |
| Fuzz `restore_input`, 60 s | clean |

- Two of the five are `paired` and the test that contains it: Rust does not advertise `botLink`, `botMove` and `move` yet.
- The other three (`cloud-send chats, one owner` and `only the owner moves files in`, formats 2 and 3) expected Rust to leave
  `cache-control` and `x-content-type-options` out of the bot-link guard's refusal. Rust sends them since `1468ece9`, as Node does.
  The commit that adds this file removes that exception, so both tests now ask for equal headers: with `cloud-send-gate`, 45 of 45.
  No backend code changed after `690ecce64`.
- Not run: the differential tests outside the groups above, `cargo deny`, Linux, Windows, the desktop app itself.
