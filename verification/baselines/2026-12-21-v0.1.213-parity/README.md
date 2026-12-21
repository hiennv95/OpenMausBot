# v0.1.213 parity, phone timeline and artifact record

macOS 27.2.1 arm64, rustc and cargo 1.99.1, Node v26.13.0. Isolated fixtures and fake engines only. No user data, running app, provider account or phone was used.

## S01-D · Reference and artifacts

| Item | Value |
| --- | --- |
| Upstream commit (v0.1.213) | `7e949472abb5b3d55549423665845e325070de2a` |
| Upstream tree | `004bfd646aa7339c0e9b8b7f2262b62ce4c8b2b0` |
| Pinned `pnpm-lock.yaml` SHA-256 | `03d2d5050ec5e54881cfec519186bd52cd1b1b0dd00093cb660d710156c25e0a` |
| Pinned `package.json` SHA-256 | `9d1cfef7f3b4e026072f28961bcf90dcd7d8c89a4c5d851be781c1d561617ec9` |
| `backend/rust/Cargo.lock` SHA-256 | `9ba152ab5b4e247bcf50d7bee5daf869482ee1d500990cba8d7f4b332ebbd4ab` |
| Inventory, 55 groups, SHA-256 | `2d8cc2ed500a66123165bb66c41400cf13feb12ee15e8a35dd599332a13c56a8` |
| Default release binary of `f42b57e8` | `8cfc8e4a98199648a06bfdaca9cd9d619833feacad122d5c5b844bbec86b68b8` |
| Contract fixture binary of `f42b57e8` | `02294964fed0d33ba927c31c2ba29910a1572bb38ba4f3ccac69ca36eea6f2b7` |

The predecessor `openmausbot` 0.1.204 was not downloaded or checked. Its expected archive digest is in `docs/verification/human-assisted-checks.md`.

## S01-C · A phone's turn on three topologies

[phone-green.log](phone-green.log) holds one local run through the encrypted reference client. Each topology delivered text before the turn ended and saved the same rows after Stop. Milliseconds after the send, from a single sample, so not a benchmark:

| Topology | First text | Stop answered | Turn ended | Saved |
| --- | --- | --- | --- | --- |
| T1 Node and Node Companion | 727 | 740 | 768 | 795 |
| T2 Rust and Node Companion | 937 | 1101 | 1101 | 1103 |
| T3 Rust and Rust Companion | 987 | 1144 | 1144 | 1145 |

T1 sends extra `bot`, `config`, token usage and `notify` frames that Rust does not. The log lists the frames; the test compares the order of the phone's milestones and the saved rows.

Before the fix T2 refused the send with 403: [phone-red.log](phone-red.log). A forged token is still refused on send, Stop, approval and queue cancel. No published app or physical phone was used, so P2 and the C1 acceptance stay open.

## Checks

| Log | Result |
| --- | --- |
| [unit.log](unit.log) | Rust, all features, with the credential fix: 609 passed, 0 failed, 12 ignored |
| [clippy.log](clippy.log) | Clean, with `clippy::nonminimal_bool` allowed for existing code |
| [startup-h.log](startup-h.log) | Startup and standalone suites on an earlier build, with the known failures below |
| [inventory-omission.log](inventory-omission.log) | Renaming one upstream module in the inventory fails two tests |
| [engine-env-red.log](engine-env-red.log) | Without the fix an engine inherits `OMB_MCP_SIGN_IN_KEY` and `OMB_HINDSIGHT_API_KEY` |
| `mutant-*.log` | Each deliberate defect fails its test |
| [differential.log](differential.log) | Full comparison with pinned Node on `f42b57e8`: 326 tests, 291 passed, 7 failed, 23 skipped, 5 expected failures |
| [rerun-with-credential-fix.log](rerun-with-credential-fix.log) | Startup, phone and archive tests on the build with the credential fix: 32 passed, 1 failed |

The 7 failures:

- Four belong to the standalone session gate: `paired` (missing `botLink`, `botMove`, `move`), `workspace` (cursor 0 against 9), `startup` (no frames against 9) and their parent test. They stay red until Rust has those features.
- `the default backend replays the Claude startup catalog refresh like pinned Node` stays red. Rust publishes one config frame and Node nine, because the other engines' refreshes are not ported.
- `desktop archives and restores…` and `standalone image config … defaults` failed on the Node side: pinned Node answered 403 before the comparison reached Rust, and pinned Node missed its readiness deadline. A Rust build was running on the same machine. The archive test then passed 9 of 9 reruns and the image test 1 of 1. The cause of the Node answers was not proven.

The 5 expected failures: deleting a bot leaves files that pinned Node recreates (2), and Rust does not read the engine while an approval card is open (3).

The full comparison was not repeated on the build with the credential fix, whose binaries are `31734034ef0a15087c70534cbd8b3e136b0d2fbe6453265fc2f0812ccce3b3c9` (default) and `128a0b38f1db348ce157926c326d7f332a94e855b9be64324bd87c8a0dd0a590` (contract fixture).
