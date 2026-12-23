# Bot link work, wave four

## 1. `GET` and `PUT /api/bot-link/file`, the accepting side

Test: `backend/rust/tests/differential/bot-link-file.test.mjs` (14 tests, formats 2 and 3, pinned Node and Rust over copies of one seeded root).

Served (Node `routes/bot-link.ts:402-430`, `link.ts` `holds`, `incoming`, `outgoingFile`, `link-files.ts`):
- Params checked as Node checks them (400 "send id, way, index and name").
- `GET ?probe=1&bytes=N`: `{have}` is true when the hand-off is already known or the way is `returned`, otherwise whether the bytes are in the spool with exactly that size.
- `PUT`: the bytes go to `bot-link-files/<place key>-<hash>/sent/<index>-<clean name>` (mode 0700/0600, no symlink followed), streamed without holding the workspace, at most 100 MB (413, file removed), a body that breaks is 400 and removed. `returned`, an index outside 0..19, or a hand-off already known is 409 "that file is not wanted here any more".
- `GET` of a file: 404 "that file is no longer kept": Rust has no hand-off out and no result to return.
- The bytes of a hand-off that is refused go; unlinking a place (or all) removes its folders; a new session sweeps what is older than a day or over 2 GiB for a place.
- Not equal to Node by design: Node stores the files of a refused hand-off in the attachment store before refusing; Rust drops them.

Checked against Node with raw requests, not a real dialer: Node's dialer puts files only for a hand-off to a bot the acceptor listed, and Rust lists none until slice 2, so a real dialer cannot be made to send one. Slice 2 runs the dialer end to end including files.

Logs: [file-red.log](file-red.log) (against the previous binary: 4 of 14 pass), [file-green.log](file-green.log) 14/14, [file-defect.log](file-defect.log) (a known hand-off no longer refuses a put: 8 pass, 6 fail; reverted), [file-regression.log](file-regression.log) (13 files, 273 tests, 270 pass, 3 fail: `paired` and its parent, and one Node-fixture start that failed under parallel load; that file passes alone: [file-sync-rerun.log](file-sync-rerun.log) 21/21; companion-revoke-reconnect failed once under the same load and passed alone, 2/2), clippy default and all features, [file-unit.log](file-unit.log) (`spool` has a unit test of names).
The fuzz target also feeds `spool::file_name`; not compiled or run (cargo-fuzz is not installed).

## 1b. Corrections to the file route (review of 0f421ef9)

Test: the same file, now 20 tests (6 new: an empty file, a hang-up, and the sweep, each on formats 2 and 3).
- A partial file is removed by a drop guard that a complete body disarms, so it also goes when the handler is dropped mid-stream. A real client sends 10 bytes of a declared 1000 and resets; both servers end with the same spool tree and the probe says `have:false`. This test was **not red** against the previous binary: hyper delivered the hang-up as a body error and the old cleanup ran. The guard is kept for the case where it does not; the deliberate defect (the guard removes nothing) fails it and the 100 MB test.
- The sweep gives a folder with no file the folder's own mtime (Node `link-files.ts:117`), so a folder `plan` has just made is not removed. Driven end to end: old folder, new folder, an empty new and an empty old folder, one place over 2 GiB (two sparse 1.2 GiB files, the older goes) beside a place that is kept. Node sweeps at its start when the link is on (`host/bot-link-host.ts:197-203`), so the fixture seeds a link record and Node's result is compared; Rust sweeps at the first fresh session. Red against the previous binary: the empty new folder was removed.
- `probe` without `bytes` (or an empty one) is 0, as `Number(null)` in Node, so an empty spooled file answers true; a size that is not a number never equals.
- Not changed: Node's `fetched` on the accepting side takes any file that exists (link-files.ts:96) without comparing sizes; slice 2 will take the bytes only when their size equals the frame's `bytes`. A real dialer never leaves another size (it probes with the size and pushes again), so only a hand-made client differs.

