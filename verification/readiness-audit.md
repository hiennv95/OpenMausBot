# Rust migration readiness audit

Audited commit: `089e0190` (branch `codex/rust-backend-replay-baseline`). Evidence read, no tests run.
Sources: `verification/upstream-features.json` (55 groups), `verification/deviation-registry.md`, `backend/rust/tests/**`, `verification/bug-properties/{summary,differential}.log`, `verification/baselines/2026-12-17-p0/`, `tasks/todo.md`, `git log`.

PROD 0 / PROD-switch 0 / PARTIAL 18 / FIXTURE 6 / NONE 21 / EXCLUDED 2 / UNCLEAR 8 (total 55)

No group is PROD as a whole: every group's own status prose either says "remains open" or has no production claim. Sub-features that are PROD-switch (default binary, `OMB_CLAUDE_DISPATCH=1`) are named inside the PARTIAL rows.

## Three caveats that apply to many rows

1. In `conversation-writes.test.mjs:27`, `dispatchBinary = process.env.OMB_RUST_DISPATCH_BIN ?? contractBinary`. `verification/bug-properties/run.sh` does not set `OMB_RUST_DISPATCH_BIN`, so the full gate in `differential.log` ran every Claude dispatch test (send, Stop, queue, steer, ask cards, format-2, fresh dir) on the contract-fixture binary. Default-binary runs of these tests are individual runs recorded under `baselines/2026-12-17-p0/` (README, `*-green*.log`) and in commit messages. The latest dispatch tests (queued chip cancel/steer, `ce818b84`; model fill `1ed53f46`) say "release binary" in the commit or todo text only; I found no log of them in `bug-properties/`.
2. `state-sequences.test.mjs:41` spawns `contractBinary` even with `OMB_CLAUDE_DISPATCH=1`. `task-writes.test.mjs:44` and `snapshot-resume.test.mjs:16` also default to the contract binary. So everything proven only there is FIXTURE.
3. I found no document recording "desktop Gate 2 passed end to end". `baselines/2026-12-17-p0/desktop/README.md` says the Electron launch reached a chat UI on a Node-seeded directory and "Send and receive: not run, pending prod-dispatch". If Gate 2 exists elsewhere, it is not in this tree.

Latest full gate (`summary.log`, run on a5ba5e21 / b6124bac): default tests 401 pass, fixture tests 506 pass, 24 mutants killed none stale, differential 162 of 165 pass with 3 `todo` (`state-sequences` "engine dies / finishes under an open card", "second ask shows its own card": Rust does not read the engine while a card is open), desktop-readiness against the base binary 9 of 11.

## Table

