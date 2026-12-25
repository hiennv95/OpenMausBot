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

## Not done in this branch

Slices 2 (skills of a moved bot: `imported-skill` and `library-skill` kinds, skill state, manifest/changes with skills), 3 (credentials and
connections beyond `verify-secrets`) and 4 (file tags in quotes/lists/HTML, `scope`/`lease`/`home` cases that depend on them, the waiting
note and `closesAt`) are not started. Their routes still answer 501 with nothing written, as before.
