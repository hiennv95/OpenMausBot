# C1 test coverage by checklist point

Topologies: T1 pinned Node 0.1.213 (`7e949472`) with its Companion, T2 Rust behind Node's Companion, T3 Rust with its
own Companion. "Standalone" is the Rust standalone session (`standalone_sessions.rs`) against pinned Node's standalone
server. The reference phone is Node's own `dial` client over Noise. No physical phone, no iOS.

New file: `backend/rust/tests/differential/companion-c1.test.mjs`. The T1/T2/T3 rig moved unchanged from
`companion-revoke-reconnect.test.mjs` into `backend/rust/tests/differential/companion-rig.mjs`, which both files now
import.

## What the terms mean in pinned Node

- **Pair old**: an app from before encryption pairs with `POST /api/pair` over the Companion's plain LAN listener
  (`companion/src/proxy.ts`). Its device record has no `e2eAt`. The first encrypted session sets `e2eAt`
  (`devices.ts markE2E`, called from `e2e/registry.ts`). After that the plain listener answers that token
  `426 {"error":"update_app"}` for everything except `/api/health` (wire spec §11 rule 4). **Pair new**: the invitation
  token opens an encrypted pairing session and `POST /api/pair` runs inside it. It can carry `pairRequestId` (an
  idempotent retry) and `replacesToken` (re-pairing removes the old device in the same save).
- **Slow body**: (1) the encrypted origin destroys a stream whose request headers are not complete 30 s after it opens,
  and a body that is not complete after 300 s (`e2e/origin.ts RELAY_STREAM_DEADLINES`). (2) The Companion proxy answers
  `504 {"error":"OpenMausBot did not respond"}` when the harness sends no response headers within 30 s of forwarding.
  The 30 s includes the body upload because the body is piped (`proxy.ts HEADERS_TIMEOUT_MS`). Secret provide, engine
  install, sign-in completion and voice memo get longer limits. (3) A voice memo is forwarded without a length. Its end
  is held until the proxy has checked the pairing again, and a revoked phone gets `401 {"error":"pairing_ended"}`. (4) A
  revoke closes the session (4001), which cuts any upload still running.
- **Task edit**: a phone's `PATCH /api/bots/:bot/tasks/:task` (title, pinned, archivedAt, snoozedUntil, link,
  pinnedMessageId, plus approval and model fields that the server checks), `POST …/tasks/:task` (switch), `DELETE
  …/tasks/:task`, `…/forks`, `…/title`, and the same on `/api/groups/…` (`companion/src/routes.ts` 175-181, 333-336).

## Coverage