Logs: [fix-red.log](fix-red.log) (previous binary, 14 of 20 pass: empty probe, sweep), [fix-green.log](fix-green.log) 20/20, [fix-defect.log](fix-defect.log) (14 pass, 6 fail, reverted), clippy [default](fix-clippy-default.log) and [all](fix-clippy-all.log) rc=0.
Regression set (13 files, run together): 282 tests, 280 pass, 2 fail, 0 skipped; the two are `paired` and its parent test: [fix-regression.log](fix-regression.log).

## 1c. Slice 3: the dialing side

Test file: `backend/rust/tests/differential/bot-link-dial.test.mjs` (formats 2 and 3 throughout; Node source: `bot-link/dial.ts`, `link.ts` `turnOn`/`endDial`, `routes/bot-link.ts` PUT).

Served: `PUT /api/bot-link` with `on:true` for `kind` "server" or "computer" (plain `http` to the origin the owner gave, including `via:"tunnel"`), `on:false` (all, or `peer` = key or `s`+key; "cloud" does nothing), `{tunnel:"up"|"down",peer}`; the sync loop (identity check before the token leaves, level header, ack/resend, backoff 1 s to 60 s with jitter, 401/403 → `needsPairing`, session change → fresh, held request ended at unlink or shutdown, `bye` ends the link, no redirects, answers bounded to 4 MiB and 25 s + 15 s); `bot-link-ended.json` on replacement; resume after restart; several links beside accepted places; a hand-off arriving over a dialed link is refused with a kept result and nothing is fetched.

Refused in words with nothing written (501): any `https` origin (this build has no TLS client), and the hosted forms (`cloud`, `invite`, account, sleep, `{cloud:"awake"}` with a matching ended entry). A default start with no linked place makes no outgoing connection (`lsof`, test at the end of the file).

Not tested: a dial that succeeds through an SSH tunnel (only the PUT shapes and up/down answers), 30-day lapse of a dialed link (Node never lapses them; a 60-day-old one is read as served), `https` (not built), the fuzz target addition (`fuzz/fuzz_targets/bot_link_bodies.rs`: `dial::answer`, `end_dial`, `ended_entries`) was not compiled or run (cargo-fuzz not installed).

Runs (`dial-*.log`, scrubbed):
- red, binary at 451a898f: 45 tests, 4 pass, 41 fail, 0 skipped ([dial-red.log](dial-red.log)).
- green: 73 tests, 73 pass, 0 skipped ([dial-green.log](dial-green.log)).
- defect (identity check skipped, so the token is sent to whoever answers): 73 tests, 63 pass, 10 fail ("another place at the address gets nothing" against Node/Rust and "another place answers at the address" Rust→Rust, plus the dialer-restart step) ([dial-defect.log](dial-defect.log)); reverted.
- regression, 14 files together (the 13 earlier plus this one): 355 tests, 353 pass, 2 fail (`paired` and its parent), 0 skipped ([dial-regression.log](dial-regression.log)).
- `cargo fmt --check`, clippy `-D warnings` default and `--all-features --all-targets`, `cargo test --lib bot_link` (8 pass): [dial-fmt.log](dial-fmt.log), [dial-clippy-default.log](dial-clippy-default.log), [dial-clippy-all.log](dial-clippy-all.log), [dial-unit.log](dial-unit.log).

## 1d. Corrections to slice 3

1. `tellEnded` (Node `routes/bot-link.ts` end of the PUT; `dial.ts` `bye`/`tellEnded`): after a link is turned on, and on the word `{cloud:"awake", origin, heardAt}` for an `http` origin, every ended entry at that origin gets one `bye` with its own token (5 s, no redirect, no credentials besides that token), and is forgotten once the place answers ok, 401 or 403. It runs off the request: the workspace is not held while it waits. An `https` ended origin still answers 501 to the word (no TLS client in this build).
2. `tunnel(up)` restarts only when the link was not released or its dialer is stopped (Node `release`). A dialer that ended on needsPairing or changed is not stopped, so a repeated "up" sends nothing; the test counts requests.
3. `turn_on` writes the ended file before the record. Node does the same: `dropPeer` calls `rememberEnded` before `save()`, and `off` before `removeRecord` ("the end is written down before the link's record goes").

