# OpenMausBot Rust backend migration

Use the OpenMausBot revision in [upstream.lock](../../verification/upstream.lock) as the behavior reference. Keep each backend feature in one module with a small interface and one owner for its state. Keep wire types in the protocol boundary and make invalid domain states unrepresentable.

| Contract | Evidence |
| --- | --- |
| Community package preview | `POST /api/share/import?preview=1` accepts BotMRR v2 folder uploads, BotMRR v1 Markdown, v1 JSON packages, and Unix `openmaus.team` v1/v2 manifests. The owned workspace fixture also accepts an absolute path from the desktop folder picker and opens referenced assets within the selected directory. The [upload differential](tests/differential/desktop-readiness.test.mjs) and [folder differential](tests/differential/task-writes.test.mjs) compare these formats through both HTTP servers. Remote URL sources and newer inline JSON packages remain open. |
| BotMRR v2 personal bot installation | The owned workspace fixture accepts a single bot through `POST /api/share/import` from either an upload or a desktop folder. It preserves file provenance and app requirements, uses the configured workspace Claude model, and starts the bot with Ask. The [HTTP differential](tests/differential/task-writes.test.mjs) checks authorization, SQLite refusal, snapshot and SSE replay, a fake-engine turn, restart, and Node opening the Rust workspace. |
| Legacy team installation | The owned workspace fixture accepts `openmaus.team` v1/v2 through the same upload and desktop folder route. It commits the roster and conversation rows with a dedicated department, keeps all imported bots in Ask, and preserves the department identifier across Node switchback. The [HTTP differential](tests/differential/task-writes.test.mjs) checks a failed second insert, duplicate import naming, SSE and Node writing a new conversation. The [crash test](src/registry/write/bots.rs) opens the workspace with either implementation after each of the three publication steps. Rich department settings remain open. |
| BotMRR v2 team installation | The owned workspace fixture installs a department, bots, rooms, and their initial conversations in one recoverable operation. The [HTTP differential](tests/differential/task-writes.test.mjs) covers room membership and responders, owner authorization, failure of the second room insert, SSE, and Rust paging transcripts that Node wrote during switchback. The [crash test](src/registry/write/bots.rs) exercises both readers at four publication points. Rust starts imported bots in Ask. The fixture still needs room execution, team export, skills and routines. |
| Personal BotMRR v2 export | The owned workspace fixture serves draft, details, ZIP download, and save-to-folder routes for one installed bot with no skills or routines. Drafts use the Node-compatible index in the same workspace. The [HTTP differential](tests/differential/task-writes.test.mjs) verifies ZIP framing, manifest parity, privacy, owner authorization, folder saves, Rust restart, and Node opening and updating the saved draft during switchback. Publishing remains open. |
| Personal bot roster writes | The internal registry operation appends a batch of personal bots and Ask conversations to an owned format-3 workspace. The [registry tests](src/registry/write/bots.rs) recover interruptions on either side of the roster rename in Rust and Node, check rollback on a second-row failure, and verify that Node opens the result and writes a new conversation. |
| Standalone OSS edition | The default Rust binary uses the desktop authorization gate for `GET /api/edition`. The desktop differential checks the Node OSS response, authorization refusals and missing Enterprise-only routes even with a license environment variable set. [Desktop differential](tests/differential/desktop-readiness.test.mjs) |
| Offline community catalog | Set `OMB_COMMUNITY_CATALOG` to the local path of an `openmaus.catalog` v1 JSON snapshot. The default binary validates the file at startup and serves the existing desktop route. Snapshots may include PNG, JPEG, and WebP data URLs. The backend makes no downloads for this route. The [desktop differential](tests/differential/desktop-readiness.test.mjs) compares 500 entries with upstream and checks invalid paths, duplicate slugs, and oversized input. |
| Offline legacy team preview | On Unix, `GET /api/team-library/teams/{slug}` reads catalog-listed `openmaus.team` v1 and v2 manifests from paths relative to the snapshot directory. Manifest and directory symlinks are refused. The [desktop differential](tests/differential/desktop-readiness.test.mjs) compares the response with Node, including a v2 file written by the Node exporter. |
| Leased workspace reads in the default binary | On Unix, a desktop-parented default binary with `OMB_DATA_DIR` serves the owner's snapshot, transcript pages and SSE for a settled format-3 or unflipped format-2 workspace under its own or a delegated lease. It has no write routes, leaves the workspace files unchanged, and refuses unknown layouts, forged delegation, database symlinks and pending rollback journals without taking the lease. The [desktop differential](tests/differential/desktop-readiness.test.mjs) compares both layouts with pinned Node and has Node write afterward. |
| Desktop conversation writes in the default binary | On a settled format-3 workspace the same binary accepts the desktop owner's read marks, conversation title, pin, archive, snooze, link and message-pin edits, and notification read, read-all and clear. A read mark honours a held unread mark, saves the read cursor, reads the conversation's notifications and marks its `place-inbox.json` lines seen. Writes take the workspace lease one at a time, with at most 16 pending, and use a separate read-write `messages.db` connection that read-only workspaces never open. A format-2 workspace stays read-only. The [conversation differential](tests/differential/conversation-writes.test.mjs) compares responses, authorization refusals, both SSE frame forms, the resulting views and the inbox file bytes with pinned Node, then has Node reopen the Rust workspace, including after SIGKILL. Other thread settings, such as the model, project or approval mode, return 400 in Rust. |
| Standalone inbox reads | The same default binary serves the desktop owner's `GET /api/inbox` and `GET /api/inbox/count` from `place-inbox.json` and the open cards in `messages.db` without writing either. It lists no lines from a malformed, oversized or non-regular inbox file. The [inbox differential](tests/differential/inbox-reads.test.mjs) compares both routes with pinned Node on a workspace whose lines and question were produced by the scripted engine, plus guest, settled, stale and copied rows. Work handed on by another bot is not labelled with `workingFor` on ask rows, and paired phones get 404. |
| Conversation search | The default binary serves `GET /api/search` for the desktop owner under the same lease. It runs Node's `LIKE` scan with JavaScript lowercase rules on a separate query-only connection, one search at a time with seven queued, and stops SQLite after 30 seconds. The [search differential](tests/differential/search-reads.test.mjs) compares Node and Rust for operator, wildcard, quote, CJK, case-folding and long queries, limit spellings, thread filters, room threads, messages off the active branch and browser refusals, and checks that the workspace files are unchanged. |
| Loopback-only operation | The [macOS sandbox check](tests/differential/hosted-independence.test.mjs) runs the default binary on a workspace with all non-loopback outbound connections refused by the kernel and verifies the served routes. |
| Public HTTP reachability | The Rust binary and an isolated Node server agree on status, media type, and the public JSON body in [the HTTP differential test](tests/differential/public-health.test.mjs). |
| Desktop readiness and local identity | The existing Electron probe checks the real Rust PID. The fixture reads mounted assets and compares local session and public health with Node in [the desktop differential test](tests/differential/desktop-readiness.test.mjs). |
| Standalone client session reads | The integrated registry preserves `sessions.json`, enforces credential precedence and browser binding, and provides scoped workspace reads with live SSE revocation. Paired sessions can issue five-minute, single-use stream tickets via `POST /api/auth/stream-ticket`, with five outstanding tickets per session. Redeeming a ticket on `/api/events` does not extend the session. Standalone `POST /api/auth/logout` revokes the authenticated session, closes its streams and clears its browser cookie. Same-origin browser re-pairing commits the new session, the previous cookie’s revocation and `pairedAgainAt` together. Focused route and visibility tests cover hidden transcripts, inbox origins, billing notifications and nested computer-control details. The full [standalone HTTP differential](../../verification/mobile-standalone-baseline.test.mjs) remains the parity gate; environment move/link capabilities, hosted authority and original-app production acceptance remain open. |
| Snapshot and reconnect fixture | A Node-authored task change is delivered once and in order when Rust serves the initial snapshot and replays an event across a reconnect in [the HTTP differential test](tests/differential/snapshot-resume.test.mjs). |
| Desktop snapshot resume | The owned workspace fixture honors the React startup query `open` when it can read SQLite under the workspace lease. Selected bots get up to 200 messages, with a shared 2 MiB read budget. When a turn holds the lease, the fixture serves the existing short snapshot and the history route still serves the selected thread. The [HTTP differential](tests/differential/task-writes.test.mjs) checks this behavior and the default snapshot cache. |
| SSE replay retention | The Rust replay buffer and the TypeScript implementation agree on retained frames and resume coverage in [the replay differential test](tests/sse_replay.rs). |
| Detached workspace reads | The [Rust registry test](tests/registry.rs) compares inline JSON and SQLite-backed rosters with the upstream detached reader, including a commit still in the WAL. |
| Standalone workspace ownership | The [lease contract](tests/workspace_lease.rs) checks that Node and Rust exclude each other, and recover stale records through the same election. The tests cover live owners, interrupted Node recovery, competing Node/Rust writers and preservation of foreign or unverifiable records. |
| SQLite task rollback | The [rollback contract](tests/task_rollback.rs) crosses Node Store → Rust → Node Store on the same format-3 SQLite workspace. It creates an unselected Ask task under the Rust lease. |
| Task HTTP, SSE and rollback | The [task differential test](tests/differential/task-writes.test.mjs) compares snapshots, POST responses and bot events with Node. Node reopens the Rust workspace and writes again, then Rust reloads it and returns the same snapshot as Node. SIGTERM closes a live SSE stream and releases the lease for direct Rust restart. Node reclaims the lease left by SIGKILL. Concurrent and restarted desktop-owner retries with one `sendId` return the stored task without advancing SSE. Node and Rust can each replay the other backend’s persisted receipt. |
| Transcript paging | Rust opens a stopped Node fixture after the fake engine replies. The [HTTP differential](tests/differential/task-writes.test.mjs) compares latest, before and around pages, branch leaves, previews and thread ownership. |
| Plain-text chat fixture | The [Node/Rust differential](tests/differential/task-writes.test.mjs) runs the upstream fake engine, compares HTTP receipts and multipart replies, and checks ordered SSE replay, atomic rollback when SQLite rejects the final reply part, cancelled keys, retry across restart, and Node reopening the Rust transcript. |
| Settle a live Ask turn | The [Stop differential](tests/differential/task-writes.test.mjs) holds a fake Claude process. Authorized retries return the saved receipt while the engine is held open. A conflicting retry gets 409. The desktop owner can stop the observed turn, a stale Stop leaves its successor running, and Node reads the Rust-written cancellation and its receipt. The fixture replays Claude text deltas over SSE. The fixture commits each completed reply block before its SSE message. Success and Stop settle the existing reply and update the request and no-tool digest in one SQLite transaction. SSE sends turn completion before the digest. The successful digest carries the engine result usage and Node can read it from the same workspace. Uncommitted deltas remain transient. |
| Restore and cancel a pending desktop follow-up | The [queue differential](tests/differential/task-writes.test.mjs) reopens a plain desktop follow-up written by Node. Rust restores its queue chip, returns the original receipt, and emits the updated queue after cancellation. Cancellation erases the payload and retains the Node-compatible send ID tombstone. Cancelling a desktop follow-up requires the desktop owner capability in the fixture. |
| Queue and drain explicit desktop follow-ups | The [live differential](tests/differential/task-writes.test.mjs) queues plain messages while the fixture engine is busy, deduplicates concurrent retries, cancels one pending message, then drains two into a single turn. Rust reserves the transcript rows and their dispatch status in one SQLite transaction. Completed work retains its message receipts, and Node reads the same rows after switchback. |
| Recover queued work after a crash | The [restart differential](tests/differential/task-writes.test.mjs) kills Rust after one follow-up enters dispatch and another is queued. Rust and Node retain the uncertain request and show one review notice, including for a legacy claim with no transcript row. Rust runs the pending follow-up once on boot in the live fixture. A second restart preserves the same receipts and can take a new request. |
| Steer a live Claude queue | The [steer differential](tests/differential/task-writes.test.mjs) sends a plain desktop queue into the existing fixture turn. It compares the ordered queue IDs, SQLite transcript, SSE and retry receipts, and observes one delivery in the engine log under concurrent requests. A definite pipe refusal restores the queue. A partial write keeps its receipt out of the drain so it cannot run twice. The delayed continuation scenario keeps one logical turn even when the first native result reports zero queued turns. It checks accumulated usage, the latest process cost, and Node reopening the continued reply and digest. |
| Steer a new desktop message | The [direct steer differential](tests/differential/task-writes.test.mjs) posts `followUp: "steer"` twice with one send ID. It observes one input frame and equal receipts, checks the existing queue is preserved, and reads the persisted steered message through Node. A SQLite test verifies that a definite pipe refusal leaves one pending follow-up with a stable receipt. |
| Restart a desktop turn | The [restart differential](tests/differential/task-writes.test.mjs) uses `followUp: "restart"` to persist the follow-up before interrupting its current turn. It checks ordering with an earlier queued message, one successor under concurrent retries, and Node reopening the Rust transcript. A SQLite insert failure leaves the old turn running. |
| Paired mobile history, text send and SSE | The [mobile differential](../../verification/mobile-direct-baseline.test.mjs) compares Node and Rust using a reference phone over Noise direct transport and the existing Node Companion. It reconnects using the advertised URL and pinned host key and checks per-device route restrictions, encrypted pairing, simultaneous redemption retries, the SQLite snapshot, transcript pages and anchors, thread pinning, retry after reconnect, conflicting send IDs, SSE replay, and revocation during an active Rust stream. The fixture admits snapshot, transcript pages, text send, Stop, and SSE for an authenticated Companion. The Rust fake-engine fixture commits a completed turn atomically, so the comparison checks durable message and receipt fields while allowing the fixture to omit Node's transient `requestPending` field. |
| Stop a paired mobile Ask turn | The [mobile differential](../../verification/mobile-direct-baseline.test.mjs) compares Node, Rust behind Node Companion, and Rust behind Rust Companion. It checks device authorization, required thread selection, cancellation over Noise, SSE replay, a stale Stop after reconnect, and Node reopening the cancelled and completed requests written by Rust. |
| Queue and cancel an explicit mobile follow-up | The [mobile differential](../../verification/mobile-direct-baseline.test.mjs) checks the receipt while a turn runs, thread pinning, replay of queue changes, and rejection of cancelled send IDs after reconnect and Node switchback. In the Rust fixture, Companion can view and cancel mobile follow-ups. Rust uses opaque `phone-` queue IDs to apply the same scope after a restart. |
| Steer queued mobile text | The [mobile differential](../../verification/mobile-direct-baseline.test.mjs) verifies one engine input under concurrent requests, queue removal before message events, stable retry receipts, and Node reopening the steered transcript. A mixed mobile and desktop batch stays queued in the Rust fixture. |
| Steer a new mobile message | The [mobile differential](../../verification/mobile-direct-baseline.test.mjs) sends two concurrent `followUp: "steer"` requests under one send ID. It verifies the receipt, a single engine input, preservation of the pending queue, and the transcript after Node switchback. A definite write refusal keeps the new follow-up visible to Companion without exposing desktop queue receipts. |
| Restart a mobile turn | The [mobile differential](../../verification/mobile-direct-baseline.test.mjs) exercises `followUp: "restart"` over both Companion implementations. The new follow-up is persisted before interruption, earlier work keeps its place, and a retry after reconnect leaves the successor running. An injected SQLite failure leaves the original turn running. |
| Claude permission control | The [permission differential](tests/differential/task-writes.test.mjs) compares the engine's denial after a Node owner rejects a request with the Rust fixture's default denial. The same suite covers one-time approval by the desktop owner and paired phones through both Companion implementations, including SSE patches, concurrent decisions, and cross-thread refusals. |
| Paired mobile transcript assets | The [mobile differential](../../verification/mobile-direct-baseline.test.mjs) compares saved image bytes, full tool output, cache headers and access refusals across the same three paths. The Rust fixture caps mobile asset reads at two concurrent transfers and 1 MiB per stored JSON row. Larger assets and the released app on a physical device remain release checks. |
| Paired-device storage switchback | The [device store differential](tests/device_store.rs) reads an isolated Companion fleet created by Node, updates its grants and encryption marker with Rust, and reopens the result with Node. It covers a UTF-16 label truncated by Node, revocation, private file mode, and a failed write followed by retry. |
| Pairing registry | The [pairing differential](tests/device_store.rs) checks renewal, the shared attempt limit, expiry, replay, and a full fleet against Node. A replacement inherits the device's route restriction and starts with fresh grants. The test forces a failed write, then verifies Node can reopen and authenticate the successful Rust replacement. The [simulated clock test](src/companion/direct/origin.rs) verifies that an unused registration is removed after five minutes and only its sessions are closed. |
| Companion Noise handshake and records | The [vector tests](src/companion/tests.rs) reproduce the pinned direct and relay handshake responses and encrypted records byte for byte. The [Node interop test](tests/companion_noise.rs) loads the existing standalone host key and a device paired by Node, exchanges encrypted records and checks relay restrictions and revocation on new handshakes. |
| Companion yamux streams | The [frame and stream tests](src/companion/yamux/tests.rs) replay the pinned server-side vectors, including stream refusals and window grants. The [Node interop test](tests/companion_noise.rs) interleaves two HTTP requests in one Noise session and completes their half-closes independently. |
| Companion direct WebSocket | The [loopback test](tests/companion_direct.rs) starts the Rust binary with `OMB_CONTRACT_COMPANION_DIR` and reaches the protected HTTP origin from the reference phone. It verifies upgrade refusals, Noise rejection, encrypted GoAway, device-bound bearer checks, snapshot privacy and SSE replay. The [SQLite differential](../../verification/mobile-direct-baseline.test.mjs) also compares snapshots, transcript pages, text sends, receipts and SSE across both Companion implementations. Node then reopens the SQLite workspace and reads the native Rust send and reply. |