| Group | Class | Evidence | Missing for PROD |
| --- | --- | --- | --- |
| desktop-bootstrap | PARTIAL | `desktop-readiness.test.mjs` "Electron's existing probe verifies the Rust child and its mounted assets", "default backend refuses unsupported layouts and forged delegation"; default binary (`OMB_RUST_BIN`). `baselines/2026-12-17-p0/desktop/` headless launch. | Packaged launch on a real install and other platforms. Missing desktop bridges (17 rows in registry) return the explicit unsupported error or are only logged. |
| workspace-access | PARTIAL | `desktop-readiness.test.mjs` workspace banner and allowlisted-write tests; standalone session tests in `mobile-standalone-baseline.test.mjs`; `standalone_sessions` Rust tests. | Standalone HTTP parity still fails (env move/link capabilities, initial cursor); hosted/member authority; full ingress. |
| workspace-storage | PARTIAL | `desktop-readiness.test.mjs:944` format-3 snapshot match, `:895` format-2 read-only then Node resumes; `wal_properties.rs`, `sqlite_version.rs`; registry rows for format-2 sends (`cb465570`, `5bdda825`). | Ordinary Node installs stay on format 2 where Rust writes only with the switch; production startup/recovery across layouts; `registry.db` mirror not refreshed by Rust; "Rust refuses to start on a save Node left unfinished" (Gap). |
| bot-registry | PARTIAL | Prose says "Rust fixture only" but the default binary serves `/api/bots` roster reads (`desktop-readiness.test.mjs:944`) and creates the first bot with the switch (`e0621530`, "a fresh data directory gets MausBot..."). Prose looks stale. | Bot create/edit/delete routes are not mounted on the default build. |
| chat-turns | PARTIAL | PROD-switch: plain send, persisted rows, Stop, crash recovery, Ask cards, queue/drain/steer/restart, queued chip cancel/steer, format 2 send (`conversation-writes.test.mjs:1998, 2062, 2220-2266, 2467-2493, 2735, 3278`; p0 README, `ce818b84`). Default: decisions/activity JSON and CSV (`audit.rs`). | Default dispatch passes no MCP servers or hook settings (registry Gap); prompt time line; multi-member round open; question card answer after Stop; Stop cost null; no Windows; real-engine acceptance; #9726 Gate. |
| conversation-branch | FIXTURE | `task-writes.test.mjs:3947` "choosing a conversation version persists its leaf" runs on the contract binary. Default has only thread selection (`conversation-writes.test.mjs:553`). | Branch routes mounted on the default build and a default-binary differential. |
| conversation-edit-and-retry | FIXTURE | `task-writes.test.mjs:4052` edit and retry, `:4406` retry automation line; contract binary. Registry: edit route "exist only under `contract-fixture`". | Edit/retry mounted by default; Bot API retry. |
| bot-api | PARTIAL | Prose: default desktop-parent backend manages keys on settled workspaces; `bot_api.rs` routes; `task-writes.test.mjs:4145` (contract binary, so I could not confirm the default). | Public ingress, remote management, execution. Confirm the default-binary key test. |
| tasks-and-threads | PARTIAL | Default: `conversation-writes.test.mjs:553` selection, `:2966, 2983, 3001` read/edit/switch on format 2 (registry Verified/Gap), `4606`-style read marks only fixture. | Task create, room tasks, archive/snooze/link on format 2, pins: fixture only (`task-writes.test.mjs`). |
| live-events | PARTIAL | `snapshot-resume.test.mjs` (contract binary); default routes `/api/events` SSE in `workspace.rs`, `sse_replay.rs`; `/api/config` live and replay compare. | Startup replay differs (engine catalog producers); reconnect and original-app acceptance. |
| mobile-direct | FIXTURE | Prose: Android 3.0.2 USB run on the Rust fixture and integrated fixture; `companion_direct.rs`, `mobile-direct-baseline.test.mjs`. | Production Companion on the default binary, LAN/VPN, iOS. |
| mobile-hosted-delivery | PARTIAL | `/api/push/activity` registration writes against pinned Node on the default release (todo "Production push activity"); `hosted-dependencies.md`. | Actual push delivery needs vendor APNs/FCM credentials; blocked by dependency, not code. |
| engine-adapters | PARTIAL | Default: `engine_member_view.rs`, `startup_catalog.rs`, `engine_status.rs`, `codex_catalog.rs`, `codex-login-startup.test.mjs`, `/api/instances` Claude snapshot (`conversation-writes.test.mjs:2789, 2797`), boot model fill (`2622, 2880`). | Claude is the only executed engine; no Codex or other execution, no live registry refresh, 11 Claude flags/MCP set missing in dispatch, tested-AI ranking is partial; ollama, openai-compat, bedrock etc. not covered. |
| skills-and-tools | UNCLEAR | Prose "Upstream evidence identified" only. `harness_mcp.rs` tests exist but I cannot tie them to skills. | Say what the Rust harness MCP actually serves. |
| community-packages | PARTIAL | Default: `desktop-readiness.test.mjs:78` BotMRR v2 preview, `:219` catalog, `:285` team preview. | Install, ZIP reimport, team/skills/routines round trips are in `task-writes.test.mjs:103, 558, 744` on the contract binary only. |
| workspace-backup | NONE | Prose "Upstream evidence identified"; no Rust source found. | Everything. |
| routines | NONE | `/api/routines` is a fixed empty answer (registry Gap, `3ad3e724`). | Everything. |
| credentials-and-sandbox | NONE | Prose evidence-identified only. `settings_credentials.rs` is read-only presence in config. | Credential workflows, sandbox, bot file boundary (#9726 Gate). |
| browser-and-computer | UNCLEAR | `harness_mcp/routes.rs` mounts browser and computer routes, desktop bridges for browser pane and local computer grant are Gaps. | Whether routes do anything beyond refusing. |
| enterprise-adapter | EXCLUDED | Disposition `enterprise-excluded`; `/api/edition` returns OSS and Enterprise routes are refused (`desktop-readiness`). | None. |
| cli-and-packaging | NONE | Only the pinned Node MCP smoke passed. | Candidate package, CLI, install and upgrade rehearsal. |
| connected-apps | NONE | `/api/connectors/*` fixed empty answers; bridge "connected apps" missing. | Everything. |
| hosted-sign-in-and-cloud | EXCLUDED | Prose: hosted-only, off in standalone; `hosted-independence.test.mjs` (default) refuses hosted settings. | None, if the exclusion decision is recorded. |
| automatic-service-requests | UNCLEAR | Decision 2026-12-14 (no telemetry); `hosted-independence.test.mjs:62` serves with non-loopback connections refused. | The network-observation denial test the prose asks for, over a full session. |
| mobile-standalone-pairing | PARTIAL | `mobile-standalone-baseline.test.mjs`, `standalone_sessions` tests; default binary typed-code redemption and revocation. | Full comparison still fails (botLink, move, cursor); trusted HTTPS; iOS. |
| community-publishing | FIXTURE | Prose: fixture preserves local export; submission needs the vendor GitHub App. | Independent publishing has no acceptance evidence. |
| webhooks | NONE | `/api/webhooks` fixed answer, `ingress.available` false. | Ingress and delivery. |
| notifications | PARTIAL | `conversation-writes.test.mjs` default binary: notification acks and inbox seen marks; `inbox-reads.test.mjs`. | Actionable items, bounded read at full disk size; `/api/inbox` 404 observed on Android. |
| media-and-voice | NONE | `/api/live/*` fixed answers; no provider code. | Everything. |
| cache-administration | NONE | Prose: worktree prototype only. | Everything. |
| performance-diagnostics | NONE | Prose: worktree prototype only. | Everything. |
| announcements | NONE | `/api/announcements` fixed empty answer. | Bundled feeds or source. |
| workspace-appearance | UNCLEAR | Prose has no evidence; `/api/brand` and `/api/themes/active` fixed answers; the banner (`desktop-readiness.test.mjs:588, 661`) may be this group. | Which routes belong here and which are real. |
| conversation-assets-and-search | PARTIAL | `search-reads.test.mjs` (default binary); attachments read routes in `companion/direct`, `settings_status.rs`. | Prose says acceptance evidence open; upload and image routes. |
| agent-memory | NONE | No Rust source found; prose evidence open. | Everything. |
| netlify-publishing | NONE | `/api/published-apps` fixed empty. | Everything. |
| standalone-network-exposure | UNCLEAR | `hosted-independence.test.mjs`; Companion LAN listener verified on macOS (todo C2b). | Tunnel replacements (custom domain, Tailscale) are untested. |
| workspace-configuration | PARTIAL | Default: `GET /api/config` matches Node for twenty fields, pause state, client/admin redaction (`settings_status.rs`, `workspace/compat.rs`, `settings_credentials.rs`). | Mutations, pause enforcement, startup publishers, runtime policies, credential workflows. |
| rooms-teams-and-delegation | FIXTURE | `task-writes.test.mjs:744-2250` room tests, contract binary. | Rooms on the default build; multi-member round is open even on Node. |
| conversation-sharing | UNCLEAR | `/api/share/import` exists in `protocol.rs`; prose only says references classified. | Whether share routes work by default. |
| compute-placement-and-moves | PARTIAL | `move-size.test.mjs` (default binary) matches Node estimate; `move-state.test.mjs`. | Paired authority, Bot Link, move, botMove; standalone descriptor differential still fails. |
| browser-extension-access | NONE | `/api/auth/extension-login` fixed answer. | Everything. |
| chat-and-local-apps | NONE | `/api/app-triggers` fixed empty. | Everything. |
| collaboration-board-and-undo | NONE | No Rust source found. | Everything. |
| usage-accounting | PARTIAL | `limit-reset-authority.test.mjs` (default binary), `/api/limit-resets` reads. | Real provider polling; client-scoped sessions refused. |
| email-integrations | NONE | Only a refusing `harness_mcp` email route. | Everything. |
| internal-agent-contracts | PARTIAL | PROD-switch: hook endpoint and agents mount match Node on the fixture (`conversation-writes.test.mjs:3050`, `claude_hook.rs`). | Every agents tool call is refused (501); phone and data servers not mounted. |
| mobile-data-boundary | FIXTURE | Prose: selected fixture paths only. | Full allowlist, production mount, published-client evidence. |
| remote-storage-flag | UNCLEAR | Proposal only ("no remote flag"); `hosted-independence.test.mjs:39` refuses hosted settings. | A recorded decision. |
| model-catalog-feeds | UNCLEAR | Proposal only; `startup_catalog.rs` covers the cache. | A recorded decision and a bundled manifest. |
| meetings | NONE | "No Rust implementation" (`inventory-audit.md`). | Everything. |
| data-workspace | NONE | Same; data MCP not mounted. | Everything. |
| skill-burgers | NONE | Same. | Everything. |
| sentinel | NONE | Same. | Everything. |
| org-library | NONE | Same; bridge "organization library" missing. | Everything. |

## Release blockers

The registry header says the switch must not be enabled while a row under "Blocks enabling" is open. All seven rows there are typed Gate, Gate Critical or Gate High; the three Risk rows and the Deliberate rows are not blockers. Six of seven look stale (row text says fixed, type still Gate).

| Row | Status | Note |
| --- | --- | --- |
| Bot reads another project's `.env` (#9726) | OPEN | No test; needs a design decision. Also open in `tasks/todo.md` "Bot file boundary". Real blocker. |
| Stop exit unknown | Stale | Row says closed. `26b67ac4`, `47241554`, `eede65f4`. Tests are in `conversation-writes.test.mjs:3264, 3272`. |
| ask-grants `trim()` U+0085 | Stale | Fixed in `0b7fba80` (ancestor of HEAD). |
| ask-grants `always` widens sandbox card | Stale | Fixed in `0b7fba80`. |
| ps cannot run, group kill on null start | Stale | Fixed in `0f3fbc70` (ancestor of HEAD). |
| Rollback after shutdown mid-turn (O4) | Stale | `0b29b50e`, `7eb863b4`; user accepted the deviation 2026-12-18. |
| `ya29.` prefix leak | Stale | `f94bf58d`. |

Release blocker count: 1 open (#9726), 6 stale rows to retype or move out of the section. Not typed Gate but serious for enabling: default dispatch passes no MCP/hook integrations (Gap), question card after Stop (Gap), three differential `todo`s on open cards, Ask-vs-Node-default approval mode is Undecided, and the gate runs dispatch tests on the fixture binary (caveat 1).

## Weakest evidence, check first

1. chat-turns: gate logs run dispatch tests on the contract binary (caveat 1); default-binary proof is scattered logs from 2026-12-17 and commit text, none for the queued-chip or model-fill tests.
2. bot-registry: status prose says fixture only, but default-binary roster reads and first-bot creation exist; I reconciled by inference.
3. bot-api: prose claims default key management, but the only test I found (`task-writes.test.mjs:4145`) uses the contract binary.
4. tasks-and-threads and conversation-branch: the boundary between default (selection, format-2 read/edit/switch) and fixture (everything else) rests on registry rows and test file defaults, not a route-by-route check of `cfg(feature = "contract-fixture")`.
5. skills-and-tools / browser-and-computer / workspace-appearance: prose is a placeholder; I could only see mounted routes, not behaviour.
