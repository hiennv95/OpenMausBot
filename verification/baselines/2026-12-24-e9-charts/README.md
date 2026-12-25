# Charts, `data_show`, exports and closing databases, 24 December 2026

Task E9, part 3, branch `rust/team2-e9-part3`, from `2c6893947`. macOS arm64 only. Everything here is behind the Cargo feature `data`, which the default build does not have.

Code commits: `02d47f45d`, and `aa772144c`, which fixes two Clippy findings with the `data` feature. This README changes no code.

**No running backend serves any of this yet.** `main.rs` does not mount it (see "Wiring").

## What changed

- `data::chart::compile_chart` is pinned Node's `chart-compiler.ts`: bar, line, area, scatter, histogram, pie and heatmap, with top-N, bins, time buckets, M4 and reservoir sampling, the same SQL and the same Vega-Lite spec.
- `data_show` (the bot) and `POST /data/run` (the person) make and edit table and chart cards as Node's `showCard` does: a chart spec kept on the card is reused, the bot's edit of a shown card is live, too many marks is `output_too_large`, and a failed or replaced run leaves no result table.
- `data_export` and `POST /data/export` write csv and parquet of a card, a table or a SELECT. The destination is checked as Node checks it: inside an export folder, links resolved, `..` folded, a taken name gets `-2`, a folder gets `<stem>.<ext>`. DuckDB writes into the bot's own temporary folder and the backend moves the file, so the database still reads nothing outside the conversation's folders.
- A database no statement used for ten minutes is closed (`DataService::close_idle`, `spawn_idle_closer`). On a small box the number of open databases is limited as on Node: the least recently used idle one is closed, and with none idle an opening waits up to 60 seconds and then answers `engine_unavailable`.
- `DataService::delete_bot` ends the bot's runs, closes its database and removes `data.duckdb`, its WAL, its temporary folder and `sheet.json`.

## Different from Node, on purpose or not yet ported

| | Node | Rust |
| --- | --- | --- |
| A chart from a raw Vega-Lite spec (`vegaLite`) | validated and shown | `engine_unavailable`, nothing run or changed |
| A chart card's picture (`GET /cards/{id}/image`, png and svg export) | drawn | `engine_unavailable`, nothing drawn or written |
| xlsx export | written | `engine_unavailable`, nothing written |
| Where DuckDB writes an export | the destination | the bot's temporary folder, then moved |
| A bot's `data_show` posts the card into the chat (`onShow`) | yes | not wired; the tool result is the same |

## Evidence