The Rust binary binds loopback and uses a random port unless `OMB_PORT` is set. The desktop fixture supplies an existing `environment-id`, mounts a test UI directory, and transfers a one-time desktop read capability over a private stdin pipe. It compares the health identity fields used by Electron: `app`, `pid`, and `static`. The full Node health metadata and paired sessions are outside this fixture. Electron still starts the Node backend. Production cutover requires authenticated HTTP and SSE parity, compatibility with existing SQLite data, and end-to-end checks with the original clients. Verify peak backend RAM of at most 30 MB and client-facing performance against the Node baseline on the same workloads.

The `contract-fixture` build has two loopback modes. Replay mode reads a synthetic snapshot file and takes events over stdin. Task mode (`OMB_CONTRACT_TASK_WRITES=1`) derives its snapshot from a leased `OMB_DATA_DIR`, uses the desktop owner credential from stdin, and publishes events after an unselected Ask task is saved. This fixture covers settled format-3 data, Ask bots and a snapshot of the last 20 messages in each selected thread. The separate transcript route serves pages of up to 200 SQLite messages with bounded reads. In task mode, an explicit `OMB_CONTRACT_ENGINE_NODE` and `OMB_CONTRACT_ENGINE_REPLY` also enable the plain-text experiment. Set `FAKE_CLAUDE_REPLIES` to use the same multipart test script as Node. Rust reads bounded engine output and commits a completed turn in one transaction. Set `FAKE_CLAUDE_RELEASE` to an absolute gate path to exercise live dispatch and Stop. This gated test covers an engine held before its first reply or after one completed reply block and a transient draft. The crash test kills Rust during streaming and restarts Rust directly to recover the lease, read the saved reply and replay the receipt. The Node Store then opens the same directory. Delegated desktop lease recovery, provider resume, other providers' Stop rules, digests with tool activity and secret redaction, approval, queue recovery for richer message types, and qualification against the installed Claude CLI need further contracts. The default build has no fixture routes.

