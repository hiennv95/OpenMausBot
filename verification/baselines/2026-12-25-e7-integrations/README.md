# E7 integrations: email, published pages, Google and GitHub sign-ins, connectors, iCloud, Postiz, X (2026-12-25)

Branch `rust/team2-e7-integrations`, from `60fedc18c` (B4-Markdown on codex). Pinned Node: `7e949472`.
No new crate, no new Cargo feature. No real mail, publish, sign-in or outside call is made by any test: every outside
service is a stand-in on `127.0.0.1`.

## What was missing against pinned Node, and what happened to it

| Node area | Rust before | Now |
| --- | --- | --- |
| `/api/email` (mailboxes, connect, test, send tools) | absent | ported; discovery without DNS |
| Netlify published pages, `/api/published-apps` | stand-in empty list | ported; unpublishing a page a card shows is 501 |
| Google MCP sign-in, config, revoke | absent | ported |
| GitHub token sign-in | absent | ported |
| Connectors list and catalog, MCP OAuth sign-in store | stand-in reads | ported; sign-out 501; Composio off |
| iCloud calendar, Postiz, X usage | absent | read, save and remove ported; iCloud sign-in and Postiz key check 501 |
| Shared fake server for these tests | none | `tests/differential/integrations-rig.mjs` |

## Owner answers (2026-12-25)

1. Stand-ins for outside services are taken only as `http://127.0.0.1:<port>`; anything else is ignored and the real
   address is used. `OMB_TEST_GITHUB_API` is compiled only with `contract-fixture`; a test reads the release binary and
   fails if the name is in it.
2. Email: a paired device without the admin scope gets Node's 403 `lacksScope admin`. Discovery tries autoconfig, the
   Thunderbird list, the known providers and the common host names. A password goes only over TLS to a server whose
   certificate is valid for that exact name, never downgraded. MX, SRV, CNAME and PTR are a Gap; no DNS crate.
3. Netlify: unpublishing a page a conversation card shows answers 501 before any Netlify call or file change.
4. Data (for E9): the Data tab uses the main conversation's folders; `data_load` the calling conversation's; only that
   conversation's attachments; absolute paths outside stay refused.
5. E5: unknown fields ignored as in Node; GitHub links ported with Node's limits; full export, then `/api/teams/import`;
   installed bots keep `ask`.
6. Composio stays off.

Merging: `cloud_send`, `move_mcp.rs` and `workspace_backup` are not modified. Where E7 needed something private in them,
it carries a local copy (below, Gaps). `main.rs` is not changed by E7.

## Network and hosts

Every new client and host is declared, with its reason, in `verification/standalone-dependencies.test.mjs`
(`NETWORK`, `RUST_HOSTS`, `HOSTED_ENV_FILES` for `OMB_CLOUD_X_*`). All https clients verify against `webpki-roots`,
follow no redirect, and bound time and answer size.

That guard still fails on `phone_push/relay.rs` (a socket and client) and `phone_push.rs` (`accounts.openmausbot.com`).
Those files came from codex unchanged and belong to another session; E7 does not declare them. With them set aside, the
E7 rows match what the scanner finds.

## Results

Release and `contract-fixture` builds of this branch's working tree (`OMB_RUST_BIN`, `OMB_RUST_FIXTURE_BIN`).

| Check | State |
| --- | --- |
| `cargo fmt --check` | pass |
| Clippy `--all-features --all-targets -D warnings` | pass |
| default `cargo check` | pass |
| E7 module unit tests, `--all-features` and default | pass (lib 125, bin 33; default 152) |
| `test-without-node.sh --features data` | ran once: all pass but `unsafe_sites` (an unwired `unsafe` helper, removed) and `write_routes` (18 new write routes, now listed); those two rerun: pass. Log: `without-node-data.log` (first run) |
| release build, `contract-fixture` build | pass |
| `integrations-rig.test.mjs` | 6 pass |
| `email.test.mjs` | 5 pass |
| `published-pages.test.mjs` | 3 pass |
| `google-github-sign-in.test.mjs` | 12 pass |
| `connectors-mcp-sign-in.test.mjs` | 1 pass |
| `icloud-postiz-x.test.mjs` | 2 pass |
| `move-freeze.test.mjs` | 24 pass (after the owner page files exemption below) |
| `standalone-dependencies.test.mjs` | 6 pass, 1 fail: only `phone_push` (not E7) |

