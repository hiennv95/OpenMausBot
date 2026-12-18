# Deviation registry: Rust port against pinned Node

**The dispatch switch (`OMB_CLAUDE_DISPATCH=1`) must not be enabled for users while a row under "Blocks enabling" is open.**

## Blocks enabling

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| Stop exit unknown: engine tree may survive a hard kill | Gate | | `Claude ends the engine a crashed backend left, like pinned Node, then takes a send` and `... then takes a stop`; `a_recorded_group_is_ended_only_while_its_leader_is_the_same_process` | Closed with the switch on: startup and Stop kill the recorded group before settling. Red/green/mutant: `orphan-green.log`, `mutant-orphan-not-killed.log`. With the switch off: `Claude ends the engine a crashed backend left when the dispatch switch is off`, `switch-off-red.log`, `switch-off-green.log`. Node has no guard. | |
| ask-grants: `trim()` lets `note.md\u0085` read as an own file (grants.rs:414) | Gate, Critical | | to add with the fix | Not merged. Fix and test first. | |
| ask-grants: `always` widens a sandbox card (asks.rs:200-213) | Gate, High | | to add with the fix | Not merged. Fix and test first. | |

| Bot reads another project's `.env` (#9726) | Gate | milind-soni/OpenMausBot#9726 | none yet | Required by the 34-bot isolation and credentials gate. Rust has no path boundary for bot files. |

| ps cannot run: group kill decided on a null start time (probe_process.rs `started`) | Gate | | to add with the fix in 535b2dbd follow-up | Blocks enabling the switch until fixed. | |
| Engine identity unreadable: dispatch refused (Node spawns with a null start) | Deliberate | | `an_engine_is_not_recorded_without_both_identity_fields` | Stricter than Node, an availability cost. | |
| EPERM from a setuid child counts as gone | Risk | | `a_group_nobody_here_can_signal_counts_as_gone` | Node does the same (engine-records.ts:228). Parity, not a fix. | |
| Rollback after shutdown mid-turn: Node does not resume a turn Rust cut (state-models O4) | Gate | milind-soni/OpenMausBot#8459, #7631 | `a turn Rust cut off by shutdown is settled as interrupted and Node does not resume it` in `backend/rust/tests/differential/state-sequences.test.mjs` | Rust now settles the turn as failed with Node's restart notice, so Node opens the data cleanly; the lost resume is the deliberate row below. Blocks release until the user accepts that row. | |
| macOS pid reuse after reboot (z3 result sat) | Risk | milind-soni/OpenMausBot#1229 | `verification/state-invariants.md` | Known limitation. | |
| U+00A0 in a Bash command is stricter than Node | Deliberate | | `a_reading_command_keeps_every_character_the_shell_reads` | Node auto-allows `cat note.md<U+00A0>`; Rust asks. | |
| A `ya29.` saved rule makes command-allowlist.json read as corrupt | Gap | | none | Fails closed; Node keeps working. | |
| Leftover #9950 shapes: `Basic …ya29` and URL passwords containing `/` keep a prefix | Gap, High | milind-soni/OpenMausBot#9950 | none | Release blocker under zero critical or high. | |
| `rust/bearer-redaction` superseded by `bearer-whole-token` | Deliberate | milind-soni/OpenMausBot#9950 | `a_bearer_token_holding_a_key_is_one_mask` | Do not merge the old branch on its own. | |
| ask-grants alone carried the ya29 prefix leak (f94bf58d), fixed in the candidate | Gate, Critical | | `upstream_redaction_gaps` | Fixed by removing the early provider pattern. | |

| Stream hold-back also holds back `ya29.` (Rust `PROVIDER_PREFIXES`) | Deliberate | | `reply.rs` tests | Node `shared/redact.ts` has no `ya29` rule, so Node streams text Rust holds back. Holds more, never less. |