Set `OMB_CONTRACT_APPROVAL=1` with `OMB_CONTRACT_ENGINE_NODE` and script the fake Claude with `FAKE_CLAUDE_PERMISSION_ASKS` to exercise a one-time Allow or Deny as the desktop owner or a paired phone. The fixture opens an interactive card for the exact `echo fixture-approval` request. Stop dismisses a waiting card, and fixture startup closes interrupted cards in SQLite. General tool policy and verification with the released mobile app remain open.

The Rust device store is a storage contract for the Companion port. Stop the Node Companion before opening the same fleet for writes. The Rust lock excludes competing Rust writers. An unreadable file returns an error so the migration can preserve the existing fleet. The contract build enables the loopback Rust Companion when `OMB_CONTRACT_COMPANION_DIR` names an isolated fleet with an existing host key. The desktop owner can start encrypted pairing through the fixture control route. The reference phone redeems the invitation through Noise and can then use health, snapshot, transcript reads, SSE, and the plain-text Ask fixture with Stop.

The default build includes the `companion-direct` feature. A desktop-parented default binary mounts the phone transport at `/v1/e2e` only when `OMB_COMPANION_DIR` names an existing standalone Companion directory, the same directory and `e2e-key.json` and `devices.json` files that Node Companion uses. A missing host key stops startup; Rust never creates one. `OMB_COMPANION_LAN` adds a listener on a private or link-local IPv4 address and admits only private peers. The desktop owner opens pairing with `POST /api/companion/pairing` and revokes a phone with `DELETE /api/companion/devices/{id}`, both under the desktop write authorization. Paired phones read the snapshot, transcript pages and assets, SSE, inbox and search with Node Companion's route refusals and scrubbing. Revocation closes the device's sessions and streams. The listener allows 64 concurrent sessions and 16 pending handshakes, and SIGTERM stops every listener. The [default-binary mobile differential](../../verification/mobile-direct-baseline.test.mjs) compares these reads with pinned Node and Node Companion. Stop Node Companion before Rust opens the same directory.

