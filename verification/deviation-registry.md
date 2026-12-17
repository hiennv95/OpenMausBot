# Deviation registry: Rust port against pinned Node

**The dispatch switch (`OMB_CLAUDE_DISPATCH=1`) must not be enabled for users while a row under "Blocks enabling" is open.**

## Blocks enabling

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| Stop exit unknown: engine tree may survive a hard kill | Gate | | none yet, planned in the default-dispatch H1 rework | Guard kept; restart must kill the process group before settling. Node has no guard. | |
| Silent tool run over 20 minutes is cut | Gap | | existing test named by default-dispatch on its watchdog rework | Node extends the watchdog on any event and allows tools for 2 h. | |
| ask-grants: `trim()` lets `note.md\u0085` read as an own file (grants.rs:414) | Gate, Critical | | to add with the fix | Not merged. Fix and test first. | |
| ask-grants: `always` widens a sandbox card (asks.rs:200-213) | Gate, High | | to add with the fix | Not merged. Fix and test first. | |

| Bot reads another project's `.env` (#9726) | Gate | milind-soni/OpenMausBot#9726 | none yet | Required by the 34-bot isolation and credentials gate. Rust has no path boundary for bot files. |

| ps cannot run: group kill decided on a null start time (probe_process.rs `started`) | Gate | | to add with the fix in 535b2dbd follow-up | Blocks enabling the switch until fixed. | |
| Engine identity unreadable: dispatch refused (Node spawns with a null start) | Deliberate | | `an_engine_is_not_recorded_without_both_identity_fields` | Stricter than Node, an availability cost. | |
| EPERM from a setuid child counts as gone | Risk | | `a_group_nobody_here_can_signal_counts_as_gone` | Node does the same (engine-records.ts:228). Parity, not a fix. | |
| Startup refusal after SIGKILL during a registry write (`pending registry recovery`) | Gate | | none; the hard-kill test waits past the window | Blocks enabling. | |
| Engine survives a crash when the switch is off on restart | Gap | | none | Rust does not look for leftover engines when the switch is off. | |
| Stop on a rollback path: pinned Node cannot resume a turn Rust cut at shutdown (state-models O4) | Gate | milind-soni/OpenMausBot#8459, #7631 | state-invariants O4 test (todo) | Blocks release: the Node↔Rust↔Node rollback gate. | |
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
| Redaction of nested credentials (#9950) | Gap, High | milind-soni/OpenMausBot#9950 | `backend/rust/tests/upstream_redaction_gaps.rs` | Release blocker under zero critical or high. | |
| Output buffered in memory without a cap | Risk | | none | An uncapped runaway turn could threaten the 30 MB RSS gate. | |
| `commandAllowlist` on Bash cards | Gap | | normalisation removed in the ask-grants differential | Confirm remaining normalisation of cwd only. | |
| Question cards (`AskUserQuestion`, `ask_user`) | Gap | | Rust denies with Node's fallback text | Node shows a question card; Rust does not. | |
| Stop `turn.completed` cost | Gap | | Stop differential | Node reports 0, Rust reports null. | |

## Deliberate deviations

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| `bearer-whole-token`: a Bearer token holding another shape | Deliberate | milind-soni/OpenMausBot#9950 | `backend/rust/tests/secret_properties.rs` (`bearer_whole_token` in the Node differential), `template_privacy::credentials::tests::removes_secrets_outside_the_publication_patterns` | Rust output is Node's output with one mask over a Bearer token that holds a mask, applied after every other pass. | |
| Ask-required approval vs Node `full` default | Undecided | | `prepare.rs` (hardcoded `ApprovalMode::Ask`) | Decide whether this stays. | |
| Stricter than Node: session rule destination (#9564) | Deliberate | milind-soni/OpenMausBot#9564 | `Claude Ask-mode stays stricter than pinned Node where Node is wrong` | Rust uses `session` where Node returns `localSettings`. | |
| Stricter than Node: `ya29.` token (#9706) | Deliberate | milind-soni/OpenMausBot#9706 | same test (`google-token`) | Rust masks and refuses to save the token; Node shows it. | |
| Stricter than Node: `..` through a symlink | Deliberate | none | same test (`own-files-dotdot`) | Rust shows the card; Node auto-allows. | |
| Stricter than Node: held values masked as one span | Deliberate | | `mask_held` property tests | Node's sequential replace can leave a tail exposed. | |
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
| A fresh desktop data directory has no chat on the Rust backend | Gap | | none yet | With no `bots.json`, `data-format.json`, `registry.db` or `messages.db`, the Rust server mounts only settings and audit routes; `/api/bots` is 404 and the UI stays on "Connecting to your bots…". Rust never creates the first bot. Observed in a packaged-layout Electron launch (`verification/baselines/2026-12-17-p0/desktop/README.md`). |
| Routes the chat UI calls that the Rust backend does not serve | Gap | | none yet | With a Node-seeded data directory the chat and bot list load, but `/api/events`, `/api/routines`, `/api/notifications`, `/api/webhooks`, `/api/brand`, `/api/themes/active`, `/api/announcements`, `/api/connectors/*`, `/api/published-apps`, `/api/phones` and `/api/setup-import` answer 404 with an empty body (`chat-ui-requests.json`). |