- `node.json`: pinned Node `7e949472`'s answers, made by `node verification/with-upstream.mjs node --experimental-strip-types verification/data-charts-oracle.mjs`:
  - `compileChart` for 53 specs over 9 columns, 20 of them refused;
  - 45 bot calls of `data_show`, `data_describe` and `data_export` on a real database, with each exported file's contents and the number of sheet broadcasts;
  - 14 Data tab requests (chart runs, live chart edits, exports, a table card's picture);
  - the result tables left, the files in the export folders, and what is left in the bot's folder after `deleteBot` and the sheet's `delete`.
- `backend/rust/tests/data_charts.rs`, 6 tests:
  - the 53 compiled charts give Node's SQL, Vega-Lite and reduction, or Node's refusal;
  - the 45 calls and 14 requests give Node's answers, files and broadcasts; the result tables, the exported files and the bot's folder after `delete_bot` match. Times, elapsed milliseconds, the random part of an edited card's result table and the temporary folder are masked;
  - raw Vega-Lite, pictures and xlsx are refused and change neither the sheet nor any folder;
  - an export through a link to a folder outside is refused and writes nothing;
  - an idle database is closed, its WAL written into the file, and opens again with its table;
  - with one slot, a second bot closes the first bot's idle database, and waits and then refuses while the first runs a statement.
- `backend/rust/tests/data_routes.rs`: the test of refused charts and exports became `raw_vega_lite_and_exports_without_folders_are_refused_and_change_nothing`. Node's 89 recorded requests still match.
- The three Node recordings were made again on this branch. `data-charts` and `data-routes` came out the same; `data-load` differed only in elapsed milliseconds and the order of sample values, which its test masks.

## Checks on `aa772144c` and the merged `c6014d354`

All passed; see `checks.txt` for each command. On `aa772144c`, `./test-without-node.sh`: 663 passed, 0 failed, 15 ignored; with `--features data`: 698 passed. On `c6014d354`, after merging the base at `85017b949`: 671 and 706 passed, 0 failed, 15 ignored each.

## Gaps

- **Excel (`data_load` of xlsx, xlsx export).** Node loads DuckDB's `excel` extension, downloaded at first use. A database locked to the conversation's folders refuses to load an extension (DuckDB 1.5.6: "Loading external extensions is disabled through configuration"). Loaded before the lock it works, and `read_xlsx` and `COPY … (FORMAT xlsx)` then keep to the allowed folders (tried with pinned Node's DuckDB). Doing that means the Rust backend downloads and loads native code at runtime, and its tests need the network: the owner's decision.
- **SQLite.** DuckDB's `sqlite` extension does not keep to the allowed folders: with the database locked, `sqlite_scan` and `ATTACH … (TYPE sqlite)` read a file outside them (tried with pinned Node's DuckDB). It cannot be used. Reading through `rusqlite`, which is in `Cargo.lock`, would type columns differently from Node's `sqlite_scanner`: the owner's decision.
- **URL.** Node fetches any http(s), s3, gs, az, r2 or hf address with the `httpfs` or `azure` extension. The same extension problem as Excel, and letting the bot make the server fetch any address is the owner's decision. Still refused with `source_unsupported`, nothing fetched.
- **Google Sheets.** A URL load of the sheet's public CSV export: the URL gap, and a real shared sheet to test with.
- **Postgres and MySQL.** The `postgres` and `mysql` extensions (the extension problem) and a real server and account to test with.
- **Raw Vega-Lite charts and chart pictures.** Node validates with Vega-Lite's JSON schema and draws with Vega and resvg; no crate for them is in `Cargo.lock`.
- Not ported, outside this task's list: page SQL from a bot's own page (`page-query.ts`).
- A file swapped for a link between the export's check and its move is not caught (milind-soni/OpenMausBot#9726).
- Not run: Linux and Windows; the app's Data tab and a real engine against this backend.

## Wiring, for the owner of `main.rs`

- `DataService::with_export_roots`: on Node the person's `~/Downloads` when it exists, the bot's working folder, and its workspace folder (`dataExportRoots` in `server/index.ts`). Without it every export answers `invalid_input`, "There is no folder to export into on this computer."
- Call `DataService::spawn_idle_closer` once on the runtime.
- Call `DataService::delete_bot` when a bot is deleted.
- To post a bot's shown card into the chat as Node's `onShow` does, the turn needs the card from the `data_show` result.
- Security, as in part 2: the Data routes check no session and must sit behind the workspace's gate; on Node a member reaches only `GET /data`, `POST /data/page` and a card's picture.

## Decisions

- Recorded on 24 December 2026 (part 1): `data_load`, `data_sql` and a person's SQL read only files in the conversation's or the bot's folders. Exports keep to that: DuckDB writes only into the bot's temporary folder.

## Rows for `verification/deviation-registry.md`, to add at merge

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| Data: raw Vega-Lite charts and chart pictures | Gap | | `raw_specs_pictures_and_xlsx_are_refused_and_change_nothing` | No Vega in Rust. Refused, nothing changed. | |
| Data: xlsx load and export | Gap | | `raw_specs_pictures_and_xlsx_are_refused_and_change_nothing`, `sources_outside_the_conversation_are_refused_and_write_nothing` | Needs DuckDB's excel extension loaded before the lock. | |
| Data: SQLite, URL, Google Sheets, Postgres, MySQL loads | Gap | milind-soni/OpenMausBot#9726 | `sources_outside_the_conversation_are_refused_and_write_nothing` | The sqlite extension ignores the allowed folders; the rest need extensions, the network or accounts. | |
| Data: exports staged in the bot's temporary folder | Deliberate | milind-soni/OpenMausBot#9726 | `an_export_never_writes_outside_its_folders_even_through_a_link` | Node's DuckDB writes the destination itself. | |

## Đối chiếu lại ngày 26/12 (trên cloud Linux)

Phần còn mở của E9 ở `467c992ea`, không phần nào viết được mà không vượt giới hạn hiện tại:
- `data_load` theo thư mục hội thoại và tin báo `data` trực tiếp chạy trong lượt chạy của bot, cần dispatch (đang tắt tới khi #9726 xong).
- Ảnh chart cần một bộ vẽ ảnh; Rust chưa có crate nào làm việc này và giới hạn hiện tại không cho thêm crate. Chart viết tay chạy trong lượt chạy của bot.
- Bản build mặc định chưa có trang Data vì tính năng `data` (DuckDB) đang tắt mặc định. Bật nó trong bản mặc định là quyết định về build và phát hành, của chủ dự án.
- Excel, SQLite và URL vẫn bị chặn theo quyết định ngày 24/12.

