# E5, the rest: package import sources, full export, `/api/teams/import`, GitHub links (2026-12-25)

Branch `rust/team2-e5-rest`, from `25a0a6be9` (E7 on codex). Pinned Node: `7e949472`.
No new crate, no new Cargo feature, no route line in `main.rs` or `workspace.rs` (the routes are mounted in
`workspace/share.rs`). No test reaches GitHub: links are served by a stand-in on `127.0.0.1`.

## What was missing against pinned Node, and what happened to it

| Node area | Rust before | Now |
| --- | --- | --- |
| Import source checks (`importSource`: `path`, `files`, `url`, paired devices) | partial | ported, in Node's words |
| Version 2 and 3 package JSON, preview and install | refused | ported |
| Unknown fields in a package | refused 400 | dropped as Node drops them |
| `DELETE /api/share/{id}` | absent | ported; removes the folder without following a symlink |
| Full export of any bot and any department (skills, routines paused, rooms) | personal bot only | ported |
| `POST /api/teams/import` (packages, team files, visibility, project mode, backups) | absent | ported; backup restore and a project working folder are 501 |
| Import from a GitHub link (`share-github.ts`) | 501 | ported with Node's limits |
| Team library, public publishing | absent | not ported (owner decision) |

## Owner answers (2026-12-25)

1. Stand-ins only as `http://127.0.0.1:<port>`; any other value is ignored and the real address is used.
   `OMB_TEST_GITHUB_RAW` is compiled only with `contract-fixture`; `standalone-dependencies.test.mjs` checks that the
   default release build does not compile the code that reads it.
2. Email, Netlify, Data and Composio: see the E7 README; E5 touches none of them.
3. E5:
   - Unknown fields are ignored as Node ignores them: not stored, not returned. `task-writes.test.mjs` changed only where
     it pinned 400 for package import, and now sends the same package to Node and Rust: both install it (201) with the
     configured model, and the injected `modelSelection` appears nowhere.
   - GitHub links: only `https://github.com` and `raw.githubusercontent.com`, no redirect, no token, a timeout and a size
     cap. Private repositories through the GitHub connection are a Gap.
   - Order: full export first, then `/api/teams/import`.
   - A bot installed from a package always keeps `ask` (`share::template::tests::a_bot_from_a_package_keeps_ask_permission`).

Merging: `cloud_send`, `move_mcp.rs`, `workspace_backup` and `workspace/history` are not modified.

## Network and hosts

One new client, `workspace/share/github_link/exchange.rs` (tcp, tls, http to `raw.githubusercontent.com:443`), and one
new host, in `github_link/address.rs`, are declared with their reason in `verification/standalone-dependencies.test.mjs`.
The client verifies against `webpki-roots`, sends no token and no cookie, follows no redirect, and bounds time and size.

The guard still fails on `phone_push/relay.rs` and `phone_push.rs` (`accounts.openmausbot.com`), as on E7: those files
came from codex and belong to another session.

## Results

Release and `contract-fixture` builds of this branch's working tree (`OMB_RUST_BIN`; `OMB_RUST_FIXTURE_BIN` and
`OMB_RUST_CONTRACT_BIN` for the fixture build).

| Check | State |
| --- | --- |
| `cargo fmt --check` | pass |
| Clippy `--all-features --all-targets -D warnings` | pass |
| default `cargo check` | pass |
| E5 module unit tests (bin `workspace::share` 83, `botmrr` 50, `teams_import` 6) | pass |
| `test-without-node.sh --features data` | pass, once, before the last `teams_import` change and the test edits (`without-node-data.log`) |
| release build, `contract-fixture` build | pass |
| `community-packages-rest.test.mjs` | 6 pass |
| `community-packages.test.mjs` | 3 pass |
| `move-freeze.test.mjs` | 24 pass |
| `github-link-import.test.mjs` | **1 pass, 1 fail**: every refusal, the dot segment and the previews match Node; the install from a link whose manifest has no `id` answers 422 "This template uses features the Rust backend cannot install yet" where Node installs (201). Not yet found which part of that department Rust refuses. |
| `task-writes.test.mjs` | **57 pass, 4 fail, 17 skipped**: the format 2 failures recorded before E5, and "a personal BotMRR package runs in Rust…", which now passes the unknown-field step and then fails with `ECONNREFUSED` while a Rust fixture starts; not yet investigated. |
| `standalone-dependencies.test.mjs` | only the `phone_push` rows fail (not E5); the E5 rows and the release-build check pass |

The two failing differentials are not loosened. E5 is pushed at the owner's request (2026-12-25) with them open.

Fixes made while running: Clippy (large `Err` boxed, type aliases), a test that would have reached github.com (removed;
`github-link-import.test.mjs` covers links), an export assertion that Node itself does not meet (`team.leader` and a
department skill; the whole package is still compared with Node), an empty `/api/teams/import` body read as `{}` as
Node's `readBody` does, and the first checks of Node's `parseTeamManifest` in Node's words.

An earlier `task-writes` run used a stale `target/contract-fixture/release/omb-backend` from before E5; the run above
sets `OMB_RUST_CONTRACT_BIN` to this branch's fixture build.

Left to the final full pass: the default, `data` and `contract-fixture` Clippy configs, default `test-without-node.sh`,
fuzz.

## Commits

- `da8ef4221` the port (no route line in `main.rs` or `workspace.rs`, so one commit).
- Merged codex (`5d9e32923`, D1 and phone routes). One conflict, `fuzz/Cargo.toml`, kept all three new targets;
  `write-routes.txt` merged cleanly and stays sorted. After the merge: fmt, `cargo check --all-features --all-targets`,
  `write_routes`, `unsafe_sites` and the E5 module tests (bin `workspace::share` and `botmrr`, 134) pass.

## Gaps

- Team library and public publishing: not ported (owner decision).
- Rust exports the brief, playbooks, `tools.off` and routine schedules as Node does, but importing such a package on
  Rust still answers 422.
- `/api/teams/import`: restoring a backup and a project working folder answer 501 before any write. A team file that
  fails checks deeper than its shape answers 400 "Invalid bot package"; Node names the first failing field.
- GitHub links: private repositories through the GitHub connection are answered as Node answers with no connection
  (404, "If the repository is private, connect GitHub in Apps first.").
- In this fixture neither Node nor Rust exports a skill with the department, so the skill files of an export are compared
  only when there are some; no fixture yet makes Node export one.
- Fuzz target `github_link` is written, not built or run (no nightly or cargo-fuzz on this machine). `fuzz/Cargo.lock`
  gained `url` and `regex` by hand (both already in the lock); it could not be checked offline because `libfuzzer-sys`
  is not in the local cache.
- Two pre-existing `task-writes.test.mjs` failures on format 2 ("task writes require workspace format 3"), recorded in
  `verification/baselines/2026-12-24-handoff-rest/README.md`.