## Develop without Node

The default release build and the Rust-only tests need Rust, a C compiler and SQLite 3.54.0 or newer with its development files. `tests/sqlite_version.rs` refuses an older SQLite. On macOS the system SQLite qualifies. On Linux, where Ubuntu 24.04 ships 3.45.1, run every Cargo command through `pinned-sqlite.sh run`: it downloads the SQLite 3.54.1 source, stops unless its SHA-256 matches, builds a static library and points Cargo at it. `PINNED_SQLITE_ARCHIVE` names a local copy of the same archive instead of the download. `pinned-sqlite.sh verify` fails unless a binary has no shared SQLite and reports the pinned version and source ID through `omb-backend sqlite-version`. CI uses the same script, and a Linux package must take its binary from this build.

```sh
CARGO_BUILD_JOBS=4 backend/rust/pinned-sqlite.sh run cargo build --manifest-path backend/rust/Cargo.toml --locked --release
backend/rust/pinned-sqlite.sh verify backend/rust/target/release/omb-backend
CARGO_BUILD_JOBS=4 backend/rust/pinned-sqlite.sh run backend/rust/test-without-node.sh
```

The script skips the tests in [`tests/needs-node.txt`](tests/needs-node.txt), which run Node or read the pinned upstream tree, and stops when that list names a test that no longer exists. A line that starts with `contract-fixture` names a test that only that feature builds; it is checked when the run enables `contract-fixture` or `--all-features`. It refuses to run with `OMB_VERIFY_UPSTREAM_SOURCE` set. A new test that needs Node fails this run until it is added to the list; run those tests with the commands below.