Tests added to `bot-link-dial.test.mjs` (both formats): the link at A, moved to B, linked at A again compares the bye request, both ended files and the word's answer with Node; the repeated "up" test compares answers and counts requests. `bot-link-local.test.mjs` "an ended link not yet told" no longer expects 501 for the `http` word: it compares the answer with Node and keeps the 501 for an `https` origin.

- red (binary of 874a26b0): 77 tests, 73 pass, 4 fail, 0 skipped: [fix3-red.log](fix3-red.log).
- green: 77/77, 0 skipped: [fix3-green.log](fix3-green.log).
- defect (forgetting what was told removed): 75 pass, 2 fail (the bye test, both formats): [fix3-defect.log](fix3-defect.log); reverted.
- regression, 14 files: 359 tests, 353 pass, 6 fail: `paired` and its parent, the typed-code session parent, and two "an ended link not yet told" failures that were the old 501 expectation; after updating that test `bot-link-local` alone is 62/62 ([fix3-local.log](fix3-local.log)); the full set was not rerun after that test edit: [fix3-regression.log](fix3-regression.log).

## 1e. https for the dialing side

Approved by the user: `tokio-rustls` 0.26 (default features off; `ring`, `tls12`) and `webpki-roots` 1 as direct dependencies.

- Cargo.lock gains exactly one package, `tokio-rustls 0.26.6` (MIT OR Apache-2.0), plus two dependency edges (omb-backend → tokio-rustls, webpki-roots; rustls → ring). `rustls 0.23.49`, `rustls-webpki 0.103.17`, `rustls-pki-types 1.16.0`, `webpki-roots 1.0.12` (CDLA-Permissive-2.0, which deny.toml already allows by exception) and `ring 0.17.14` were already locked; no locked version changed. Licenses of everything involved are in deny.toml's allow list. `cargo-deny` is not installed here, so it was not run; the licenses were read from the crates' Cargo.toml.
- rustls 0.23.49 marks the ring provider's `default_provider` deprecated (no post-quantum key exchange); the call carries a narrow `#[allow(deprecated)]` with that reason. aws-lc is not built.
- Roots are Mozilla's bundle (`webpki-roots`), as Node bundles its own set. The certificate and host name are always verified; no switch, variable or config turns that off. Node honours `NODE_EXTRA_CA_CERTS` (extra roots added to its bundle at startup); Rust does not, and that is reported rather than copied.
- The TLS handshake is inside the 10 s connect timeout. A downgrade or a redirect is an error (hyper never follows; a non-2xx identity answer is a failure). The sign-in is sent only after the identity check over the same verified origin.
- The NO_TLS refusal is gone: an https address is accepted as Node accepts it. The hosted Cloud forms are still refused in words. The awake word is served for any origin.
- Tests: unit tests in `src/bot_link/dial.rs` make certificates with the system openssl in a temporary directory and hand the test root to a connector constructor argument (the release build has no switch): valid; signed by a stranger; wrong name; expired; a handshake that never finishes; plain http on the secure port. In each failing case the far side received nothing (checked on the raw socket or the decrypted bytes). With the stranger also trusted, the self-made case fails the test (mutation tried, reverted). Differential: a Node `https` server with a self-made certificate gets no request from either Node or Rust (`tlsClientError` seen, 0 requests); `https://127.0.0.1:9` links are kept as Node keeps them. Not tested over TLS: a full sync (no release switch for a test root, by design).
- Binary size: 18,907,792 bytes before, 20,445,408 after (+1,537,616, +8.1%). Idle resident memory after start (Rust, seeded fixture, 3 s idle, two runs each): 13,104 and 12,960 KiB before, 13,120 and 13,040 KiB after.
- Runs: red with the binary of 874a26b0 (so it also fails the three corrections, which came after it): 81 tests, 71 pass, 10 fail ([tls-red.log](tls-red.log)); green 81/81, 0 skipped ([tls-green.log](tls-green.log)); `cargo test --lib bot_link` 12 pass ([tls-unit.log](tls-unit.log)); regression, 14 files: 363 tests, 360 pass, 3 fail: `paired`, the typed-code parent, and "the desktop main process reads Node's saved bot holds" (Node verification server did not become ready under load; alone it passes: [tls-rerun.log](tls-rerun.log)): [tls-regression.log](tls-regression.log).

