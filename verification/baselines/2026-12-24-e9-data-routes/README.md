# The Data tab's routes, 24 December 2026

Task E9, part 2, branch `rust/team2-e9-data`, on top of part 1 (`../2026-12-24-e9-data-load/`). macOS arm64 only, behind the Cargo feature `data`, which the default build does not have.

**No running backend serves these routes yet.** `main.rs` does not mount them (see "Wiring").

## What changed

- `omb_backend::data::routes::router` answers under `/api/bots/{id}/data`: the sheet with its tables, `page`, `run`, `cancel`, `cards/{id}` (PATCH, DELETE), `tables/{name}/stats` and `tables/{name}/histogram`.
- `run` makes and edits table cards as Node's `showCard` does: a new run of a card ends the older one, a live edit keeps the shown result until the new one is ready, and a failed or cancelled run leaves no result table behind. The sheet keeps 200 cards; the oldest unpinned one makes room.
- The person and the bot each have a connection to the bot's database, as on Node, so the tab answers while the bot runs a long statement. Both share one sheet in memory.
- A statement ends when its request is closed, its card is cancelled or deleted, or after 60 seconds. The 60 seconds no longer include the time a call waits for its turn.
- Each saved change of the sheet is handed to `DataService::with_broadcast` as `{ kind: "data", botId, sheet }`.
- A person's SQL is held to the bot's folders like the bot's own (the owner's decision recorded in part 1).

## Different from Node on purpose

| | Node | Rust |
| --- | --- | --- |
| `run` with a chart, or on a chart card; a chart card's picture; `export` | done | 503 `engine_unavailable`, nothing run, written or changed |
| Files a person's SQL may open | any file the server can read | only files inside the bot's folders, else 422 `source_unsupported` |
| Column statistics | kept in memory until the data changes | computed on each request |

## Evidence

- `node.json`: pinned Node `7e949472`'s status, headers, body and number of sheet broadcasts for 89 requests in order, then its stored sheet and result tables. Made by `node verification/with-upstream.mjs node --experimental-strip-types verification/data-routes-oracle.mjs`.
- `backend/rust/tests/data_routes.rs`, 10 tests:
  - the 89 requests get Node's answers, refusal wording included. Times and the random part of an edited card's result table are masked;
  - reading the sheet writes nothing; an unknown bot is 404 and gets no folder;
  - a file outside the bot's folders is refused;
  - charts, pictures and exports are refused and change nothing;
  - a newer live edit and a closed request end the older statement, the card keeps its last good result and no result table is left;
  - cancelling and deleting end a card's run;
  - a page is answered while the bot runs a long statement;
  - a call that gives up while it waits does not interrupt the statement that is running;
  - cards survive a restart, and a card cut off while running is failed;
  - the oldest unpinned card makes room for the 201st.
- Checks: `cargo fmt --check`; Clippy with no features, `data` and all features, warnings as errors; oxlint on `verification` and `backend/rust/tests`, warnings as errors; `./test-without-node.sh --features data`: 639 passed, 1 failed, 15 ignored. The failure was `write_routes`: the two Data paths were missing from `tests/fixtures/write-routes.txt`. With them added (no code changed) that test passes; the full run was not repeated. That script leaves out the tests named in `backend/rust/tests/needs-node.txt`; they were not run on this branch.
- `move-freeze.test.mjs` against pinned Node, with the Data paths in its list: 24 of 24. A frozen server refuses changes there as Node does. The Data routes themselves were not mounted in that run.

## Gaps

- Not ported: chart cards (`chart-compiler.ts`, `vega-lite-validator.ts`), pictures (`render.ts`), `export`, the bot's `data_show` and `data_export`, page SQL from a bot's own page (`page-query.ts`), closing idle databases (`instance-budget.ts`).
- Deleting a bot does not close its open database or forget its sheet.
- Not run: the app's Data tab against this backend, Linux and Windows.

## Wiring, for the owner of `main.rs`

- **Security:** the router checks no session. Mount it behind the workspace's gate. On Node a member reaches only `GET /data`, `POST /data/page` and a card's picture; everything else here is an admin's (`server/request-auth.ts`).
- Give the router and the Data MCP the same `DataService`, or they will not see the same cards, and DuckDB will not open the file twice.
- `with_broadcast` runs while the sheet is locked: it must only queue the frame, never call back into the service.

## Rows for `verification/deviation-registry.md`, to add at merge

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| Data tab: charts, pictures and exports | Gap | | `charts_pictures_and_exports_are_refused_and_change_nothing` | 503, nothing changed. | |
| A person's SQL opens only files in the bot's folders | Deliberate | milind-soni/OpenMausBot#9726 | `a_persons_sql_reads_no_file_outside_the_bots_folders` | Node reads any file the server can. | |
