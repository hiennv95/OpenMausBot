# Move kinds: a moved bot's own fields (2026-12-25)

Pinned Node v0.1.213 (7e949472) against the Rust backend. Rust still never advertises `botLink`, `botMove` or `move`.

## Slice 1: `PUT /api/cloud-send/kind`, key `bot:`

Served: the strict record schema (400 `send the bot's fields as this computer holds them`), 409 for a bot not here (before the schema, as Node),
the fields in Node's order (`hidden`, `pinned`, `sidebarHidden`, `welcomed`, `managedSections` trimmed and de-duplicated, `fallback` kept only
for configured engines, `projects` merged beside the bot's own, `playbooks`, `installedPackage`, `assignedSkills` kept only when the library
holds them, `chiefOfStaff` false or null), `null` taking a field away, the `copy` flag dropping `chiefOfStaff` and `managedSections`, and a bot
that is coming back (`movedTo.back`) keeping its hold (`movedTo.archived`, no `hidden`, `chiefOfStaff` or `managedSections`).
One transaction (`patch_bot_fields`), then the `bot` frame. A record can never carry a permission, tool scope, connector, model or name:
the schema is strict and those keys answer 400.

Refused with 501, nothing written, nobody told (Node acts): `chiefOfStaff: true`, a truthy `defaultBot` (MausBot handover), a copy that
may crown, a library or engine lookup Rust cannot make, and the unused-starter retirement (`retireUnusedStarter`) when the ledger names a plain,
unused starter. The last is unit-tested only: Node's start-up always makes one MausBot, so no fixture can hold such a starter.

| Test | Result |
| --- | --- |
| `move-kind-bot.test.mjs` (formats 2 and 3, one owner, two admins, a member; 13 caller kinds x 4 bodies, 21 good records x 3 bots, 70 refused schemas, copy flags, coming back) | 37 pass |
| `move-kind-bot-writes.test.mjs` (refused cases write nothing, frozen folder, kill -9 then restart, repeat and cross-open) | 6 pass |
| `move-kinds.test.mjs`, `move-frozen.test.mjs` (unchanged) | pass; 81 pass in the combined run |
| `cargo test --lib bot_fields` | 6 pass |

Red first: the first run answered 501 where Node answered `{v:1,ok:true}` (`move-kind-bot.test.mjs` "coming back").

Masked: the frame counter `seq` (each server counts its own frames); times (`timeless`). Frames are compared whole between the request and a fence
(a title change on a fourth bot), in order.

Kept differences: a `bot` frame never carries `assignedSkills` (wire-private on both). On a workspace whose bots are not kept in memory the
snapshot is patched directly instead of re-projected.

## Slice 2: skills of a moved bot