## 1f. Running hand-offs: the Node records, and where Rust stands (no code in this section)

Node's accepting side (`bot-link/link.ts:380-410`, `take` of a `handoff` frame) writes these, in this order, for one hand-off:

1. `coordinator.beginTurn({id: root, address, brief, level, opener})`: a root assignment row in `runtime.db` (`assignments`, plus `assignment_events`), with the requester `external_runtime` and an origin `{kind, source: "peer"|"routine", ref, quote?}`.
2. The thread: `state.threads["<peer>:<their thread>"]`; if it is missing or gone, `deps.openThread(bot, "@<name> · work", from, text)` creates a bot thread file (messages store, both formats) named for the sender.
3. `coordinator.enqueue(address, root, undefined, target, text, {mode, reply, thread:"standing", doneWhen?})`: the child assignment row (`queued`) in `runtime.db`, which the coordinator then runs as a turn of the bot.
4. Files that came with it: `deps.files.crossed(node.id, "sent", from, files)` (file rows, the spool).
5. `state.work[frame.id]` in `bot-link.json` with `child = node.id`.
6. The "handed" line (`deps.handed`, `host/handed-line.ts`): a line in the bot's main chat saying work arrived from the other place (not for a room's turn).
7. `coordinator.endTurn(root, {ok: true})`; for `mode: "notify"` the result is recorded at once.

Later, a run's result goes back as a `result` frame, a stop as a `cancel`, and each is kept in `state.work` until acknowledged.

Rust today: `coordinator_record.rs` only settles rows as `failed` at startup (it reads `runtime.db`, and its only INSERT is in a test); no Rust code writes a `queued` assignment, there is no coordinator that runs one, `OMB_CLAUDE_DISPATCH=1` is the only way a turn runs at all, and I found no Rust writer of the "handed" line or of a thread opened for a peer. So the hand-off is not an extension of one writer: items 1, 3, 6 and the turn that runs and answers are a new piece (an assignment writer with the coordinator's queue, statuses and events, compared row by row with Node), and item 2 needs a thread writer that the Rust workspace does not have for this case.

Plan: that assignment writer is a slice of its own, with its own comparison against Node's `runtime.db`, before any hand-off runs. On the default build nothing changes: a hand-off is refused with a kept row, the hello lists no bots, and nothing is advertised.

## 1g. The expired-certificate test no longer needs OpenSSL 3.4

The unit test made its expired certificate with `openssl x509 -not_before/-not_after`. Now every certificate is made the plain way (works with OpenSSL 3.0 and LibreSSL), and the "past its date" case gives rustls a test-only clock (`ClientConfig::builder_with_details` with a fixed `TimeProvider`, in the test module only): the good certificate answers with a clock of today and fails with a clock eleven years on, with nothing reaching the far side. The production connector is built with `builder_with_provider`, the default clock. With the later clock changed to today the test fails ([tls-clock-defect.log](tls-clock-defect.log)); restored, `cargo test --lib bot_link` passes 13 ([tls-clock-green.log](tls-clock-green.log)). The earlier form of the test was not run red: only its way of making the certificate changed. fmt and clippy (default, all features and targets) are clean.

## 1h. The assignment writer (records only; nothing runs a turn)

`backend/rust/src/runtime_record/` writes the rows pinned Node's `RuntimeCoordinator` writes to `runtime.db` for one arriving hand-off: the root of an arriving request (`beginTurn`, runtime `begin`), a queued child (`enqueue`, `admit`), the root ending its turn (`endTurn`, waiting on the child), a queued row starting (`dispatch`: `admitted`, `started`, the root's budgets), a turn ending (`settleTurn`, `settle`, `report`, `wake`: completed or failed, `reported`, `woken`, an inbox row), the root settling once what it handed out is reported (poll replies), a stop of one conversation (`cancelDirect`) or of one hand-off (`stopHandoff`), and `held` while an earlier turn in the same conversation runs. `store.rs` is Node's schema (`runtime-store.ts`): the same three tables, indexes and `assignments_live`, `BEGIN IMMEDIATE` with savepoints for nesting, WAL, mode 0600. `schema.rs` reads and writes a row's JSON as Node's zod schema does (known keys in its order, unknown keys dropped, version 1 only, empty thread id only for a standing thread). Nothing outside tests and `examples/runtime_record.rs` calls it, no route changed, and no capability is advertised.