| Point | Covered by (file → test) | Topologies | Missing |
| --- | --- | --- | --- |
| Device vs server authority split | `mobile-direct-baseline` → "the default Rust binary serves paired phones the reads Node Companion serves", "manages only its phone's stored push activity", "refuses Companion settings it cannot honour"; `companion_direct.rs` → `default_binary_admits_only_paired_phones_and_owner_pairing`; `conversation-writes` → "the default build honours the desktop Companion token like pinned Node"; `history.test.mjs` → "history authority matches pinned Node for admin and chat phones"; allowlist comparison in `allowlist.md` (same folder) | T1, T3 (T2 partly) | The full route list (see `allowlist.md`) |
| Pair new | `mobile-direct-baseline` → "pairs, sends, retries and replays chat through Node and Rust Companion" (pairRequestId retry, replacesToken, refused replay, code refused, Origin refused); `mobile-topologies` (b), (c); `device_store.rs` → `pairing_windows_and_retry_transitions_match_node`, `pairing_replacement_is_atomic_and_node_can_reopen_the_receipt` | T1, T2, T3 | — |
| Pair old | `device_store.rs` → `device_trust_matches_every_reachable_ratchet_transition`, `node_and_rust_share_paired_device_records_across_switchback`; `mobile-direct-baseline` line 110 (426 downgrade, T1 only); **new** `companion-c1` → "a phone paired before encryption moves to the encrypted connection and is never served plainly again" | T1, T2 full; T3 record only | T3 cannot pair the old way: Rust has no plain phone listener (narrower than Node, recorded as Gap) |
| Direct standalone | `mobile-standalone-baseline` → "the default Rust standalone typed-code session matches pinned Node over HTTP", "projects hidden providers and config by session scope", pinned-only "pairs, scopes, and revokes a native phone session"; `standalone-dependencies` → "listens on loopback, or on the configured private Companion address only" | Standalone | 13/15: `botLink`, `botMove`, `move` capabilities belong to B3 (Gap, not changed here) |
| Revoke | `mobile-direct-baseline` (idle revoke, 4001, reconnect refused, T1 and T3); `companion-revoke-reconnect` → "revoking a phone while it receives a streamed reply…"; `phone-push` → "phone push registration, presence and revocation…"; `phone_discovery.rs` → `authenticated_phone_status_never_runs_adb_after_revocation`; **new** revoke during upload (below) | T1, T2, T3 | Revoke from the desktop UI |
| Field filtering | `companion_direct.rs` + fixture `companion-direct.mjs` (no `resumeCursors`, `sshAlias`, `held`); `conversation-writes` metadata and read-mark tests (no `resumeCursors`); `mobile-direct-baseline` reads test; `mobile-provider-baseline`, `mobile-inbox-baseline` (pinned only) | T1, T3 | Each harness-notice and json-scrub field against Rust, item by item (`allowlist.md`) |
| Slow body | **new** `companion-c1` → "a slowly uploaded message is accepted, and one still uploading when its phone is revoked is never saved"; **new** "an encrypted stream stalled in its headers or its body ends as pinned Node ends it" | T1, T2, T3; deadline test T1, T3 | The 300 s body deadline itself (too long for a test); voice memo `pairing_ended`, because Rust has no TTS route (E8) |
| Read mark while streaming | `mobile-direct-baseline` → "a paired phone can mark a bot read while the engine is still working" (engine held, contract binary); `conversation-writes` → "encrypted Companion read marks preserve the held and selected threads" (no turn running); **new** `companion-c1` → "a phone marks a conversation read and edits it while its reply streams" | old: T1 and T2 held engine, T1 and T3 idle; new: T1, T2, T3 while deltas stream | — |
| Task edit | `conversation-writes` → "encrypted Companion task metadata preserves the selected thread" (format 2 and 3), "an encrypted Companion edit retries its own thread"; `task-writes` → "paired phones rename, pin and archive an existing conversation through either Companion"; `task-select` → "a paired phone and the owner create tasks"; **new** PATCH title, pinned, snoozedUntil, archivedAt, link and bad values during a streaming turn | T1, T2, T3 | Through the Rust Companion: switch, delete, forks, title and group task PATCH/DELETE (missing routes in `origin.rs`, see `allowlist.md`); approval and model fields in PATCH (Rust answers 400 "unsupported thread setting") |
| Encrypted reconnect | `companion-revoke-reconnect` → "a phone whose network drops mid-stream gets every missed event once…"; `mobile-direct-baseline` (Companion restart, resume, wrong epoch `resumed:false`, T1); `companion_noise.rs`; new test 1 reconnects an old device | T1, T2, T3 | Reconnect after the Rust process restarts on T3 with a cursor from before; real network change, OS suspension, relay routes |

## New tests and what they compare

1. **Old pairing**. T1 and T2: the first phone pairs over plain HTTP. Its plain snapshot is served, it has no `e2eAt`,
   an encrypted session reads the snapshot and endpoints, `e2eAt` is set, it can reconnect, and afterwards plain answers
   `426 update_app` while plain health is still 200. T3: a device record written by Node's `DeviceRegistry` without
   `e2eAt` (fixture `seed-local`) connects encrypted, and Rust writes `e2eAt` to `devices.json`. The encrypted part must
   be the same on all three.
2. **Slow upload and revoke during upload**. A message body sent in 4 pieces 400 ms apart is answered 202 and saved
   once. A second phone writes half of a body, is revoked, and its session closes with 4001. The request gets no answer,
   nothing is saved, and the other phone is still served.
3. **Stalled streams** (about 35 s, T1 and T3 in parallel). Incomplete headers: the stream is closed between 25 and 45 s
   with no bytes. Complete headers with a body that stops: Node answers `504 OpenMausBot did not respond` at about 30 s.
   The session stays usable.
4. **Read mark and task edit while streaming**. During a 6 s streamed reply, the phone marks the thread read and sends
   10 PATCHes (8 valid, 2 invalid). The stream keeps going, the whole reply arrives and is saved once, and the final task
   fields match.

## Result

Test 3 failed on T3 at first: pinned Node answered `504 OpenMausBot did not respond` at 30 s, Rust did not answer in
that window. `origin.rs` now waits for response headers as long as pinned Companion does (`headers_deadline`), and the
file passes 4/4 on T1, T2 and T3. Runs and logs: [`README.md`](README.md).
