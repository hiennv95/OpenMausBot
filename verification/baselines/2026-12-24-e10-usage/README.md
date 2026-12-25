# E10: appearance and usage, 24 December 2026

Branch `rust/team2-e10-usage`, from `origin/codex/rust-backend-replay-baseline` at `eb1e9467e`. macOS arm64 only. Every check below ran on commit `ee2a081a8`; the commit that adds this report changes nothing else.

## What pinned Node has, and where it stands in Rust

| Pinned Node | Rust before | Now |
| --- | --- | --- |
| `server/themes/routes.ts`, `store.ts`, `history.ts`: list, read, save, rename, delete, duplicate, export, import, worn theme, last 30 look changes with undo and redo, `theme` broadcast | `/api/themes/active` answered a fixed `{ id: null, theme: null }` | Ported (`omb_backend::themes`, `workspace/themes.rs`) |
| Theme files: `/api/theme-assets/*`, import with `assets`, `addAsset` | none | **Gap**, see below |
| `server/themes/tool.ts` (the bot's `app_settings` theme calls) | none | **Gap** |
| `brand.json`, `server/routes/workspace-banner.ts` | `/api/brand` fixed answer | **Gap**, not in this task's order |
| `server/routes/usage.ts`: `/api/usage`, `/api/usage.csv`, `/api/usage/insights` | none | Ported (`omb_backend::usage`, `workspace/usage.rs`) |
| `server/routes/usage.ts`: `/api/usage/traces*`, `/api/internal/tool-timing` | none | **Gap** |
| `server/routes/usage-caps.ts`, `server/usage-caps.ts`, `host/usage-cap-gate.ts` view: `/api/usage/caps` GET and PUT, `OMB_USAGE_CAP_*` | none | Ported, saved in `config.json` → `usageCaps` |
| Usage caps that stop a turn, cap notices (`cap-notices.json`) | none | **Gap** |
| `server/routes/bot-usage.ts`, `server/routes/engine-limits.ts` (`/api/internal/engine-limits`) | none | **Gap** |
| `server/plan-usage.ts` (provider plan windows) | none | **Gap** |
| `limit-holds.json`, `/api/limit-resets*` | `workspace/limit_resets.rs`, `compat.rs` | Already ported; not changed (baseline `2026-12-20-bot-api-limit` covers the Bot API limit) |
| `server/spend.ts`: licensed budget, spend alerts (`usage/alerts.json`) | none | **Gap** |

## What changed

- Themes: `<data dir>/themes/owner/` in Node's layout, so each backend opens the other's themes. A change to what is worn publishes a `theme` frame (with `skin` when given) to the desktop, as Node's `adminOnly` broadcast; a resumed stream replays it.
- Usage: the ledger `usage/<YYYY-MM>.jsonl` is read as Node reads it; groups, splits, CSV, insights in any IANA zone and the caps view with this UTC day's and month's use. Zone names are the ones Node's Intl gives (`src/usage/time-zone-names.json`, from `verification/time-zone-names-oracle.mjs`).
- `PUT /api/usage/caps` writes `usageCaps` into `config.json` and keeps every other key. A frozen server still takes it, as pinned Node does (its caps route sits ahead of the freeze); every other new write route is refused while frozen.
- Reads need `authorize_read`, changes `authorize_write`; a request holds the workspace lease.
- `/api/themes/active` leaves the fixed-answer list in `verification/deviation-registry.md`; two rows record the new routes.

## Evidence

Comparisons with pinned Node:

- `../2026-12-24-e10-themes/node.json` and `backend/rust/tests/themes.rs` (2 tests): 75 theme requests in order, their broadcasts and the stored files match with times masked; a fresh store reads them again; a workspace Node wrote is read and worn.
- `node.json` and `backend/rust/tests/usage.rs` (3 tests): 47 usage, CSV, insights and caps requests, with and without `OMB_USAGE_CAP_*`, and the saved caps match; caps are read back from `config.json`; all 598 zone names of the system tzdb get Node's name (`time-zones.json`). A mutant that counts each turn twice in the weekly hours fails the comparison.
- `backend/rust/tests/differential/appearance-usage.test.mjs`, release binary against pinned Node over seeded workspaces of format 2 and 3: 2 of 2. Same answers to theme and cap writes, same live `theme` frames, same frames on a stream resumed from the first cursor, same theme, usage, insights, CSV and caps reads; after Rust restarts its reads still equal Node's.
- `backend/rust/tests/differential/move-freeze.test.mjs`: 24 of 24. Its first run failed only on `PUT /api/usage/caps` (Node 200, Rust 409), which `010f438a4` fixed.
- `conversation-writes.test.mjs`, `the chat UI's shell reads answer like pinned Node on a seeded workspace`: 1 of 1.

Checks on `ee2a081a8`:

| Check | Result | Log |
| --- | --- | --- |
| `cargo fmt --check` | 0 | `fmt.log` |
| Clippy `--all-targets -D warnings`: no features, `data`, `contract-fixture`, all features | 0, 0, 0, 0 | `clippy-*.log` |
| `./test-without-node.sh` | 676 passed, 0 failed, 15 ignored | `test-without-node.log` |
| `./test-without-node.sh --features data` | 711 passed, 0 failed, 15 ignored | `test-without-node-data.log` |
| `cargo build --locked --release`, `--release --examples`, `--release --features contract-fixture --target-dir target/contract-fixture`, then the three differential files above | builds 0; differentials 26 of 26 and 1 of 1 | `differential.log` |

`test-without-node.sh` leaves out the tests in `backend/rust/tests/needs-node.txt`.

## Gaps

| Item | Reason |
| --- | --- |
| Usage caps stopping a turn, cap notices, spend alerts | They act inside the bot's turn flow (`assertTurn`, booking a row); this task does not change the turn flow. |
| Usage traces (`/api/usage/traces*`, tool timing) | The trace recorder is fed by running turns; turn flow. |
| `bot-usage.ts`, `engine-limits.ts` | Internal calls a bot makes during its turn with its capability; turn flow. |
| `plan-usage.ts` | Reads plan windows from real provider accounts over the network. |
| Live engine sign-in for unlabelled rows (`onPlan`) | Needs a real signed-in account; Rust counts such rows as billed. Rows that record their billing are exact. |
| Licensed budget (`budgets`), operator prices (`billing`) | Enterprise entitlements; without them Node also answers `null`, which Rust does. |
| Theme files and the bot's theme tool | Files come in through the bot's `add_theme_asset` (turn flow) or an import; an import carrying files answers 422 and saves nothing rather than dropping them. |
| `brand.json`, workspace banner | Not in this task's order; `/api/brand` stays a fixed answer. |
| Team Cloud people | Hosted only; on a workspace of its own the owner is the only person, as on Node. |
| Zod wording for a body with several problems | Only the wordings in the recorded answers are compared. |
| Linux, Windows | Owner's decision of 24 December: macOS first. |

## Đối chiếu lại ngày 26/12 (trên cloud Linux)

Đối chiếu bảng trên với code ở `467c992ea`:
- File theme (`/api/theme-assets/<theme>/<file>`) đã được phục vụ ở `src/workspace/themes.rs` từ `7e6875ecd`; nhập theme có file cũng đã có (`Themes::add_asset`). Dòng Gap tương ứng ở trên đã cũ.
- Banner của workspace (`GET`, `PUT`, `DELETE /api/workspace/banner`) đã có ở `src/protocol.rs` và `src/banner_check.rs`; `/api/brand` đọc `brand.json` qua `omb_backend::brand`. Dòng Gap "`brand.json`, workspace banner" ở trên đã cũ.
- Còn Gap, không làm được nếu không có lượt chạy của bot hoặc mạng thật: giới hạn dùng dừng lượt chạy và thông báo, cảnh báo chi tiêu, trace sử dụng và thời gian công cụ, `bot-usage.ts` và `engine-limits.ts`, `plan-usage.ts`, công cụ theme của bot, `onPlan` cho hàng không ghi cách tính tiền.