**What is compared.** `tests/differential/runtime-record.test.mjs` plays the same scenario through pinned Node's own `RuntimeCoordinator` (with a scripted host) and through the Rust writer (`examples/runtime_record`), then reads `assignments`, `assignment_events` and `inbox` row by row, columns and row JSON text (so key order counts), with ids and times named and nothing else changed. Eleven scenarios: a hand-off answered (poll); a notice (`notify`, nothing comes back); a failure; a failure on work no person waits on; a stall; a stop while queued; a stop while running; one hand-off stopped by its id; two hand-offs for one conversation (the second `held`); a repeated hand-off and one to the requester's own place; a hand-off after its requester ended (refused, no row). Each scenario also has to reach the event it is named for. Then: Rust starts and Node finishes, and Node starts and Rust finishes (each equal to Node alone); a restart in the middle (Node's reconcile over Rust's `running` row equals its reconcile over its own); and Rust over a `running` row Node left does nothing with it (the registry's "Node resumes a turn cut by a restart; Rust does not").

**Refusals.** Rust refuses a `runtime.db` with `PRAGMA user_version` other than 0 (Node never sets one; the per-row `version` is Node's only version), an `assignments` table with other columns, and a row that fails the schema, writing nothing (unit tests). One transaction per transition; a transaction that fails part way leaves the earlier state (unit test). A queued row is read again inside `BEGIN IMMEDIATE` and taken only if it is still `queued`, so two writers (two threads, two connections) never both start one (unit test, 20 rounds).

**Logs.** [runtime-record-red.log](runtime-record-red.log): no writer next to the binary, 0 of 15 pass (the test names the build command). [runtime-record-green.log](runtime-record-green.log): 15 pass, 0 skipped. Defects: the wake budget not counted ([runtime-record-defect.log](runtime-record-defect.log), 11 of 15 fail); the status check inside dispatch removed ([runtime-record-defect-race.log](runtime-record-defect-race.log), the two-writers test fails). Both reverted. [runtime-record-unit.log](runtime-record-unit.log): 5 unit tests pass. Regression set ([runtime-record-regression.log](runtime-record-regression.log)): 378 tests, 376 pass, 2 fail (`paired` and its parent), 0 skipped. fmt clean; clippy `-D warnings` clean for default and `--all-features --all-targets`. Fuzz target `fuzz/fuzz_targets/runtime_row.rs` (a row read is the same when read again) was not compiled or run (cargo-fuzz is not installed); the same property has a unit test.

**Not ported (gaps).** `assignmentLevel` for a chief lineage (the engine cap): a request that needs it is not recorded as Node would; `hostFaultOf` (the `fault` field on a provider failure); queue-expiry and stall windows of `tickBody`; `markDelivered` and pruning of the inbox; usage-limit parking; rooms (a target with a `groupId` is refused); `answersSender` for a room; the coordinator's in-memory stop memory (`stoppedFor`); resuming a cut turn (a user decision, left to Node). `coordinator_record.rs` was not made to share this code. The Node side of the comparison drives the coordinator class directly; the full dialer-and-acceptor path through two Node servers is not repeated.

## 1i. A link started too early and kept the workspace (found after c804a526)

`owned_read_router_holds_the_lease_and_mounts_only_reads` failed in every full run of the unit tests on 8173c8a7 (4 of 4), after passing in the run before c804a526. The task that resumes links started when the router was built and held the lease, directly and through the snapshot reader, so the workspace was not released with the routes. Now it waits until the server listens, and a task that asks a place holds the lease weakly. A first fix that missed the snapshot reader left two tests failing. After the full fix: 290 passed, 0 failed, 1 ignored in 5 of 5 runs; Clippy clean on the three feature sets; 292 differential tests over links, readiness and the phone baseline (startup ran later, in the wave-four check): 290 pass, 2 fail (`paired` and its parent), 0 skipped, `runtime-record` 15 of 15 included. macOS only. The rollback of a write whose COMMIT fails has no test of its own.