## Run the current contracts

[`rust-toolchain.toml`](../../rust-toolchain.toml) pins the Rust version. Only a `cargo` from rustup reads it; put rustup's `cargo` before Homebrew's on `PATH`.

Run these commands from the repository root with Rust, Node 24 or newer, the repository's pnpm version, and system SQLite development files visible to `pkg-config`. The registry contract uses SQLite's JSON functions.

```sh
pnpm install --frozen-lockfile
cargo fmt --manifest-path backend/rust/Cargo.toml --check
cargo clippy --manifest-path backend/rust/Cargo.toml --locked --all-features --all-targets -- -D warnings
cargo build --manifest-path backend/rust/Cargo.toml --locked --release --features contract-fixture --target-dir backend/rust/target/contract-fixture
node verification/with-upstream.mjs bash -e -c '
  cargo test --manifest-path backend/rust/Cargo.toml --locked --release --all-features
  cargo build --manifest-path backend/rust/Cargo.toml --locked --release
  node --test verification/*.test.mjs backend/rust/tests/differential/*.test.mjs
'
```

Build the default executable after the all-features tests. Cargo builds an all-features executable for its integration tests at the same default release path.

For a quicker local HTTP pass after building both binaries, run at most three test files at a time. The task-write file runs four concurrent isolated cases and registers all cases, including those with generated names. The file limit reduces simultaneous Node startups while keeping the fixture readiness deadlines.