## Gaps to close

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| Rust prompt lacks the `Current time when this message was sent:` line | Gap | | `Claude sends with an idle follow-up flag or Data context match pinned Node` removes the line from Node's prompt before comparing | Node prefixes every turn with it. | |
| Rust prompt prints `sharedBotFolder` and `otherThreadFiles` as canonical paths (`/private/var/...`) | Gap | | same test strips the `/private` prefix before comparing | Node prints the path as configured. `currentWorkingFolder` matches. | |
| Agents server mounted, but every agents tool call is refused as not ported | Gap | | `Claude release dispatch registers the hook endpoint like pinned Node` pins the mount's env flags and token against pinned Node | Mount, per-turn token and switches match Node on the fixture. Host facts Rust cannot read (a configured voice, research and hosting credentials, meetings, local VM runtime, cloud home, team, rooms, shared computers) are reported off. `GET /api/internal/agents` answers 501 where Node answers 200. | |
| Phone and data MCP servers not mounted | Gap | | same test asserts Node mounts `agents`, `data`, `phone` and Rust mounts `agents` | Node mounts them on a host with a USB port and an installed data engine. Rust has neither driver, so every call would be refused. | |
| A queued chip cannot be cancelled or steered on the default build | Gap, High | | none | The cancel and steer-queued routes are not mounted; the code compiles only with `contract-fixture`. Needed before enabling the switch for people who queue. | |
| A busy steer whose engine write is refused answers `queued` and drains when the running turn settles | Gap | | none (needs a closed engine input pipe) | Read from the code, not run: the claim returns to `pending` and the turn-end drain takes it. Not compared with Node. | |
| Second turn after a drain, restart or idle follow-up starts a fresh engine process | Gap | | `Claude queues a send while a turn runs and drains it afterwards like pinned Node` and `Claude restarts a running turn with a follow-up like pinned Node` compare only the last paragraph of the second prompt and reply | Node keeps the engine warm and sends only the new text; Rust resumes in a new process with the full prompt. | |
| A steer leaves the first request `requestPending: true`, as pinned Node does | Deliberate | | `Claude a plain send while a turn runs steers it like pinned Node` | Node settles only the newest request (`settleTrackedRequest`), so the request the turn started from stays pending after a steer. Rust matches rather than fixing it. | |
| Settings files' deny list reaches release dispatch only through the AskUserQuestion decision | Gap | | `a_deny_rule_that_may_cover_ask_user_keeps_ask_user_question` (builder); no differential on the release path | `discover_and_prepare` reads project, home and managed settings itself. `TurnContext.settings_deny`, `user_skills_dir` and `disabled_native_skills` stay defaulted. | |
| Quiet shell command past 2 h is cut even while it uses CPU | Gap | | none | Node also renews a silent turn whose command gains CPU time (`turn-watchdog.ts` `readCommandCpu`). | |
| Rust refuses to start on a save that Node left unfinished (`pending registry recovery`) | Gap | | none | Rust replays only its own bot-append journal. Starting Node once settles it. |
| Redaction of nested credentials (#9950) | Gap, High | milind-soni/OpenMausBot#9950 | `backend/rust/tests/upstream_redaction_gaps.rs` | Release blocker under zero critical or high. | |
| Output buffered in memory without a cap | Risk | | none | An uncapped runaway turn could threaten the 30 MB RSS gate. | |
| `commandAllowlist` on Bash cards | Gap | | normalisation removed in the ask-grants differential | Confirm remaining normalisation of cwd only. | |
| Question cards (`AskUserQuestion`, `ask_user`) | Gap | | Rust denies with Node's fallback text | Node shows a question card; Rust does not. | |
| Stop `turn.completed` cost | Gap | | Stop differential | Node reports 0, Rust reports null. | |
| Release dispatch passes no MCP or hook integrations to Claude | Gap | | `matches_the_pinned_invocation_summary_field_by_field` (builder with integrations only) | `ClaudeInvocation::build` matches the pinned argv, env, MCP set, hook settings and prompt when given integrations; `workspace/claude_dispatch/prepare.rs` passes `Integrations::default()`, so the default binary omits the agents, data and phone servers and the hook settings. Needs shared harness `Capabilities`, an agents mount env, a `data` stdio proxy and settings readers. | |

## Deliberate deviations

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| Stricter than Node: Companion headers without the token, or with an Origin | Deliberate | | `the default build honours the desktop Companion token like pinned Node` | Node serves the read as an ordinary loopback request (200); Rust answers 403. A paired phone sends the token and no Origin. | |
| Watchdog renews on every `system` frame | Deliberate | | none | Node renews only on frames that become runtime events. Waits longer, never less. | |
| `bearer-whole-token`: a Bearer token holding another shape | Deliberate | milind-soni/OpenMausBot#9950 | `backend/rust/tests/secret_properties.rs` (`bearer_whole_token` in the Node differential), `template_privacy::credentials::tests::removes_secrets_outside_the_publication_patterns` | Rust output is Node's output with one mask over a Bearer token that holds a mask, applied after every other pass. | |
| Ask-required approval vs Node `full` default | Undecided | | `prepare.rs` (hardcoded `ApprovalMode::Ask`) | Decide whether this stays. | |
| Stricter than Node: session rule destination (#9564) | Deliberate | milind-soni/OpenMausBot#9564 | `Claude Ask-mode stays stricter than pinned Node where Node is wrong` | Rust uses `session` where Node returns `localSettings`. | |
| Stricter than Node: `ya29.` token (#9706) | Deliberate | milind-soni/OpenMausBot#9706 | same test (`google-token`) | Rust masks and refuses to save the token; Node shows it. | |
| Stricter than Node: `..` through a symlink | Deliberate | none | same test (`own-files-dotdot`) | Rust shows the card; Node auto-allows. | |
| Stricter than Node: held values masked as one span | Deliberate | | `mask_held` property tests | Node's sequential replace can leave a tail exposed. | |
| Node resumes a turn cut by a restart; Rust does not | Deliberate | milind-soni/OpenMausBot#8459, #7631 | same test as the O4 row | Node resumes it through a coordinator assignment (`beginTurn`, runtime reconcile); Rust has none, so it writes the failed notice "turn interrupted — OpenMausBot restarted" and the person sends again. | |
| Upstream 330bb2d4b not adopted | Deliberate | milind-soni/OpenMausBot commit 330bb2d4b | `ask-approval.md` ("Where Rust deliberately differs") | Post-pin change lets a non-shell tool be allowed whole for the session; Rust asks. Revisit on re-pin. | |

## Desktop host bridges missing on the Rust backend

The desktop starts `omb-backend` by default (bd6a5f4a); `OMB_DESKTOP_BACKEND=node` rolls back. Decision (2026-12-17, advisor, relayed by the migration session): a missing bridge returns `OMB_RUST_BACKEND_UNSUPPORTED`, "Feature not yet on the Rust backend: <feature>.", and is not hidden. Pinning tests are in `electron/rust-server-child.node-test.mjs`.

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| Desktop bridge: trusted approval mode | Gap | | `rust bridge missing: trusted approval mode` | Changing to a trusted approval mode is rejected with the explicit error. | |
| Desktop bridge: local computer grant | Gap | | `rust bridge missing: local computer grant` | No bot is granted This computer. Logged, not shown on screen. | |
| Desktop bridge: browser pane | Gap | | `rust bridge missing: browser pane` | Pane events are not delivered to the server. Logged. | |
| Desktop bridge: cloud login handoff | Gap | | `rust bridge missing: cloud login handoff` | The request rejects with the explicit error. | |
| Desktop bridge: company models | Gap | | `rust bridge missing: company models` | Connection, policy and identity pushes reject with the explicit error. | |
| Desktop bridge: organization library | Gap | | `rust bridge missing: organization library` | Library push rejects with the explicit error. | |
| Desktop bridge: connected apps | Gap | | `rust bridge missing: connected apps` | Managed credential is not handed over. Logged. | |
| Desktop bridge: included pages | Gap | | `rust bridge missing: included pages` | Access is not handed over. Logged. | |
| Desktop bridge: included X | Gap | | `rust bridge missing: included X` | Access is not handed over. Logged. | |
| Desktop bridge: terminal link commands | Gap | | `rust bridge missing: terminal link commands` | Lending's command switch is not reported. Logged. | |
| Desktop bridge: phone link notice | Gap | | `rust bridge missing: phone link notice` | Older-phone count is not reported. Logged. | |
| Desktop bridge: phone push | Gap | | `rust bridge missing: phone push` | Push credential is not handed over. Logged. | |
| Desktop bridge: phone credential entry | Gap | | `rust bridge missing: phone credential entry` | Phone secret key is not handed over. Logged. | |
| Desktop bridge: boat sign-in | Gap | | `rust bridge missing: boat sign-in` | Store results have nowhere to go. Logged. | |
| Desktop bridge: tailnet sharing | Gap | | `rust bridge missing: tailnet sharing` | The server is not told of the share; the screen shows the existing not-listening problem, not the explicit error. | |
| Desktop bridge: app listener guard | Gap | | `rust bridge missing: app listener guard` | The server is not told which ports the app listens on. Rust has no browser egress to guard. Logged. | |
| Desktop bridge: place chat | Gap | | `rust bridge missing: place chat` | Place session and bot are not handed over. Logged. | |
| Server-initiated host requests (browser actions, boat sign-in save, phone secret save, extension sign-in renewal, library state, one-home) | Gap | | `rust bridge missing: server-initiated host requests have no channel` | Explicit error NOT met: the host never receives these. A route Rust lacks answers 404 with an empty body (`verification/baselines/2026-12-17-p0/desktop/headless-launch.log`). Needs a Rust-side error. | |
| Companion token from the desktop host is ignored by the default Rust build | Gap | | none yet | `companionToken` is read only under `contract-fixture` (`backend/rust/src/desktop.rs`). Phones reaching the desktop's server through the Node Companion are unverified. | |
| A fresh data directory: Rust creates the first bot, but the model is not filled and the chat cannot send | Gap | | `a fresh data directory gets MausBot and its greeting like pinned Node`, `Rust restarts on its own fresh data directory and keeps its bot`, `pinned Node opens a data directory first created by Rust and keeps its bot` | With `OMB_CLAUDE_DISPATCH=1` (the pinned `companion_direct` default-binary test still expects an empty workspace to mount nothing, so the default stays off), Rust writes the files pinned Node writes first (`bots.json`, `default-bot.json`, `data-format.json` format 2, `messages.db` with Node's DDL and the seeded MausBot greeting) and the chat UI loads. Not written: the other first-boot files (`always-allow-recovered`, `asked-at-filled`, `bursts.db`, `doctor-state.json`, `engine-runs/`, `events/`, `legacy-work-threads-follow-bot`, `local-apps.json`, `meetings/`, `native/`, `owner-routines.json`, `perf-timings.json`, `providers/`, `registry.db` and `registry-history.json` (Node settles them in its first seconds), `room-feed-since.json`, `runtime.db`, `sessions.json`, `thread-model-copies-cleared`, `app-docs/`, `attachments/`). Rust serves `busy: false, activity: "idle"` on this bot where a fresh Node bot omits both until it settles. A format-2 directory has the inline layout, which Rust only reads: a send answers 404 (no write routes), where Node answers 409 `provider instance "" is unavailable`. Verified with Rust on a directory Node itself had settled. | |
| Fresh installs: engine description, ranking and tested-ai fill not ported (`index.ts` `refreshUnsetModelSelections`) | Blocks enabling | | none yet | Node fills every bot with an empty `modelSelection` from the engines it finds (`registry.describe`, `rankAis`/`selectDefaultModelSelection`, one test message per candidate through `tested-ai`) and writes it. Rust serves the empty model as stored, so with Claude installed a new Rust-created bot has no model where Node's has one. Rust's refusal of an empty model (`settle_tasks`) is removed for this reason. | |
| Ordinary pinned-Node installs never reach data format 3, so Rust's settled-rows write path serves no real user | Blocks enabling | | none yet | Read from pinned Node (0.1.204), not run on any user data: `DATA_FORMAT = { writes: 2, reads: 3 }` (`server/data-format.ts:15`) so every start stamps format 2; the thread-rows mode defaults to `shadow` (`server/thread-rows-switch.ts:15`), which keeps `bots.json` and `messages.db` as the truth and mirrors threads into `registry.db` with layout `json` (`server/registry-dual.ts:291-299`); the only code that writes 3 re-stamps a folder already flipped (`server/data-format.ts:146-152`), and no start path flips an unflipped one (`docs/design/threads-in-sqlite.md` calls the flip a later release). Rust writes only on format 3 (`src/registry/write.rs:525`, `Layout::Settled`); on format 2 it reads inline and mounts no write routes, so a send answers 404. Observed: Node on a fresh dir stays format 2 after a first send and rewrites `bots.json` (task title/`lastThreadOrderAt`/`askedAt`/`cwd`/`updatedAt`, bot `mainThreadKept`) and `messages.db`. | |
| Fixed-answer shell routes the chat UI calls (`/api/routines`, `/api/webhooks`, `/api/brand`, `/api/themes/active`, `/api/announcements`, `/api/app-triggers`, `/api/connectors/connected`, `/api/connectors/catalog`, `/api/published-apps`, `/api/phones`, `/api/setup-import`, `/api/live/call`, `/api/auth/extension-login`, `/api/auth/cli-login`) | Gap | | `the chat UI's shell reads answer like pinned Node on a seeded workspace` | Rust answers Node's empty 200 bodies, compared against pinned Node on a seeded workspace; these features are not implemented, so the lists are always empty and nothing behind them runs. Only `/api/webhooks` differs: `ingress.available` is `false` (Rust has no webhook ingress; Node reports `true` and a `baseUrl`). `/api/events` and `/api/notifications` already answered 200 on a seeded workspace. | |
