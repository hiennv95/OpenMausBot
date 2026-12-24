# Move routes (`/api/cloud-send/*`), 2026-12-24

Pinned Node v0.1.213 (commit 7e949472) against the Rust backend, on data formats 2 and 3, for every kind of caller in
`backend/rust/tests/differential/cloud-send-callers.mjs` and the three server configurations (one owner, two admins, a member).
Status, headers (content-type, cache-control, x-content-type-options; content-length is not compared for JSON) and body are compared whole.
Rust never advertises `botLink`, `botMove` or `move`.

## Slice 0: `differing-routes.txt`

`move-routes-list.test.mjs` asks both servers for 5 methods x 31 paths x two bodies, as every caller, and fails when the set of
routes that answer differently is not the file. Red is `slice0-red.log` (empty known list), green is `slice0-green.log`.
The file now lists what is still different (each line: server, method and path, then caller and Node/Rust status):
`GET /api/cloud-send` (also `?bot`, `?item`, `?move`), `GET /manifest`, `GET /changes`. Every one is a 501 from Rust.

## Slices, tests and evidence

| Slice | Test | Red | Green | Planted defect, caught |
| --- | --- | --- | --- | --- |
| `scope` (`?scope=` tokens, `POST /scope`, scoped `/chats` and `/files`) | `move-scope.test.mjs` | `scope-red.log` | `scope-green.log` | `defect-scope-room-needs-every-member.log` |
| `lease` | `move-lease.test.mjs` | `lease-arrived-red.log` | `lease-green.log` | `defect-lease-forgets-label.log` |
| `arrived`, `home` | `move-arrived.test.mjs` | `lease-arrived-red.log` | `arrived-green.log` | `defect-arrived-moves-first-time.log` |
| `kind` (GET, PUT, DELETE), `verify-secrets` | `move-kinds.test.mjs`, `move-verify-secrets.test.mjs` | `kinds-verify-red.log` | `kinds-green.log`, `verify-secrets-green.log` | `defect-kind-record-names-a-field-a-move-does-not-carry.log`, `defect-verify-answers-empty-where-a-key-is-saved.log` |
| `memory` (GET, POST) | `move-memory.test.mjs` | `memory-red.log` | `memory-green.log` | `defect-memory-ignores-a-kept-note.log` |
| list | `move-routes-list.test.mjs` | `slice0-red.log` | `slice0-green.log` | `defect-list-message-differs.log` |

`automations-off` already answered alike (404 for every caller on a desktop server): the list never showed it, so nothing was ported.
Scope, lease, arrived and home are one code commit because they share the router and `Reads`.

## What Rust serves, and what it refuses whole

Rust refuses with `501 This part of a move to My Cloud is not available on this server yet.`, writing nothing, where Node's answer
cannot be told from the files Rust reads:

- `arrived`/`home`: a webhook file names an id Node would tell someone about; `moved-from.json` is a link, folder or pipe.
- `kind`: any skill key; any automation key whose store names the id (otherwise 404 "not here", as Node); every valid PUT
  (no store is written by Rust); DELETE of an app event whose store names it.
- `verify-secrets`: the vault files exist, or `config.json` holds one of the credential settings, or cannot be read. Otherwise
  the empty `{v:1,vault:1,secrets:{}}`. No secret is read, printed or kept; the test builds fake values from parts.
- `memory`: any memory file, journal, learned-fact file, team context file exists for what is asked; any POST that would
  add something (Node would merge it). A merge of nothing answers all zeros, as Node.
- `GET /api/cloud-send`, `?bot`, `?item`, `?move`, `/manifest`, `/changes`: not ported (they need the content hash of every
  part of every bot, skills, pictures and the automation stores, and `moveFacts`).

Node answers 200/404 and Rust 501 for exactly these; that is the recorded difference.

## Writes

`moved-from.json` (arrived/home) is written atomically, mode 0600, whole-or-nothing; `move-arrived.test.mjs` kills Rust with -9 and restarts it on the folder, repeats the request (a repeat adds nothing: same file) and opens the folder with the other server. `kind`, `memory` and `verify-secrets` write nothing on Rust (refused whole), so kill -9 has nothing to leave half done; `move-memory` and `move-kinds` compare the folders' files after every request. `move-frozen.test.mjs` (`frozen-green.log`) puts `moved.json` in both folders and sends every write of these routes: the
answers equal Node's (these routes answer a frozen folder as they do any other; the 400 body is used for `kind` PUT). Scopes and the lease live in memory, as Node's: a restart forgets them. Lease expiry
(10 minutes) is only unit-tested (`src/cloud_send/moves.rs`); it cannot be waited on.
No new write route is registered: all of these go through the already listed `/api/cloud-send/{*rest}`.

## Masked fields

Scope tokens and other UUIDs (random); lease `until` (checked about ten minutes ahead); `moved-from.json` `at` (checked near now);
`space` free bytes (the disk); the computer's name (host).

## Fuzz

`backend/rust/fuzz/fuzz_targets/move_bodies.rs` covers every new parser (compiles; not run for a time).

## Scrubbing

Logs are scrubbed of home paths, temp paths and host names by a script before they are written here.

Added in review: `verify-secrets` also answers 501 when a credential comes from a variable that Node reads (`OMB_GROQ_API_KEY` and
the others in `CREDENTIAL_VARIABLES`); before, Rust answered that there was none. `verify-variables-red.log`, `verify-variables-green.log`.
