# E10 remainder, E1 and E8, 24 December 2026

Branch `rust/team2-e1-e8`, from `origin/codex/rust-backend-replay-baseline` at `dc9cd04d9`. macOS arm64 only. The cargo checks below ran on `81a993428`; the release binaries the differentials ran were built at `79ce25661`, and the commits after it change only tests and `verification/deviation-registry.md`. The commit that adds this report changes nothing else.

## What pinned Node has, and where it stands in Rust

| Pinned Node | Rust before | Now |
| --- | --- | --- |
| **E10** `server/brand.ts`: `GET /api/brand` reads `brand.json` or `OMB_BRAND_FILE` and says why it is not worn | fixed default answer | Ported (`omb_backend::brand`); the brand is never applied (no `whitelabel` entitlement), as on Node without one |
| **E10** `server/routes/workspace-banner.ts`, `server/workspace-banner.ts` | already ported (`protocol.rs`) with differential tests | Checked again: `desktop-readiness.test.mjs` banner tests pass; not rewritten |
| **E10** theme files: import with `assets`, export with `assets`, `GET`/`HEAD /api/theme-assets/<theme>/<file>` with its ETag, CSP and sandbox | import with files answered 422 | Ported |
| **E10** usage caps stopping a turn, traces, `engine-limits`, the bot's theme tool | none | **Gap** (turn flow), as before |
| **E1** cache administration, announcements | ported 22 December | Checked again: `admin-routes.test.mjs` 3 of 3; not rewritten. Rust still never downloads announcements (decision of 22 December) |
| **E1** `POST /api/diagnostics/launch` and the launch record `launch-timings.json` (`perf/launch-timings.ts`) | none | Ported (`omb_backend::launch_timings`): same checks of each part, same record, ring of 50, histograms per day, same file Node reads |
| **E1** `/api/diagnostics/storage`, `/storage/measure`, `/memory-pressure` | route logic only in a unit test | Mounted with Node's standalone answers (`{storage: null}`, 404 `{started: false, ...}`, `{turns: null, pressure: null}`) |
| **E1** `/api/diagnostics/bots` (process sampler, `perf/process-sampler.ts`, `bot-footprint.ts`) | none | Partial: answers Node's report before its first sample; Rust never samples (**Gap**) |
| **E1** `/api/diagnostics/performance` (`perf-report.ts`: Node's event loop stalls, whole-file saves, store reads, turn timings, process room) | none | **Gap**, not mounted |
| **E1** the launch record's server part (`perf/launch-probe.ts`: what this server spawned and fetched while the app started, its start and boot) | none | **Gap**: Rust adds no server part |
| **E8** `/api/tts/*`, `/api/images/*`, `/api/videos/*`, `/api/media/models`, `/api/internal/{images,videos,speech}/*`, meetings (`server/meetings/*`) | none | **Gap**, see below |
| **E8** a generated picture, video or voice kept, read back and reopened by the client | attachments ported and compared (`2026-12-22-history`) | Nothing new: outputs are attachments |

## Evidence

Comparisons with pinned Node `7e949472`:

- `brand-theme-assets.json` (from `verification/brand-theme-assets-oracle.mjs`) and `backend/rust/tests/brand_theme_assets.rs`, 2 tests: 16 `brand.json` cases give Node's notice word for word (missing, valid, each schema refusal, unknown keys, not an object); 21 theme-file requests (import of png, svg, woff2 and avif files, export with files, serving, a missing file, duplicate keeping the files, five import refusals, unpadded base64, delete) get Node's status, type, length and bytes.
- `launch-timings.json` (from `verification/launch-timings-oracle.mjs`) and `backend/rust/tests/launch_timings.rs`: 9 scenarios (page first, main first, hidden start, another launch id, a page from another load, a flush before the page, parts that are not parts, the same launch after a restart, a later launch) give Node's answers and Node's saved file byte for byte as JSON.
- `backend/rust/tests/differential/diagnostics.test.mjs`, release binary against pinned Node over seeded workspaces of format 2 and 3: 2 of 2 (`diagnostics-rerun.log`). Same answers for every diagnostics route and refusal, the same status for a read without owner proof, no answer holding the data folder, the home folder or the owner token, the same launch record on disk except Node's server part, which the test checks Node has and Rust has not; after Rust restarts the record is kept and the same launch is not counted twice. `/performance`: Node 200, Rust 404.
- `appearance-usage.test.mjs` (formats 2 and 3, now with a theme imported with a file served over HTTP with its headers and a 304, and `/api/brand` with a `brand.json`), `move-freeze.test.mjs` (24, walking the new write paths), `admin-routes.test.mjs` (3), shell reads (1) and the banner tests of `desktop-readiness.test.mjs`: all pass (`differential.log`). The first run of the diagnostics test failed only on Node's server part, which the test now names.

Checks:

| Check | Result | Log |
| --- | --- | --- |
| `cargo fmt --check` on `81a993428` | 0 | `fmt.log` |
| Clippy `--all-targets -D warnings`: no features, `data`, `contract-fixture`, all features, on `81a993428` | 0, 0, 0, 0 | `clippy-*.log` |
| `./test-without-node.sh` on `81a993428` | 689 passed, 0 failed, 15 ignored | `test-without-node.log` |
| `./test-without-node.sh --features data` on `81a993428` | 724 passed, 0 failed, 15 ignored | `test-without-node-data.log` |
| `cargo build --locked --release`, `--release --examples`, `--release --features contract-fixture` at `79ce25661`, then the differentials above | builds 0; differentials pass | `differential.log`, `diagnostics-rerun.log` |

`test-without-node.sh` leaves out the tests in `backend/rust/tests/needs-node.txt`.

## Gaps

| Item | Reason |
| --- | --- |
| `/api/diagnostics/performance` | Its text is Node's own runtime: event loop stalls and busy share, whole-file saves, runtime store reads, `ps` samples and turn timings. Rust has no event loop of that kind; what a Rust report should hold instead is the owner's decision. Turn timings also come from the turn flow. |
| Process sampler for `/api/diagnostics/bots` | Rust does not sample processes; it answers Node's report before a first sample. Which numbers a Rust sampler reports is part of the decision above. |
| The launch record's server part | Node counts the programs and requests it made itself while the app started; Rust's own start-up is different work, so its numbers could not be compared, and the record says only what the app's main process and page sent. |
| A launch waiting for its page when Rust stops | Node writes it on a clean exit; Rust writes it after 90 s or when the page arrives, and loses a launch the server stops on before either. |
| E8: voice (`/api/tts/*`), pictures and videos (`/api/images/*`, `/api/videos/*`, `/api/media/models`) | Every answer past input checks calls a provider account over the network (ElevenLabs, Fish, OpenAI, Gemini, xAI and others), apart from the macOS system voice. Porting only the refusals would advertise a feature Rust cannot finish, so the routes stay unmounted. |
| E8: generating pictures, videos and speech in a conversation (`/api/internal/*`), meetings (`server/meetings/*`) | They run inside a bot's turn through its tools, and a meeting bot joins Google Meet, Teams or Jitsi over the network. |
| A `brand.json` that is not JSON | Rust's notice carries serde_json's description of the fault where Node quotes V8's. |
| The bot's `add_theme_asset` | Turn flow. |
| Linux, Windows | Owner's decision of 24 December: macOS first. |
