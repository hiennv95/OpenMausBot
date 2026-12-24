# Loading local files into the Data workspace, 24 December 2026

Task E9, part 1, branch `rust/team2-e9-data`, from `396246458`. macOS arm64 only. Everything here is behind the Cargo feature `data`, which the default build does not have.

**No running backend loads files yet.** The code and its tests are here; `main.rs` does not turn it on (see "Wiring").

## What changed

- `data_load` reads csv, tsv, txt, json, jsonl, ndjson and parquet: one file, a folder or a glob, compressed (`.gz`, `.zst`, `.bz2`) or not, with Node's options, table names, warnings and `replace: false` numbering.
- A loaded table is recorded under `sources` in the bot's `sheet.json`, as on Node, and is there after a restart.
- `DataService::with_load_scope` gives the tools the conversation's folders. Without it `data_load` keeps its earlier answer, `engine_unavailable`, and `data_sql` opens no file.
- `data_sql` opens files only inside those folders. The bot's database is opened with DuckDB's `allowed_directories` set to them and `enable_external_access` off; DuckDB 1.5.6 resolves links before it checks a path and does not let either be changed back while the database is open. When a call comes with other folders the database is reopened.
- A call that is still waiting for the bot's database no longer interrupts the statement another call is running.

## Different from Node on purpose

| | Node | Rust |
| --- | --- | --- |
| Which files `data_load` reads | any file the server can read | only files inside the conversation's folders, links resolved; each file a folder or glob matches is checked before any is read |
| Which files `data_sql` opens (`read_csv`, `read_text`, a quoted path, a view) | any file the server can read | only files inside the conversation's folders, else `source_unsupported` |
| Temporary tables | kept while the server runs | gone when the bot's next call comes from a conversation with other folders |
| Excel, SQLite, URL, Google Sheets, Postgres, MySQL | loaded | refused with `source_unsupported`, nothing fetched or written |
| A folder with more than 20,000 entries | loaded | refused with `invalid_input` |

## Evidence

- `node.json`: pinned Node `7e949472`'s answers to 20 calls (13 load, 7 are refused), the rows of each table and the recorded sources. Made by `node verification/with-upstream.mjs node --experimental-strip-types verification/data-load-oracle.mjs`. Paths of the machine are masked.
- `backend/rust/tests/data_load.rs`, 8 tests:
  - the 20 calls give Node's answers, rows and sources. Times, the machine's folder, the order of sample values, DuckDB's distinct estimate over paths and the statement quoted by a DuckDB error are masked;
  - 21 sources outside the conversation (absolute, `..`, links to files and folders, dangling links, globs, `~`, URLs, a database address), each with two values of `kind`, are refused, and no table or sheet is written;
  - a file whose name has glob characters loads only itself;
  - a table and its source survive a restart, and loading it again replaces both;
  - without folders the tool stays refused;
  - 16 ways to name a file outside, each read directly, into a new table and inside a subquery, are refused; `SET`, `RESET` and `ATTACH` are refused; a file inside is read;
  - with another conversation's folders the same bot reads those and no longer the first ones, also not through a view it made earlier, and keeps its loaded table;
  - a sort larger than DuckDB's memory limit still finishes, using the bot's temporary folder.
- `backend/rust/tests/data_mcp.rs`: Node's recorded answers still match, except `denied-external`. Node looks for that file and reports none; Rust refuses the path. The recording is unchanged and the test names the exception.
- Checks: `cargo fmt --check`; Clippy with no features, `data` and all features, warnings as errors; oxlint on `verification`; `./test-without-node.sh --features data`: 629 passed, 0 failed, 15 ignored. That script leaves out the tests named in `backend/rust/tests/needs-node.txt`; they were not run on this branch.

## Gaps

- A file swapped for a link between DuckDB's check and its open is not caught (milind-soni/OpenMausBot#9726).
- Not ported: the sources refused above; `data_show` (charts, saved cards); `data_export`; the HTTP routes under `/api/bots/{id}/data` (pages, run, cancel, cards, statistics, histogram, export).
- Not run: Linux and Windows; a real engine calling the tool; the default and contract-fixture release binaries against Node, since nothing here is in the default build.

## Wiring, for the owner of `main.rs`

- Call `DataService::with_load_scope` with a function from bot id to `LoadScope { cwd, roots }`.
- The Data MCP call carries a bot id but not the conversation's working folder. The turn has to pass it, or a conversation in a project folder would get the wrong `cwd`.

## Decisions

- The owner asked on 24 December 2026 to go on coordinating the next tasks; E9 was taken as the next one.
- Confirmed by the owner on 24 December 2026: `data_load` and `data_sql` read only files in the conversation's folders, stricter than Node. The alternative was Node's behaviour, any file the server can read.

## Rows for `verification/deviation-registry.md`, to add at merge

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| `data_load` reads only the conversation's folders | Deliberate | milind-soni/OpenMausBot#9726 | `sources_outside_the_conversation_are_refused_and_write_nothing` | Node reads any file the server can. | |
| `data_sql` opens only files in the conversation's folders | Deliberate | milind-soni/OpenMausBot#9726 | `statements_read_files_only_inside_the_conversation`, `another_conversation_of_the_bot_reads_its_own_folders` | Node reads any file the server can. Temporary tables end when the folders change. | |
| `data_load`: Excel, SQLite, URL, Google Sheets, Postgres, MySQL | Gap | | `sources_outside_the_conversation_are_refused_and_write_nothing` (URLs and a database address) | Refused, nothing written. | |
