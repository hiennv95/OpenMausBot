# Companion revoke mid-stream and network change (C1, without a physical phone)

Test: `backend/rust/tests/differential/companion-revoke-reconnect.test.mjs`. Run with
`OMB_RUST_BIN=<default release binary> node verification/with-upstream.mjs node --test <file>`.
It compares three topologies that must give the same result: T1 pinned Node with its Companion, T2 Rust behind
Node's Companion, T3 Rust with its own Companion. Each uses a fake Claude CLI that streams a reply in slow chunks.
The reference phone is the Node `dial` client over the Noise transport.

Already covered elsewhere (not repeated): revoke of an idle SSE stream and reconnect refusal
(`verification/mobile-direct-baseline.test.mjs`), Stop through a phone (`conversation-writes.test.mjs`).

1. Revoke while receiving a reply: the revoked phone's session closes with 4001 and is told it was removed, its event
   stream ends abruptly, it holds only a strict prefix of the reply and gets nothing after the close (no completion).
   A new connection with its token is refused with 4001. A second device keeps its stream, receives the whole reply,
   and can reconnect. The running turn finishes ok and the reply is saved once. Node and Rust agree on all of it.
   Node does not send data to a revoked phone, so there is no Node defect to report.
2. Network change: the phone's TCP connection is reset through a loopback relay (no close frame). Events are produced
   while it is away (at least 3). It dials again (new encrypted session) with its last event id. The union of events
   it saw has no duplicate and equals, in order, what an always-connected second phone saw. Stop sent from the new
   session returns `{ok:true}` and the turn ends `interrupted`. Node and Rust agree.

Result: 2 of 2 pass, twice in a row (`green-run1.log`, `green-run2.log`). No red run: Rust already matched Node.

Teeth, each mutant built into the default binary and reverted:
- `mutant-revoke-keeps-session.log`: `Registry::revoke` skips `detach_device`. T1 and T2 pass, T3 fails
  ("the revoked session closing did not happen within 5 s").
- `mutant-resume-replays-one-extra.log`: the SSE resume starts one event early. T1 passes; T2 and T3 fail with
  `noDuplicate` and `sameEventsInOrder` false.

Not checked: acceptance on a real phone (app release, real network switch, Wi-Fi to cellular, OS suspension), relay
routes, revoke through the desktop UI. This does not replace acceptance on a real phone.