```sh
node verification/with-upstream.mjs bash -e -c '
  tests=(verification/*.test.mjs)
  for file in backend/rust/tests/differential/*.test.mjs; do
    [[ "$file" = */task-writes.test.mjs ]] || tests+=("$file")
  done
  node --test --test-concurrency=3 "${tests[@]}" verification/fixtures/task-writes-concurrent.mjs
'
```

Homebrew's cargo 1.99.1 strips release artifacts and fails every release build when its `rust-objcopy` is missing. Prefix the `cargo test` and `cargo build` lines above with `CARGO_PROFILE_RELEASE_STRIP=none` on such a toolchain; upstream CI cargo does not strip, so the local result matches.

The reference launcher prepares a separate OSS Git archive from the revision in the upstream lock and installs the reference dependencies from its own frozen lockfile. The HTTP tests use fresh workspace copies and run the reference server from that archive. The fake engine is controlled by the verification harness. See the [implementation plan](../../tasks/plan.md) for production acceptance and packaged client checks.

For changes to standalone pairing, session scope or startup replay, rebuild the default binary and run the standalone differential before the full suite:

```sh
cargo build --manifest-path backend/rust/Cargo.toml --locked --release
node verification/with-upstream.mjs node --test \
  --test-name-pattern="default Rust standalone typed-code" verification/mobile-standalone-baseline.test.mjs
```

To check Electron's direct child delegation and rejection of a credential relayed by its utility process, run the following in a desktop session with the pinned Electron executable:

```sh
OMB_TEST_ELECTRON_BINARY=/path/to/Electron \
  node verification/with-upstream.mjs cargo test --manifest-path backend/rust/Cargo.toml \
  --locked --test workspace_lease electron_can_delegate_directly -- --ignored --nocapture
```

