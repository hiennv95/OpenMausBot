# Moves: webhook lines, automations off, app events and waits

Trạng thái: **đã viết, chưa so với Node**. No comparison has been run.

## What is written

- `/arrived` and `/home` say the webhook lines in the bot's chat and keep `moved-from.json` as Node does.
- `POST /api/cloud-send/automations-off`, and `DELETE /api/move/freeze` with `{automations: "off"}`.
- A move switches a bot's app events off and on in `app-triggers.json` and cancels its waits in `waits.json`.
- A routine or webhook label is cut in UTF-16 units.
- A routine that has run goes with its finished runs: summary hash, manifest `runs`, `GET` and `PUT` of the kind.
- A bot kind with `chiefOfStaff: true` or `defaultBot` hands over the crown and the MausBot mark and retires the
  unused starter. Still refused: a first copy that may crown (`copy`, `first`, `defaultBot`), because a look at
  everything done at the place is not ported.
- `PUT` of an imported skill writes the folder, its modes and the index as Node does. Refused: a name of digits
  alone, or an index this server cannot read whole. `/changes` no longer refuses for imported skills (Node's facts
  never read them). The digest of a stored folder is computed in `cloud_send/imported.rs`; `skills/imported.rs` has
  the same one, private.
- A release or arrival that would switch on a once routine whose time passed answers Node's 400.

## Refused, nothing written

- `/arrived` where a connector in `config.json` has `runsOn`: the lines about what stayed behind are not written.
- A webhook line where the language is not English, the store has event routes, or the name holds a credential.
- An app event the service holds a copy of (`remote.triggerId`), one with a queued run, or a store with an events side
  file; a wait store with an events side file or a record read differently.
- A cut inside a surrogate pair.

## Differences

- A person's own line language is not read: only `config.language`.

## Run so far

`cargo check --all-features --all-targets`; unit tests `cloud_send::arrived`, `cloud_send::automations`, `move_off`,
`move_hold`, `calendar`.

## For the final run

`backend/rust/tests/differential/`: `move-arrived`, `move-automations-off` (new), `bot-move-states`, `bot-move-rest`,
`bot-link`, `move-freeze`, `move-frozen`, `move-routines`, `move-summary`, `move-manifest`, `move-kinds`, `move-kind-bot`, `move-kind-bot-writes`, `move-skills`, `move-changes` (`.test.mjs`). `move-lease` is below. `move-kinds` still expects refusals for keys that are served now
(skills, routines, webhooks); read its failures with that in mind.

Hết hạn lease (10 phút, không chỉnh được đồng hồ của máy chủ nào): `OMB_RUN_LEASE_EXPIRY=1` với `move-lease.test.mjs`
chờ thật khoảng 10 phút. Đã viết, chưa chạy.
