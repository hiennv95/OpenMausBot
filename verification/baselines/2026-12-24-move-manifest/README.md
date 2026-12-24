# Move manifest, changes and summary (2026-12-24)

Branch `rust/b3-move-manifest`, from `rust/b3-move-routes`. Pinned Node: v0.1.213 (7e949472).

## What is served now

| Route | Commit | Test (Node against Rust, formats 2 and 3, every kind of caller) |
|---|---|---|
| `GET /api/cloud-send/manifest` | 575ae9cf | `move-manifest.test.mjs` (36) |
| `GET /api/cloud-send/changes` | 94c45093 | `move-changes.test.mjs` (22) |
| `GET /api/cloud-send` (`?bot`, `?item`, `?move`, `made`) | be126caa | `move-summary.test.mjs` (20) |

Not done in this branch: slice 4 (`memory` reads and merge) and slice 5 (`PUT /api/cloud-send/kind` for `bot:` keys).
`GET`/`POST /api/cloud-send/memory` and the memory part of the manifest still refuse whole (501) wherever
any memory file, journal, learned fact or team context exists; `PUT /kind` is as the last worker left it.
No write was added, so the kill -9, repeat, frozen-folder and cross-open checks of the task do not apply to
the three routes above (they read only).

## What the tests prove

- Same status, `content-type`, `cache-control`, `x-content-type-options` and body (parsed JSON, whole) from both servers for
  the owner, an admin phone, a companion with and without a token, a browser page with the owner token, no sign-in, and a member
  (the `SERVERS` shapes of `cloud-send-callers.mjs`), on GET, POST, PUT, PATCH and DELETE.
- Manifest: every content hash of a bot (`parts`, picture hash, move parts), rooms, conversations (leaf, row count, newest,
  settings), attachments and bot files, on a bot whose fields hold float edge values (a focus of `0.000001` that Node's load
  clamps), odd pictures, greeting-only bots, moved and returned bots, rooms with and without a direct message, scope tokens,
  `?bot=`, `?attachments=0`, `?files=0`, symlinks and `node_modules` in a bot's folders, and a picture's hash kept for the life of the
  process as Node keeps it.
- Where a store Rust does not run holds anything (skill state, a skill library, imported skills, the person's own skills in
  `config.json`, vault files, routines, calendar calls, webhooks, app events, a mailbox, a connector or key in the settings or
  from the environment, team memory), Node lists it and Rust answers 501 with nothing read as absent.
- Changes: working folders (trimmed, repeated, first), the engine's name (display name, Ollama, LM Studio, address that stays here
  or not), teammates by hand-off inside 30 days, by `@` mention in a soul (boundaries, case, longest name, letters after a name)
  and by a Chief's sections, ids read (well formed, first 500), `?scope=` changing nothing, a connector refusing whole.
- Summary: each query shape, `made` read from `cloud-copy-made.json` in every shape it can take, a scope, and a skill refusing whole.

## Red, green, planted defect

- `manifest-red.log` / `manifest-green.log`: the first against the binary of `rust/b3-move-routes` (4 of 36 pass), the second against this tree (36 of 36).
  `defect-manifest-leaving-ignored.log`: a defect that stops dropping a moved bot from a leaving server; the test failed 11 of 12 and the change was reverted.
- `changes-red.log` (2 of 22 pass) / `changes-green.log` (22 of 22); `defect-changes-window.log`: the hand-off window widened from 30 to 60 days is caught (an old hand-off named as a teammate); reverted.
- `summary-red.log` (2 of 20) / `summary-green.log` (20 of 20); `defect-summary-move-ignored.log`: `?move=1` ignored is caught; reverted.
- Logs are trimmed to their result lines and scrubbed of paths and host names.

## Masked

- `space` (the disk's free bytes) in the manifest, which moves between two reads.
- The harness's own: `content-length` of JSON answers (nulled in `view`, as every cloud-send test does) and each side's data folder spelled `<dir>`.
- Nothing else is masked. The scope tokens differ per server and are not in any body compared.

## Differences from Node, and where Rust refuses instead

- Refuses with 501 (nothing written, nothing said to be absent) where Node would list what Rust does not run: see the list above.
  Also a `config.json` whose shape Node's loader would change (a `profile`, `language` or `features` of the wrong type, a `profile.avatarUrl` that is not a stored picture).
- `changes`: a bot's engine with no display name, a local address and no `catalog` is refused, because Node names it from an
  answer it asked the engine for earlier; skills are refused where any skill file of a chosen bot exists.
- `@` mentions are matched with Rust's lower-casing; Node's `toLowerCase` differs only for characters whose lower case depends on the locale of a runtime.
- Bots are hashed after the load Node applies to them (`workspace::projection::loaded_bots`, the same normalisation the projection uses).
- Rust never advertises `botLink`, `botMove` or `move`.

## Final runs (tree at the last commit)

`final-runs.txt`: every `bot-move-*`, `cloud-send-*`, `desktop-readiness` and `move-*` file, and `cargo test --locked --all-features` (916 passed, 0 failed, through `with-upstream`).
`cloud-send-gate.test.mjs` was changed: the four routes now served moved to its served list and it no longer requires a route that is still not served.
`move-chats-fresh.test.mjs` failed once with "database is locked" in the test's own reader (the fix is in a later commit of `rust/b3-move-routes`); it passed on re-run.
fmt and clippy `-D warnings` (default, `--all-features`, `--no-default-features`) are clean. `oxlint --deny-warnings` on the differential folder reports one warning in
`appearance-usage.test.mjs:38`, which this branch did not touch (the spread there copies a set that its callbacks edit).

## Review fixes (after slices 1-3)

- `stores::automations_held` now checks every file `kinds::store_files` names (it kept a second list that missed `routines-events.json`,
  `webhooks-events.json` and `app-triggers-events.json`). Test: `an event routine kept only in its own file...` (formats 2 and 3, manifest and
  `?move=1`); red `events-files-red.log` (Rust answered 200 while Node listed the routine), green `events-files-green.log` (38 of 38).
- A failed read of a conversation in `gather()` is now returned as the error instead of read as "not greeting only".
- Vault, 1Password and mailbox: Node holds them only in `logins.json.enc` and `member-secrets.json.enc` (server/vault-store.ts:19,23,202-203;
  1Password's connection and the saved secrets are fields of the first) and `email.json.enc` (server/email/store.ts:12). Neither module reads an
  environment variable or a `-previous` copy (grep of both files and `onepassword.ts`; the "previous release" lines are compatibility comments); a
  `logins-key` file alone holds nothing. So the file checks of `stores::vault_held` and `connections_held` are complete. Connections differ: they also
  come from environment variables, which `connections_held` already reads.