Served now (were 501): own skills as `skill:{bot}:{name}` items (hash of the text and on/off, `returning` with the bot) in the manifest and the
summary (also under `?item=bot:ID`), library skills as `library-skill:{name}` items in a full move summary (and, with `?bot=`, only the ones the bot is
assigned), `GET /api/cloud-send/kind?key=library-skill:NAME`, `PUT ...kind` for `library-skill:` (install, same text with another review state,
update, `absent`, name and schema refusals as Node's `librarySkillSchema`), and the `skills` and `hidden` facts of `/changes` (the skill text
read for places in the home folder no lent folder reaches, Node's `PERSONAL_SECRETS` and `HOME_PATH`).

Still 501, nothing written: `imported-skill`, the imported skills folder and its state, a workspace-only legacy skills folder, an `allBots`
mark in a bot's skill state, a skills library that cannot be read.

| Test | Result |
| --- | --- |
| `move-skills.test.mjs` (formats 2 and 3: every caller, summary and manifest variants, library kind reads, library PUT writes, refusals, frozen folder, kill -9 then cross-open) | 12 pass in the last run of the PUT part; 28 in the reads part, all passing |
| `move-summary`, `move-manifest`, `move-changes` (the skill cases that expected 501 now expect Node's answer; the legacy workspace skills folder and the unreadable cases still expect 501) | pass |
| `move-kind-bot`, `move-kind-bot-writes` | 43 pass with `move-changes` |

Masked: description-history `until` and library `importedAt` clocks. Fixed on the way: the library's description history wrote `until` as a float
(`1.7e12` with a fraction) where Node writes an integer.

## Slice 3: credentials in the settings

`POST /api/cloud-send/verify-secrets` now answers Node's keyed fingerprint (HMAC-SHA256 under the nonce of the canonical JSON) for the key
providers `openai`, `openrouter`, `mistral`, `cerebras`, `greenference`, `modelgo`, `xai`, `groq`, `meta`, `anthropic` and the connected-apps
key (`composio`), by the id `key:<provider>` / `composio`: a key trimmed as Node trims it, a url kept only where Node keeps it (an address on this
computer or its network leaves the key out; a personal `uak_` Composio key is left out). A secret is never in the answer but as a fingerprint,
and the nonce and settings are never logged.

Still 501, nothing said: `mcpServers`, `openaiCompat`, `opencodeGo` (their stored forms are parsed by Node's registry), a setting that is not text,
a vault file (`logins.json.enc`, `member-secrets.json.enc`), a credential variable in the environment, an unreadable `config.json`.
The names of connections in the summary and the `connections` item list are unchanged by this slice.

| Test | Result |
| --- | --- |
| `move-verify-secrets.test.mjs` (formats 2 and 3, 9 settings answered equal to Node, 3 refused, callers, nonces, vault files, variables) | 19 pass |
| `cargo test --lib connections` | 2 pass |

Not run yet (left to the final run): clippy, other differentials touching the route.

## Slice 5: routines and webhooks of a moved bot

The `routine:` and `webhook:` keys of `GET`/`PUT /api/cloud-send/kind`, their rows in the move summary, manifest and switches, and the switching in
`/api/bot-moves` (held: off with the key kept first; released or arrived: routines on again, webhooks left off; into a team: routines removed).
Only the forms the Rust stores load. A store holding anything else (event routes, runs, room or cloud routines, unreadable rows) refuses the reads
whole (501) and stops a move of a bot it names; app events and waits stay refused; calls are refused when a store holds the id.

Refused where Node takes it (501, nothing written): a routine arriving with finished runs, checks, access or a delivery, or that the Rust store
would read back differently; a webhook with a field that is not text where Node expects it, or set to run in the cloud. Differs: a move that would
switch on a once routine whose time has passed answers 503; a routine or webhook label is cut by characters, not UTF-16 units.

Ran: `move-routines.test.mjs` once on a debug build before the write-first rule: 20 of 26 passed. The 6 that failed were the reads tests, at a
wrong assertion of the test itself (the bot list), after every caller's reads had matched Node; the assertion is fixed, not rerun. The code has
changed since (unloadable stores). **Đã viết, chưa so với Node.**

Final run: `move-routines`, `bot-move-rest`, `bot-move-states`, `bot-move-lapse`, `move-kinds`, `move-manifest`, `move-summary`, `move-changes`,
`move-kind-bot`, `move-kind-bot-writes`, `move-freeze`, `desktop-readiness`.

## Slice 4: what arrived chats carry. Đã viết, chưa so với Node.

A file tag after a block quote, a list or an HTML block moves as Node moves it, and one inside them stays; nesting, indented lines and other
constructs beside a tag that would move are still refused (501). `/chats/settings` sets a sent model on a Claude or Codex instance with no
settings of its own (Node surely started it); any other built-in engine is still refused.

Not done: Node's note in the asker's chat after 30 seconds of waiting and archiving a due thread once read (`closesAt`) live in
`workspace/history/coordinator_wake/`, which this branch does not edit; the chat lines `/arrived` and `/home` write for a moved webhook are
still refused, because they need a bot message appended.

Final run: `move-rooms-paths`, `move-rooms-windows`, `move-chats-settings`, `move-chats-merge`, `move-chats-send`, `move-chats-rooms`.

## Slice 6: imported skills, legacy folders, skills for every bot. Đã viết, chưa so với Node.

A full move's summary and manifest list the imported skills, and `GET ...kind?key=imported-skill:NAME` reads one. A skill folder kept only in a
bot's workspace is moved into its state switched off as Node does on the same read. A skill marked for every bot is listed as any other; a server
that keeps a `skills-for-all-bots` folder is refused, because Node copies from it while listing. Still 501: `PUT` of an imported skill (Node scans it
before keeping it, not ported), `/changes` with imported skills, a skill file that is not UTF-8, over 512 KiB, past 200 files or named outside
`A-Za-z0-9._-`, and the person's own Claude Code skills switched on.

Final run: `move-skills`, `move-manifest`, `move-summary`, `move-changes`, `move-kinds`, `move-kind-bot`.

## Slice 7: the rest of the fingerprints, and the `connections` list. Đã viết, chưa so với Node.

`verify-secrets` now also answers `mcp:<name>` (headers and client secret of a server reached by URL, environment of a command), and
`key:openaiCompat` and `key:opencodeGo`. The manifest's `connections` is those ids, sorted, where it was refused whenever any credential
might be held.

Still 501: an MCP entry that names a computer to run on; `openaiCompat.customHeaders`; a provider key name that is not ASCII; a setting that
is not text; a vault file; a credential or OpenAI-compatible variable in the environment; an email vault, a managed connected-apps variable
or installation; a personal `uak_` Composio key, for the manifest only.

Run: `cargo test --lib connections kinds stores move_mcp` (all passed). Not run: every differential.

Final run: `move-verify-secrets`, `move-manifest`, `move-summary`.

