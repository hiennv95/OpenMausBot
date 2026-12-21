# Human-assisted checks for the Rust migration gates

What a person with a phone, a second terminal and a spare hour can run today
to produce the evidence the gates "Original mobile and desktop", "Data and
rollback" and "Hosted independence" in `tasks/plan.md` ask for. It also feeds
`tasks/todo.md`: "Published mobile app", "Repeat the LAN reference-client run",
"Hosted dependency conflicts", C2 (Companion and mobile) and C3 (rollback).

Every command below exists in the Rust-migration checkout. Where a step needs
something that does not, it says **MISSING** and the item is in
[Missing tooling](#missing-tooling). A step marked **untried** composes real
pieces in a way no test or earlier record exercises; if it fails, record the
failure as the result, do not work around it.

## Rules

- Isolated fixtures only. Every directory below comes from `mktemp -d`. Never
  point `OMB_DATA_DIR`, `OMB_COMPANION_DIR`, `OMB_CONTRACT_COMPANION_DIR` or
  `HOME` at the live app or at `~/.openmausbot-companion`.
- Stop a server with Ctrl-C in its own terminal. Never kill by name, never
  delete a broad temp root (`docs/verification/README.md`, Cleanup).
- Evidence is a file you save under `$EV` (below), a copied JSON value, or a
  dated screenshot. "Looked fine" is a fail.
- Pass means every listed criterion held. Anything else is a fail, recorded
  with the observed value. A gap in the fixture is recorded as a gap, not a
  pass.

## Prerequisites

| Need | Check | Record |
|---|---|---|
| Pin | `cat verification/upstream.lock` | the revision (`0674580efe916bd6853dcaa52ec452f4b052f10b` at the time of writing) |
| Rust fixture build | `cargo build --manifest-path backend/rust/Cargo.toml --locked --release --features contract-fixture --target-dir backend/rust/target/contract-fixture` | `shasum -a 256 backend/rust/target/contract-fixture/release/omb-backend` |
| Node, pnpm | `node --version`, `pnpm --version`; install once with the frozen lockfile | versions |
| Phone | the **published** app from the store, unchanged | app name, version and build, OS version, device model; a screenshot of the store or About page |
| Android only | `adb devices`, `adb reverse --list` empty | the output |
| Designated predecessor Node binary | official OSS npm package 0.1.204 (tag `13e23f8e82a80d8d22c9dab1f092b9985a1b3555`, archive SHA-256 `21c491931bab2b7862e05c7b9fbb22056eadc925799c264ac4d7e1b6da37b0c2`, server entry SHA-256 `2b3a75951e8b51ba1edf30f57d14c64b93342079099af5794966b3d7d6c3979d`) | designated; the production-candidate rehearsal is still open |

The default build `backend/rust/target/release/omb-backend` has no fixture
routes; use only the `contract-fixture` binary here (`backend/rust/README.md`).

## Common setup

One terminal, reused for every part. Replace nothing in this block.

```sh
export EV=$(mktemp -d)                 # evidence
export ROOT=$(mktemp -d)               # scratch for every workspace and companion dir
export BIN="$PWD/backend/rust/target/contract-fixture/release/omb-backend"
export OWNER=$(node -e 'process.stdout.write(require("crypto").randomBytes(32).toString("base64url"))')
export CTL=$(node -e 'process.stdout.write(require("crypto").randomBytes(32).toString("base64url"))')   # 43 chars, companion/README.md
shasum -a 256 "$BIN" | tee "$EV/rust-binary.sha256"
```

Seed one workspace per topology and per rollback run. The seeder is the
pinned-source writer (`backend/rust/tests/fixtures/task-rollback.mjs`); it
makes bot "Fixture Starter", messages "Persisted request" and "Persisted
reply", `data-format.json` format 3, and prints a final JSON line.

```sh
seed() {   # seed <dir>
  mkdir -p "$1/tmp"
  WS="$1" node verification/with-upstream.mjs sh -c \
    'HOME="$WS" OMB_DATA_DIR="$WS" OMB_THREAD_ROWS=off node "$OMB_VERIFY_UPSTREAM_SOURCE/backend/rust/tests/fixtures/task-rollback.mjs" "$WS" seed-http "$(uuidgen)"' \
    | tail -n1 | tee "$1/seed.json"
  uuidgen > "$1/environment-id"
}
```

Save the `bot` and `active` values from `seed.json`; `/api/bots` is checked
against them.

### Launch recipes

Ports: pick one free port `P` per run; the harness owns `P` and `P+1`, the
Node Companion uses `8810` and control `8811` unless overridden.

**Pinned Node harness** (`verification/with-upstream.mjs`,
`scripts/control-omb.ts`). Foreground terminal, not `pnpm`:

```sh
OMB_VERIFY_LOOPBACK_ONLY=1 \
FAKE_CLAUDE_REPLIES='["hello from the fixture engine"]' \
node verification/with-upstream.mjs node --experimental-strip-types scripts/control-omb.ts launch
```

It prints `url`, `pid`, `dataDir`, `logPath`. Its data directory is temporary
and cannot be chosen, so it serves topology (a) only, never the rollback.
`FAKE_CLAUDE_*` values and `OMB_VERIFY_LOOPBACK_ONLY` cross into the child.
`OMB_BENCH_EGRESS_LOG` does not (`scripts/control-omb.ts` does not list it), so
the guard refuses non-loopback sockets here without writing the refused-host
log; read the server log at `logPath` instead.

**Rust fixture on a seeded workspace** (`backend/rust/src/main.rs`,
`backend/rust/src/workspace/fixture_turn.rs`):

```sh
rust() {   # rust <workspace> <port> [extra env=value ...]
  local ws=$1 port=$2; shift 2
  printf '{"type":"openmausbot:desktop-mutation-token","token":"%s"}\n' "$OWNER" | \
  env OMB_DESKTOP_PARENT=1 OMB_PORT="$port" OMB_DATA_DIR="$ws" OMB_CONTRACT_TASK_WRITES=1 \
      OMB_CONTRACT_ENGINE_NODE="$(command -v node)" \
      FAKE_CLAUDE_REPLIES='["hello from the fixture engine"]' "$@" "$BIN"
}
```

It prints `openmausbot server on http://127.0.0.1:PORT`. Owner-authorized
requests send `x-openmausbot-desktop-owner: $OWNER` and an `origin` equal to
the base URL (as `verification/packaged-switchback.mjs` does).

**Node Companion** (`companion/src/index.ts`, `companion/README.md`). The
pinned-source form, **untried** in front of both harnesses:

```sh
CD=$ROOT/companion-a; mkdir -p "$CD"
CD="$CD" P=$P CTL="$CTL" node verification/with-upstream.mjs sh -c \
  'cd "$OMB_VERIFY_UPSTREAM_SOURCE" && OMB_PORT="$P" OMB_COMPANION_DIR="$CD" OMB_COMPANION_E2E=1 OMB_CONTROL_TOKEN="$CTL" OMB_COMPANION_BONJOUR=0 node --experimental-strip-types companion/src/index.ts'
```

It prints `companion http://0.0.0.0:8810 ...` and the control URL. Control API
(loopback `127.0.0.1:8811`, header `x-openmausbot-control-token: $CTL`, no
`Origin`): `GET /state`, `POST /pairing` (201 with `code`, `token`,
`endpoints`, `e2e.descriptor`), `DELETE /devices/:id` (200 or 404).
`OMB_COMPANION_E2E=1` also creates `e2e-key.json` in `$CD`, which topology (c)
reuses.

**Rust Companion** (`backend/rust/src/fixture_companion.rs`, unix only): add
`OMB_CONTRACT_COMPANION_DIR=$CD` to `rust`. The directory must already hold a
0600 `e2e-key.json` of at most 4096 bytes, so run the Node Companion with
`OMB_COMPANION_E2E=1` on that directory once and stop it. Control routes, with
the owner headers: `POST /__contract/companion/pairing` (201, same fields as
Node, `Cache-Control: private, no-store`), `DELETE
/__contract/companion/devices/{id}` (204, 404 or 500). `OMB_CONTRACT_COMPANION_LAN=<private-IPv4>:<port>`
binds a LAN listener that admits only private and link-local peers.

**Phone transport.** Android: `adb reverse --no-rebind tcp:$PORT tcp:$PORT`
for each port the phone dials; clean up with `adb reverse --remove tcp:$PORT`
and record the empty `adb reverse --list`. LAN: run the reachability probe
first (check 1.0). iOS has no scripted transport here (**MISSING**).

**Invite.** There is no CLI that turns the JSON into the link or a QR
(**MISSING**). Build the `openmausbot://pair` link with `phonePairingLink`
from `packages/phone-protocol/src/pairing-link.ts`: `token` must match
`omb_pair_` plus 43 base64url characters, `code` is six digits, and `address`
plus `port`, `hosts`, `endpoints` and `e2e` come from the pairing response.
Open it on the phone (a link sent to the phone's own notes or messages works),
or pair by typing `host:port` and the six digits in the app.

## Part 1. Original published app, three topologies

Use the same published app build for all three topologies. For fresh pairing,
select **I already use MausBot on my computer** on the welcome screen and
capture the selected entry point. **Get MausBot Cloud** and **Sign in** are
outside this mobile check. Run the paired-workflow checks below once per
topology and record the results in the table.

| Topology | Harness | Companion | Launch |
|---|---|---|---|
| a | pinned Node (`control-omb launch`) | Node, `P` = the launch port | recipes above |
| b | Rust fixture on a seeded workspace | Node, `OMB_PORT` = the Rust port | **untried** |
| c | Rust fixture, `OMB_CONTRACT_COMPANION_DIR` set | Rust, same port | recipes above |

Setup for each topology: `seed "$ROOT/ws-$T"` for b and c, a fresh
`$ROOT/companion-$T` directory, a fresh harness. Save the server stdout to
`$EV/$T-server.log` and, for a and b, the Companion stdout to
`$EV/$T-companion.log`.

### Checks

Record, for every check, one screenshot of the phone and the saved server or
Companion output named in "Evidence".

| # | Step | Evidence | Pass |
|---|---|---|---|
| 1.0 | LAN pre-check, once per network: `python3 -m http.server 8899 --bind $LAN_IP`, open `http://$LAN_IP:8899/` in the phone browser | screenshot, terminal request line | the request line appears. If not, the LAN rows are blocked by the network (macOS firewall, Local Network permission or AP isolation), not by the product; record that |
| 1.1 | Fresh pairing: new Companion dir, request an invite, pair | invite JSON with the token and code redacted, `GET /state` (Node) saved to `$EV/$T-state-paired.json`, screenshot of the paired computer | `devices` has one entry; the app lists the computer; the token was not reusable (a second redeem is refused) |
| 1.2 | Existing pairing: stop the Companion and harness, start them again on the **same** Companion dir and the same ports | `$EV/$T-state-restart.json`, screenshot | same device id in `devices`; the app reconnects without a new invite |
| 1.3 | Chat: send "hello" to Fixture Starter | screenshot, the reply text | reply "hello from the fixture engine" appears once; no duplicate message after reconnect |
| 1.4 | Streaming: restart the harness with `FAKE_CLAUDE_RELEASE=$ROOT/gate FAKE_CLAUDE_HANG_DELTA=...` (the variables documented in the header of `server/testing/fake-claude-cli.ts`), send a message | screenshot while hanging, then after `touch $ROOT/gate` | partial text visible before the gate, completed text after |
| 1.5 | Stop: with a hanging turn from 1.4, press Stop | screenshot, then `touch $ROOT/gate` has no effect | turn ends as stopped, the later release adds no text |
| 1.6 | Approvals: restart with `OMB_CONTRACT_APPROVAL=1` (Rust) or `FAKE_CLAUDE_PERMISSION_ASKS='[{"tool_name":"Bash","input":{"command":"echo fixture-approval"}}]'`; send a message | screenshot of the card, then of the decision | card shows the command; Allow lets the turn finish; Deny leaves it undone. The Rust fixture card is fixed to `echo fixture-approval` (gap, not a pass for other tools) |
| 1.7 | Attachments: attach a photo and a small file | screenshot, and the server log line or `GET /api/bots?messages=20&tail=20` showing the attachment | upload accepted and shown. The Rust fixture has no upload route: record a 404 or error as a fail for b and c and list it under Missing tooling |
| 1.8 | Network switch: change the phone from Wi-Fi to cellular and back (or toggle the adb transport) mid-session | screenshot before and after, timestamps | session returns without re-pairing within 30 s; in-flight turn completes or fails visibly, never hangs silently |
| 1.9 | Reconnect: stop the harness for 20 s, start it again | screenshot, server log | the app shows the loss and recovers on its own |
| 1.10 | Background and locked screen: send a message that hangs (1.4), lock the phone 60 s, release the gate, unlock | screenshot after unlock | the finished reply is present once; the connection is live |
| 1.11 | Revocation: Node `DELETE /devices/:id` on the control port; Rust `DELETE /__contract/companion/devices/{id}` | HTTP status, `GET /state` after, screenshot | Node 200, Rust 204; the app shows "This phone was removed ... Pair again."; a request with the old token is refused |

For topology (a) also run the direct standalone pairing, no Companion
(`verification/mobile-standalone-baseline.test.mjs` is the reference): on the
pinned harness, `POST /api/auth/pairing` with `{"scopes":["client"]}` and an
`origin` header returns `{credential, code}`; the phone redeems the 12-character
`code`. Evidence: the response with the credential redacted, `sessions.json`
in the harness data dir (`tokenHash`, `scopes:["client"]`, mode 0600), then
`DELETE /api/auth/sessions/:id` and `GET /api/bots` returning 401. Repeat with
the default Rust candidate. The Rust HTTP differential covers code redemption
and revocation. The published app on a physical device and a deployed trusted
HTTPS origin remain required for this row.

### Repeat the LAN reference-client run

`tasks/todo.md` asks for a rerun of the run that timed out. After check 1.0
passes:

```sh
OMB_TEST_COMPANION_LAN_IP="$LAN_IP" node verification/with-upstream.mjs node --test verification/mobile-direct-baseline.test.mjs | tee "$EV/lan-reference.txt"
```

Pass: the LAN pairing case completes. If 1.0 failed, this run is expected to
time out again; record the 1.0 result as the cause and do not retry blindly.

### Result table

One row per topology and check, with the phone build and OS:

```text
topology | check | result (pass/fail/gap) | evidence file | note
```

Prior record for comparison: `verification/baselines/2026-12-14-pinned/published-android.txt`
(USB only, Android 14, all three topologies passed, with the Rust fixture 404s
on `/api/live/call`, `/api/instances`, the phone activity route, `/api/inbox`,
`/api/config`, `/api/limit-resets`). A rerun must say which of those changed.

## Part 2. Rollback: Node, Rust, predecessor Node

Goal: the same isolated workspace written by pinned Node, then Rust, then the
designated predecessor Node binary, with every phase reading back what the
previous one wrote. Gate text: `tasks/plan.md`, "Data and rollback".

```sh
export RB=$ROOT/rollback; seed "$RB/ws"
cp -R "$RB/ws" "$RB/ws.initial"     # untouched copy for diffing
```

Read-back helpers used in every phase:

```sh
snap() {   # snap <label>
  d=$EV/rollback-$1; mkdir -p "$d"
  cp "$RB/ws/data-format.json" "$RB/ws/registry.generation" "$d/" 2>/dev/null
  ls -la "$RB/ws" > "$d/ls.txt"
  shasum -a 256 "$RB/ws"/*.db "$RB/ws"/bots.json "$RB/ws"/groups.json "$RB/ws"/sessions.json > "$d/sha256.txt" 2>/dev/null
  ls "$RB/ws/openmausbot-server.lease" > "$d/lease.txt" 2>&1
  cp "$RB/ws"/decisions/*.ndjson "$d/" 2>/dev/null
}
inspect() {   # inspect <op> [title]   (pinned-Store Node reader, not the predecessor)
  WS="$RB/ws" OP=$1 TITLE=$2 node verification/with-upstream.mjs sh -c \
    'HOME="$WS" OMB_DATA_DIR="$WS" OMB_THREAD_ROWS=off node "$OMB_VERIFY_UPSTREAM_SOURCE/backend/rust/tests/fixtures/task-rollback.mjs" "$WS" "$OP" "$TITLE"' | tail -n1
}
```

`inspect` ops (`write`, `inspect-chat`, `inspect-bot-roster`,
`inspect-room-roster`, default read of `bots[0].tasks`) take the data-dir
lease, so run them only while no server holds the workspace.

Each phase has the same read-back list:

| Read-back | How | Pass |
|---|---|---|
| Format | `data-format.json` `format`, `writtenBy`, `writtenAt` | `format` is 3 in all phases; `writtenBy` names the phase's writer |
| Receipts | the `sendId` and the returned `task` from `POST /api/bots/<bot>/tasks` (`{title,sendId,select:false,approvalMode:"ask"}`); retry with the same `sendId` | retry returns 200 and the identical `task`; no second task |
| Committed messages | `GET /api/bots?messages=20&tail=20`, or `inspect inspect-chat` | "Persisted request" and "Persisted reply" present once, in order, plus every message written in an earlier phase |
| Tasks | `bots[0].tasks` order | newest first, nothing missing, nothing duplicated |
| Pending approvals | start the harness with an approval ask (1.6) and leave the card unanswered before stopping | the card is still pending after the next phase starts. **No listing route or inspector is known**: capture it from `GET /api/bots` and the screenshot of the app, and list the gap |
| Device trust | `devices.json` in the Companion dir (device id, token digest) | same ids after every phase; a device revoked in one phase stays revoked in the next |
| Config | `config.json` in the workspace, plus `sessions.json` if the standalone Node pairing was used | byte-identical across a phase that does not edit it (`shasum`) |
| Lease | `openmausbot-server.lease` | absent after a clean stop; a second harness started on the same dir while one runs is refused |

### Phase 0. Baseline

`snap p0`, `inspect ""` (default read). Evidence: `$EV/rollback-p0/`.

### Phase 1. Pinned Node writes

**MISSING**: no launcher starts Node on an existing workspace. The only
Node-on-existing-workspace path is the programmatic one in
`verification/packaged-switchback.mjs`:

```sh
node verification/with-upstream.mjs node --test verification/packaged-switchback.mjs | tee "$EV/switchback-pinned.txt"
OMB_PUBLISHED_NODE_ARCHIVE=/path/openmausbot-0.1.204.tgz node verification/with-upstream.mjs node --test verification/packaged-switchback.mjs | tee "$EV/switchback-0.1.204.txt"
```

It creates its own workspace, not `$RB/ws`, and covers tasks and receipts only
(Node write, Rust fixture observe and write, Node observe and retry, Rust
again). The archive SHA-256 is asserted to be
`21c491931bab2b7862e05c7b9fbb22056eadc925799c264ac4d7e1b6da37b0c2`. Pass:
the test passes, the lease is gone after each stop, and the diagnostics print
the Node entry SHA-256. For the manual run on `$RB/ws`, the substitute writer
is the pinned-Store process: `inspect write "Node phase 1"`, then
`snap p1`. Record that this is not a server process.

### Phase 2. Rust writes and reads

```sh
rust "$RB/ws" $P          # terminal 2, foreground
```

Then with the owner headers: `GET /api/bots?messages=20&tail=20`
(read the Node-written task), `POST /api/bots/<bot>/tasks` with a new
`sendId` (write), repeat the same POST (receipt), and a chat turn through the
fixture engine. Stop with Ctrl-C; the shutdown takes up to 8 s. `snap p2`.
Pass: the table above, with `writtenBy` changed to the Rust writer and the
phase 1 task still present.

### Phase 3. Designated predecessor Node reads and writes

Needs the binary and a launcher on `$RB/ws`: both **MISSING**. When they
exist: start the predecessor on `$RB/ws`, run the full read-back table, write
a new task with a new `sendId`, retry the phase 2 `sendId` and expect 200 with
the phase 2 `task`, stop, `snap p3`, then repeat phase 2 once more (Rust
reads the predecessor's write). Record the predecessor's version and SHA-256
separately from the pinned Node, as `tasks/plan.md` requires. Until then this
phase is **not run**, and the rollback gate stays open.

### Interruption and restart

Run on a fresh `seed "$RB/ws-int"` copy, with Rust as the victim:

| Case | Steps | Evidence | Pass |
|---|---|---|---|
| Crash during a turn | `rust` with `FAKE_CLAUDE_RELEASE=$ROOT/gate`, send a turn, `kill -KILL <pid>` (the exact pid the harness printed), restart on the same dir | `snap`, lease file, server log | restart succeeds (a stale lease is recovered, not manual removal); committed messages intact; the interrupted turn is not replayed or doubled |
| Crash after write, before checkpoint | `inspect write-uncheckpointed "T"` (exits without close), then `rust` on the dir | `-wal` file sizes, `GET /api/bots` | the task written before the exit is present once |
| Lease exclusion | start `rust` on a dir, start a second `rust` on the same dir and another port | second process stdout and exit code | the second refuses to start; the first is unaffected |
| Restart on an unclean tree | copy a running workspace with `cp -R` (a torn copy), start `rust` on it | server log | starts, or refuses with a clear message; never serves silently with lost rows. Record which |

`backend/rust/tests/workspace_lease.rs` automates the crash and lease cases for
Rust; this table is the by-hand confirmation on a workspace you can look at.

### Backup and restore (separate gate)

Not part of the rollback chain. Run:

```sh
node --experimental-strip-types scripts/verify-workspace-backup.ts | tee "$EV/backup-verify.txt"
pnpm exec vitest run server/workspace-backup-workflow.test.ts --silent=false | tee "$EV/backup-workflow.txt"
```

Both use owned fake-engine servers (`docs/verification/workspace-backups.md`).
Pass: both exit 0 and the restore leaves the old workspace under
`.backups/safety-<restore-id>/data`. Rust-side export and import are
**MISSING**.

## Part 3. Hosted independence

Gate text: observe packaged-client and backend traffic with official services
unavailable during setup, migration, normal use and failures; show no
unauthorized reporting or fallback; show legacy hosted credentials confer no
standalone access; show administrator-authorized integrations work.

### What the repo can observe

- Node servers launched with `OMB_VERIFY_LOOPBACK_ONLY=1` load
  `scripts/testing/bench-launch-block.cjs`, which refuses non-loopback sockets
  and logs `blocked host:port` lines to `OMB_BENCH_EGRESS_LOG` when that is set
  in the process's own environment (it does not cross `control-omb launch`). It
  covers Node processes only, not Rust, not the phone, not a Companion unless
  started with `node --require scripts/testing/bench-launch-block.cjs`.
- `control-omb launch` also sets `OMB_DISABLE_ANNOUNCEMENTS=1` and
  `OMB_DISABLE_MODEL_MANIFEST_FETCH=1`, and defaults `OMB_BUG_REPORT_URL` to
  the dead loopback `http://127.0.0.1:9/api/bug-reports`.
- Hosted switches that exist: `OMB_COMPANION_RELAY_URL` and
  `OMB_COMPANION_HOSTED_URL` (Companion), `OMB_PHONE_RELAY*`,
  `OMB_PHONE_PUSH*`, `OMB_PUSH_CREDENTIAL`, `OMB_COMPOSIO_BROKER_URL`,
  `OMB_COMPOSIO_BROKER_TOKEN`, `OMB_HOSTED_MODEL*`, `OMB_UPDATE_*`,
  `OMB_TELEMETRY`. Unset them for every run and `env | grep '^OMB_'` into
  `$EV/env.txt`.

### Blocking and capturing (outside the repo)

No script blocks the official services for the phone or Rust (**MISSING**).
Do it at the network, and save the capture:

1. Run the phone and the computer on a network you control. Block or null-route
   `*.openmausbot.com` (relays `relayN.`, hosted API, update, bug reports), and
   any push, broker and hosted-model hosts named in the switch list. A router
   DNS rule or a macOS `pf` table is enough; record exactly which rule.
2. Capture connection attempts from the computer for the whole run
   (`lsof -i -nP` snapshots every 5 s into `$EV/lsof-*.txt`, or a packet
   capture of the interface into `$EV/net.pcap`) and from the phone's router
   log if available.
3. Show the block works: from the computer, `curl -sS -m 5 https://relay1.openmausbot.com/`
   fails, and the router log shows the phone's attempt.

### Observation matrix

Run during Part 1 and Part 2, with the block in place from before pairing until
after revocation.

| Phase | Action | Evidence | Pass |
|---|---|---|---|
| Setup | start harness and Companion, pair the phone (check 1.1) | env.txt, lsof or pcap, server logs | pairing works on the LAN or USB route; the capture holds no accepted connection to an official host; every refused attempt is listed with host and process |
| Migration | Part 2 phase 2 start and stop | capture, server log | no outbound connection from the Rust process other than loopback and the local network |
| Normal use | checks 1.3 to 1.10 | capture | same |
| Failures | block unreachable relay at 1.8 and 1.9, restart the harness | server log lines | the app falls back only to the routes the user paired; no hidden hosted fallback; no report is sent (the bug report URL is never contacted) |
| Legacy credentials | present a hosted-style credential (a bearer from a hosted session) to the standalone harness: `GET /api/bots` with `Authorization: Bearer <value>` | status | 401 or 403 |
| Admin-authorized integrations | start with `OMB_COMPOSIO_BROKER_URL=http://127.0.0.1:<stub>` and `OMB_COMPOSIO_BROKER_TOKEN` pointing at a loopback stub you run | stub request log | the broker is reached only at the admin-set URL. No Rust path for this is known (**MISSING**) |

Write each disposition into the compatibility inventory, as `tasks/todo.md`
"Hosted dependency conflicts" requires. For relay and push used by the paired
mobile flow, the integration broker and community publishing, record whether a
standalone equivalent exists and cite the observed evidence. Record the approved
exclusion of the two hosted mobile welcome flows under hosted sign-in and cloud.

## Evidence record

Copy `$EV` somewhere durable, then fill in:

```text
Date, tester
Pin revision / Rust binary SHA-256 / predecessor binary + SHA-256 (or "not designated")
Phone model, OS, app version and build
Network (LAN, cellular, USB), block rule used
Part 1 table, Part 2 phase results, Part 3 matrix
Gaps and failures, each with its observed value
```

## Missing tooling

1. A launcher that starts the designated predecessor Node on an existing
   workspace directory. `control-omb launch` always makes a temp data dir and
   only `verification/packaged-switchback.mjs` runs Node on a chosen one,
   inside a test; `verification/mobile-topologies.mjs` (topology a) now starts
   pinned Node on a seeded workspace, but no predecessor binary or launcher
   exists.
2. Done: `verification/mobile-topologies.mjs` launches the three mobile
   topologies (`a` pinned Node + Node Companion, `b` Rust + Node Companion,
   `c` Rust + Rust Companion), each on an isolated temp workspace, with owner
   tokens over stdin or the private parent channel only. The phone-facing rows
   above still need a person with the published app.
3. Done: `verification/pairing-link.mjs` turns a Companion invite (or a
   standalone credential) into the `openmausbot://pair` link plus a terminal
   QR code with the existing `phonePairingLink` builder.
4. A Rust standalone pairing route (`/api/auth/pairing`, `/api/auth/pair`,
   `/api/auth/sessions`) for the direct pairing check.
5. Fixture gaps: attachment upload; approvals other than `echo fixture-approval`;
   `/api/live/call`, `/api/instances`, the phone activity route, `/api/inbox`,
   `/api/config`, `/api/limit-resets`; the 503 on marking a bot read while
   active.
6. A production Rust backend that serves owned-workspace routes (the default
   build has no fixture routes), with production packaging and Rust-side
   backup and restore.
7. A driver for the designated predecessor (npm 0.1.204)
   that runs it against a workspace copy with automated read-back of receipts,
   pending approvals, device trust and config, and interruption injection.
8. A workspace inspector for pending approvals and credentials; the decision
   log is the only ndjson found and no listing route is known.
9. A network-observation harness for the phone, the Rust backend and the
   packaged client with official services blocked (DNS sink or `pf` recipe,
   connection-log parser). `scripts/testing/bench-launch-block.cjs` covers Node processes only.
10. An evidence collector that hashes binaries and workspace files per phase
    and records device build and OS; `snap` above is a stand-in.
11. A network-switch and LAN helper beyond `OMB_TEST_COMPANION_LAN_IP`; the
    earlier LAN run timed out, and an independent HTTP probe on the same IP also
    did, so the cause is the network until 1.0 shows otherwise.
12. iOS device, VPN and HTTPS VPS routes, none of which has a scripted path.