To verify private stdin bootstrap and Chromium session authorization against the default Rust release binary, build it without fixture features and run:

```sh
node verification/with-upstream.mjs /path/to/Electron \
  "$PWD/backend/rust/tests/electron-desktop-session.mjs" \
  "$PWD/backend/rust/target/release/omb-backend"
```

To rehearse a switchback with a locally built pinned bundle and inventory its artifacts alongside the default Rust binary, run both checks in one reference archive.

```sh
node verification/with-upstream.mjs bash -e -c '
  node --test verification/packaged-switchback.mjs
  node verification/oss-artifact-evidence.mjs backend/rust/target/release/omb-backend
'
```

The switchback exercises a format-3 fixture. The inventory records package contents, provenance and dependency metadata for those artifacts. The release checks also require the designated predecessor binary and complete distribution and license evidence.

To repeat the switchback using the published Node 0.1.213 npm archive, use `openmausbot-0.1.213.tgz` from the npm registry. The harness checks its SHA-256 and extracts the OSS server files into a temporary directory.

```sh
OMB_PUBLISHED_NODE_ARCHIVE=/path/to/openmausbot-0.1.213.tgz \
  node verification/with-upstream.mjs node --test verification/packaged-switchback.mjs
```

With that archive the same file also hands formats 2 and 3 back and forth between Node 0.1.213 and the default release binary (`backend/rust/target/release/omb-backend`, or `OMB_RUST_RELEASE_BIN`). Node creates and writes, Rust writes, Node writes, Rust opens again, and each stop is compared with the one before for lost conversations, branches, pins, receipts, queued messages, settings, notes, paired sessions, secret-file modes and unknown fields. The Node package gets the pinned source's `node_modules` through a symlink, because the archive ships none. Evidence: [production rollback](../../verification/baselines/2026-12-22-production-rollback/README.md).

To exercise the separate IPv4 LAN listener, run the mobile differential with a private IPv4 address assigned to the test machine:

```sh
OMB_TEST_COMPANION_LAN_IP="$LAN_IP" node verification/with-upstream.mjs node --test verification/mobile-direct-baseline.test.mjs
```

The fixture binds an ephemeral port at that address and advertises it in the pairing response. The test dials the advertised Noise endpoint, verifies that desktop and pairing-control routes stay on loopback, and checks that both ports stop accepting connections after SIGTERM. Use a trusted network and a temporary fixture workspace.

## Measure loopback startup

```sh
node verification/with-upstream.mjs node backend/rust/benchmarks/loopback-health.mjs --runs 5
```

Each pair uses separate temporary workspaces with the same environment ID. The benchmark alternates run order and samples simultaneous process-tree RSS through the verified health response and 500 ms of idle. This workload measures startup only. The 30 MB release gate requires the full workloads and their mandatory helper processes.

## Measure desktop owner reads

```sh
cargo build --manifest-path backend/rust/Cargo.toml --locked --release
node verification/with-upstream.mjs node backend/rust/benchmarks/desktop-reads.mjs --runs 7 --reads 2000 --tasks 160
```

Each pair seeds one format-3 workspace with 160 conversations and serves copies of it from pinned Node and from the default Rust binary, alternating which runs first. Eight clients issue the reads concurrently, 60% snapshots and 40% transcripts, while four SSE streams stay open. Every response shape is checked against the first backend measured. The report gives latency percentiles, throughput, startup, first byte, process-tree CPU and sampled RSS. Each metric's paired difference gets a seeded 95% bootstrap interval and is classified as a confirmed regression, a confirmed improvement or inconclusive. [Apple silicon results](../../verification/baselines/2026-12-14-pinned/desktop-reads.json)

## Measure desktop static asset delivery

```sh
cargo build --manifest-path backend/rust/Cargo.toml --locked --release
node verification/with-upstream.mjs node backend/rust/benchmarks/static-assets.mjs
```

Five alternating pairs serve the same sparse 32 MiB file from isolated loopback processes. Each process serves five sequential transfers. The report includes time to receive headers, full transfer time, and sampled process-tree RSS. The differential test separately verifies the response bytes and conditional 304. This workload covers desktop asset delivery only. [Apple silicon measurement](../../verification/baselines/macos-arm64-desktop-static.json)

## Measure paired mobile snapshot reads

```sh
cargo build --manifest-path backend/rust/Cargo.toml --locked --release --features contract-fixture --target-dir backend/rust/target/contract-fixture
node verification/with-upstream.mjs node backend/rust/benchmarks/mobile-direct.mjs --runs 5 --reads 1000
```

