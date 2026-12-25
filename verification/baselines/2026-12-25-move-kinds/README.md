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

## Not done in this branch

Slice 4 (file tags in quotes/lists/HTML, `scope`/`lease`/`home` cases that depend on them, the waiting note and `closesAt`) and slice 5
(routines and webhooks of a moved bot) are not started; vault logins and secrets, MCP servers and the connections list are still refused.
