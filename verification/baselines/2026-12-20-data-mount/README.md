# Data MCP mount (opt-in `data` feature)

Base: `codex/rust-backend-replay-baseline` at 65aac597. Branch: `rust/data-mcp-mount`. Run on Linux x86_64 (cloud), Rust 1.97, `CARGO_BUILD_JOBS=4`. No Node was run here: the reference is the recorded pinned Node fixture `verification/baselines/2026-12-19-data-read/node.json` (from `verification/data-read-oracle.mjs`).

## What changed

- `backend/rust/Cargo.toml`: optional `duckdb = "=1.10506.1"` (bundled DuckDB 1.5.6, `json` and `parquet`), behind the new `data` feature. Default features are unchanged, so the default release builds no DuckDB and its Data route still answers 503.
- `src/data.rs`, `src/data/{sql,sheet,engine,tools}.rs`: the SQL judge (`singleStatement`, `classifySql`, `gateSql`, `queryRelation`, `tableIdentifierParts`), the sheet's result counter, the per-bot DuckDB (Node's instance settings, `omb_results`), `data_describe`, `data_sql`, the argument check against the advertised schema, and the error shapes.
- `src/harness_mcp/routes.rs`: `POST /api/internal/data/mcp` runs `tools/call` through the Data service when the backend has one (`Harness::with_data`); `main.rs` gives it one under the workspace lease's directory in a `data` build.
- `src/harness_mcp/proxy.rs`, `stdio.rs`, `main.rs`: `omb-backend mcp data`, the port of Node's `harness-mcp-proxy`/`harness-mcp-request` for Data.
- `src/workspace/claude_dispatch/prepare.rs`: a `data` build mounts `data` on every Claude turn unless the bot's `toolsOff` has `data`, with the turn's Data capability; the prompt then chooses Node's guide or pointer per conversation (`dataPrompts`). Claude dispatch itself stays opt-in (`OMB_CLAUDE_DISPATCH=1`).

## Evidence

- `red.log`: `tests/data_mcp.rs` against the unchanged route: HTTP 503 where Node answers 200.
- `green.log`, `green-repeat.log`: both tests pass; 20 consecutive runs pass. All five Node cases compare serialized (key order included) after normalizing `elapsedMs` and the order of `sample` values. DuckDB leaves `list(DISTINCT …)` order unspecified; the same statement returned either order across runs here, so this is engine nondeterminism, not a port difference.
- `mutants.log`: eight behaviour mutants. Caught: write gate letting DELETE through, results kept outside `omb_results`, null percentage rounded to whole numbers, one database for every bot, result names skipping a number, a result returned after the turn ended, revocation never interrupting DuckDB. Survived: removing the router's own turn check, because the Data service checks the turn again (defence in depth).
- Unit tests: `data::*` (judge, sheet, schema check, names), `harness_mcp::proxy` (initialize, tools/list, a forwarded `data_sql`, revoked turn, misconfigured URL, invalid frames, against a live loopback router), `prepare::a_desktop_turn_mounts_data_beside_phone_like_pinned_node` (servers `agents`, `data`, `phone` as in `2026-12-14-pinned/claude-invocation.json`; `toolsOff: ["data"]` unmounts it).
- `cargo clippy --features data --all-targets`: no new warnings beyond one pre-existing one in `registry/write/bot_lifecycle.rs`.
- Full `cargo test --features data --no-fail-fast` here: every test touching this change passes; the remaining failures need `node verification/with-upstream.mjs` (pnpm install of the pinned lockfile is blocked from this network), the container's `ps`, or the system SQLite version, and are untouched by this branch.

## Still needs the Mac

- `node verification/with-upstream.mjs node verification/data-read-oracle.mjs` re-run, and the manual example `data_read_gap` (its 503 assertion is now expected to pass only on a `data` build with `Harness::with_data`).
- `verification/engine-invocation.mjs` against a `--features data` release binary with the fake Claude CLI: Data mounted, the stdio proxy reached, argv and system prompt parity.
- A release build size and build time for the `data` feature, and the packaging decision (bundled versus Node's staged `libduckdb`).
- macOS paths of `memory_limit` (derived from DuckDB's own 80 % default here) and Seatbelt (#9726) around `data_sql` file reads.