For a Rust-to-Rust comparison, save the prior release fixture binary outside `target/` and pass it as `--rust-before /path/to/prior-binary`. Set `--tasks 160` to populate 160 conversations on one bot. The fixture retains at most one 256 KiB encoded snapshot per audience. Each workspace change or cursor advance invalidates both cached responses. [Apple silicon sample with two workspace sizes](../../verification/baselines/macos-arm64-mobile-snapshot-cache.json)

Each pair uses copies of one SQLite seed and the same number of registered phones per backend. The runner defaults to one phone and accepts `--devices 20` to measure the full device registry. Devices start encrypted by default. Use `--pairing legacy` to measure the registered phone's first encrypted connection. The runner verifies the device count and encrypted trust before and after every run. The reference sends its handshake reply before persisting encrypted trust. Rust persists encrypted trust before replying, so the report also measures time from dial to the first successful read. The measured phone reconnects after every ten successful snapshot reads. The reference uses Node Harness and Node Companion. The Rust binary handles both roles in one process. Run order alternates and every response is compared. The measurement window starts after device setup and ends after the last snapshot read.

[Apple silicon comparison with matched device counts and P-256 A/B](../../verification/baselines/macos-arm64-mobile-noise-handshake.json)

[Apple silicon measurements with identical device trust states on both backends](../../verification/baselines/macos-arm64-mobile-noise-ratchet.json)

RSS is the sum of the required process trees in one `ps` snapshot, with each PID counted once. Shared mappings can be counted in multiple processes' RSS, and sampling can miss brief peaks. The report records the largest gap between samples, latency percentiles for each run, and the peak with the driver included separately. The release gate requires the full workload suite. See the [integrated Rust Apple silicon measurement](../../verification/baselines/macos-arm64-mobile-direct-rust.json) and the [earlier Node Companion measurement](../../verification/baselines/macos-arm64-mobile-direct.json).

## Measure offline catalog memory on macOS

```sh
cargo build --manifest-path backend/rust/Cargo.toml --locked --release
node backend/rust/benchmarks/community-catalog.mjs
```

The fixture loads 1,000 entries with embedded pictures from a 1,852,611-byte file. Four clients each read the complete catalog 20 times. Then two clients concurrently preview 819,657-byte manifests. macOS `time -l` reports the backend process's peak resident size from startup through shutdown. Three Apple silicon runs recorded 18,677,760, 18,546,688, and 18,022,400 bytes.

## Measure snapshot encoding with a changing cursor

```sh
cargo test --manifest-path backend/rust/Cargo.toml --release --all-features --locked \
  benchmark_cursor_only_snapshot_encoding -- --ignored --nocapture
```

The benchmark alternates between full encoding and reuse on the same binary. Each of seven pairs encodes 1,000 snapshots with 32 bots, 20 messages per bot and a new cursor on every read. A timed response is dropped before the next read. The runner verifies byte-for-byte equality at the final cursor. The [Apple silicon results](../../verification/baselines/macos-arm64-snapshot-cursor.json) cover encoding within the process. A response still in flight keeps its original buffer and cursor.

## Measure BotMRR preview latency

```sh
cargo build --manifest-path backend/rust/Cargo.toml --locked --release
node verification/with-upstream.mjs node backend/rust/benchmarks/botmrr-preview.mjs
```

The runner sends the same 5,951-byte Node-exported team to two isolated loopback servers. It alternates request order and checks every response against Node. It measures from the HTTP request through JSON decoding, with 50 warmups and 1,000 observations per server. Median results across three macOS arm64 runs with Node 26.13.0 were 1.712 ms for Node and 0.226 ms for Rust at p50, 2.053 and 0.319 ms at p95, and 2.341 and 0.387 ms at p99. The measurements cover one warm preview workload.

```sh
cargo build --manifest-path backend/rust/Cargo.toml --locked --release --features contract-fixture --target-dir backend/rust/target/contract-fixture
node verification/with-upstream.mjs node backend/rust/benchmarks/botmrr-preview.mjs --folder
```

Folder mode presents both servers with the same 5,457-byte Node-exported team on disk. Three macOS arm64 runs with Node 26.13.0 gave a median p50 of 2.560 ms for Node and 0.443 ms for Rust, a p95 of 3.053 and 0.586 ms, and a p99 of 3.359 and 0.684 ms. The runner measures warm previews and checks the full response each time.
