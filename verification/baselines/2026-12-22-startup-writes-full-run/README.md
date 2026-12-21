# Full differential run after the startup refresh ports, 22 December 2026

| Log | Result |
| --- | --- |
| [full-before.log](full-before.log) | 347 tests, 308 pass, 14 fail. Eight corpus tests failed because Rust now saves startup model lists their read-only check did not allow; the Claude dispatch check failed because Rust started the configured `claude` to read its version for an instance with no saved list |
| [full-after.log](full-after.log) | Binary SHA-256 `b916d45bc70a1b8f9931cfddb48dffd3d84376396ab84d06e2e2f2e61fb5b1d5`: 347 tests, 316 pass, 6 fail, 23 skipped, 2 todo. Five failures are known gaps (paired, startup, workspace, the standalone typed-code session, the full Claude startup replay at 5 Rust frames against 9). The sixth, the threads corpus, failed because pinned Node exited before serving |
| [threads-rerun.log](threads-rerun.log) | The threads corpus alone passes twice |
| [startup-file.log](startup-file.log) | 45 tests, 44 pass |
| [unit.log](unit.log) | Rust tests, 615 passed |

Changes: the corpus check accepts a startup model list only where pinned Node saved the same file. Rust never starts a found Claude CLI for an instance with no saved list; with no CLI found it saves the bundled list as unconfirmed, as Node does.