Fixes made while running them: jiff 1.1 names (`to_zoned_datetime`), the raw Vault reader (`webhooks::seal::open`), a
revoke future that was not `Send`, Clippy, three test fixtures that disagreed with Node's own rules (an IMAP literal
length, a token's last live millisecond, the folder walk order), and the framing check now answers Node's 500
`Invalid URL` when a listed app's address does not parse.

`move-freeze` first failed on `POST|PUT|PATCH|DELETE /api/owner-page-files/x` while frozen: pinned Node serves owner
page files ahead of its route table (`publishedPages.serveFile`) and answers 405, where Rust's freeze answered 409.
Owner decision (2026-12-25): exempt that prefix in `workspace/history/move_freeze.rs`, as `/api/usage/caps` already is.

The `contract-fixture` binary used by `google-github-sign-in.test.mjs` was built before the framing and freeze changes,
which touch no GitHub or Google route.

## Commits and the merge

- `6a31e221c` the port, `62e39a68d` the route lines in `workspace.rs`.
- Merged codex (`70861d77d`, C1 phones). Conflicts in `lib.rs`, `shell_reads.rs` and `write-routes.txt`, each kept
  both sides. After the merge: fmt, Clippy `--all-features`, `write_routes`, `unsafe_sites`, the shared modules' unit
  tests (lib 121, bin 18) and `move-freeze.test.mjs` (24 pass, `move-freeze-merged.log`) pass.

Left to the final full pass: the default, `data` and `contract-fixture` Clippy configs, default `test-without-node.sh`,
fuzz.

## Gaps

- Email discovery asks no DNS records. A custom domain on a hosted provider gets no provider hint; host-keyed provider
  rows never match. No test with a wrong-name certificate (no certificate generator among dev-dependencies); the refusal
  rests on rustls checking the exact host against the Mozilla roots.
- Email discovery has no differential against Node: Node would ask DNS for the same address.
- Unpublishing a page a card shows, and the framing check with a real address: 501.
- GitHub sign-in cases are Rust-only: pinned Node cannot reach a stand-in without a change to `scripts/control-omb.ts`
  (the proposed patch is kept outside the repo, not applied). Private repos through the GitHub connection are not read.
- Connectors, iCloud, Postiz and X answer 401 to any paired device; Node admits an admin device and gives others 403.
- `OMB_MCP_SIGN_IN_KEY` stays in the environment; a child launched without `env_clear()` inherits it. Node removes it at
  start. The fix is one `unsafe` call first in `main`, which is an owner decision.
- A sign-out that would succeed answers 501 before any revocation or file change: it must answer with Node's whole MCP
  server list, which Rust does not build. The test pins that.
- Signing out of an MCP server, signing in to iCloud, checking a Postiz key, and signing out of a Postiz sign-in held in
  `mcp-oauth`: 501.
- Composio: off.
- Local copies kept while other sessions hold the originals:
  - `workspace/google_mcp/stored.rs` repeats `plain_entry` from `history/move_mcp.rs`. Needed there:
    `pub(crate) fn plain_entry(name: &str, raw: &Value) -> bool` and `pub(in crate::workspace) mod move_mcp;`.
  - `workspace/google_mcp/config_save.rs` and `workspace/postiz/config_save.rs` repeat
    `history/cloud_send/config_save.rs`. Needed there: `pub(in crate::workspace) mod cloud_send;`,
    `pub(in crate::workspace) mod config_save;`, and
    `pub(in crate::workspace) fn save_with(dir: &Path, edit: impl FnOnce(&mut Map<String, Value>)) -> io::Result<Result<(), Refused>>`.
  - `mcp_oauth/gcm.rs` and `icloud_calendar/gcm.rs` repeat `workspace_backup/gcm.rs`. Needed there: `pub(crate) mod gcm;`.
- Fuzz targets `email_inputs`, `netlify_site_record` and `published_pages_store` are written, not run (no nightly or
  cargo-fuzz on this machine). The sealed sign-in file, Google and GitHub token answers, iCloud record, Postiz entry and
  X usage answer have no target yet.
