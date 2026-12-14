# Independent audit: `verification/upstream-features.json` vs pinned upstream

Pinned reference: `0674580efe916bd6853dcaa52ec452f4b052f10b` (read only through `git show`, `git ls-tree`, `git grep`).
Inventory audited: `.worktrees/reads/verification/upstream-features.json` (50 rows, all `disposition: unverified`
except `enterprise-adapter` = `enterprise-excluded`). Executable check: `verification/upstream.test.mjs`.
`enterprise/` exists at the pin (`enterprise/server`, `enterprise/scripts`, `enterprise/LICENSE`) and was not analyzed.
Outbound destinations are already covered by `verification/hosted-dependencies.md`; this audit does not repeat that work.

Note: `upstream.test.mjs` already checks more than the brief says. It also requires every `BUILT_IN_DRIVERS` entry in
`server/drivers/builtIn.ts` to appear in `engine-adapters.providerDrivers` (33 drivers, all present, all `unverified`).

Severity key: **CAP** = missing capability row. **DET** = an existing row needs more detail (sources, contract or state).

---

## 1. Provider, driver and engine registrations

`BUILT_IN_DRIVERS` (server/drivers/builtIn.ts) has 33 entries, and all 33 are in `engine-adapters.providerDrivers`. No gap there.
Everything below is registered somewhere else, so no row names it:

| # | Registration (pinned file:line) | Values | Suggested row | Sev |
|---|---|---|---|---|
| 1.1 | Local Ollama probing and preset inside OpenAI-compatible: `server/drivers/ollama.ts:7-12`, `server/routes/instances.ts:37` (`findOllama`), `server/openai-compat-endpoints.ts:5,9` (added `openai-compat-*` endpoints) | ollama, added endpoints | engine-adapters | DET |
| 1.2 | OpenRouter free routing `server/drivers/openrouter-free.ts`; Claude over Bedrock `server/drivers/claude-bedrock-aws.ts`; ChatGPT-plan token `server/drivers/chatgpt-plan-*.ts` | sub-providers | engine-adapters | DET |
| 1.3 | Device sign-in providers `shared/device-sign-in.ts:10` | codex, grok, kimi, grokBuild | engine-adapters | DET |
| 1.4 | Provider key kinds `server/provider-key-check.ts:4` | 11 kinds | engine-adapters / workspace-configuration | DET |
| 1.5 | Image providers `shared/image-generation.ts:2`, `server/image-generation.ts:158` | openai, xai, gemini, openrouter, modelgo, higgsfield, custom | media-and-voice | DET |
| 1.6 | Video providers `shared/video-generation.ts:2`, `server/media-router.ts:147` | openrouter, gemini, xai, modelgo | media-and-voice | DET |
| 1.7 | TTS providers `server/tts/config.ts:9` | elevenlabs, fish, system, chatterbox, xai, gemini, openai, deepseek, cartesia | media-and-voice | DET |
| 1.8 | Live-call providers `server/live-config.ts:114-123` (`OMB_LIVE_PROVIDER`, Azure, custom, Fish `:12`). Full set is UNCONFIRMED | openai, azure, fish, custom | media-and-voice | DET |
| 1.9 | Decider backends `server/decider/types.ts:3`, `server/decider/index.ts:30` | jev, workersai, openrouter, custom, gemini | chat-turns (decider route is cited, backends are not) | DET |
| 1.10 | Meeting bot platforms `server/meetings/meetbot.ts:21,413` | meet, teams, jitsi | new `meetings` | CAP |
| 1.11 | Browser backends and engines `server/browser/backends.ts:14`, `server/browser/config.ts:43` | local, my-chrome, cdp-url, pane; agent-browser, chrome | browser-and-computer | DET |
| 1.12 | Sandbox kinds `server/bot-box/detect.ts:11`; container runtimes `server/container-computer.ts:73` | bwrap, gvisor, user, off; docker, podman, container | credentials-and-sandbox / compute-placement-and-moves | DET |
| 1.13 | Bot computer kinds `shared/bot-computers.ts:4`; remote providers `server/routes/config.ts:65`; lent platforms `server/lent-computers.ts:9` | cloud, vps, vm, local, browser, off, auto; box (Boat), vps | compute-placement-and-moves | DET |
| 1.14 | Data loaders `server/data/tools.ts:299` (DuckDB, `server/data/engine.ts:112`) | csv, tsv, parquet, json, xlsx, sqlite, folder, url, postgres, mysql, gsheet | new `data-workspace` | CAP |
| 1.15 | Password managers `server/routes/logins.ts:2-5`, `server/bot-logins.ts:220-246` | Bitwarden, Bitwarden Secrets, 1Password, TOTP | credentials-and-sandbox | DET |
| 1.16 | Brokered sandbox credentials `server/bot-box/broker-env.ts:22`; cloud key providers `server/cloud-connections.ts:59` | (lists) | credentials-and-sandbox / hosted-sign-in-and-cloud | DET |

## 2. Configuration

### 2a. `config.json` fields (`server/config.ts:274-376` appConfigSchema, `:186-215` features, `server/side-jobs.ts:19` helper, `server/config-switches.ts:20`)

No row cites `config.json` by name or lists its fields. `workspace-configuration` cites only the three config routes, not
`server/config.ts`, which is a source of `workspace-storage`. The top-level fields below appear in no row's text. Some
appear only as generic words; `features` matches only `email-integrations`, and that is a false match.

`customDomain`(only the route is cited), `signIn`, `defaultModelSelection`, `automaticRecovery`, `cacheKeepWarm`, `newBotDefaults`,
`newBots`, `cliStartup`, `treg`, `budgets`, `usageCaps`, `box`, `vps`, `vpsServers`, `opencodeGo`, `live`, `imageGen`,
`videoGen`, `everyBotRules`, `profile`, `language`, `computerName`, `context` (compactAt/autoCompact/room/replay),
`memory` (captureQuietMs/tidyHour), `threads`, `threadTitles`, `decisions.retentionDays`, `loopGuard`, `safetyFloor`,
`teammateSkills`, `maxTurnToolCalls`, `vpsIdle`, `localVm`, `features.*` (skillAuthoring, skillReview, skillReviewSteps, showToolCalls, browser,
sharedComputers, claudeUserMcp, claudeUserSkills, llmThreadTitles, smartSetupChoices, autoRecall, skillsLibrary, shareLearnedSkills,
roomMemoryCapture, parallelRoomJobs, acpPlanLines, agentsToolBridge, continueAfterLimit, savedSteps, usbPhoneTakeover,
cloudComputerAutoReplace, phonePush, skillBurger, threadTabs, suggestedReplies, promotions, pointAndAsk), `onboarding`, `browserEngine`,
`browserProfiles`, `mcpServers`, `helper`, plus provider key blocks (`mistral`, `minimax`, `cerebras`, `groq`, `greenference`, `modelgo`, `meta`,
`deepseek`, `xai`, `anthropic`, `openai`, `openrouter`). Rows do mention `openaiCompat`, `composio`, `postiz`, `tts`, `privacy`, `billing` and `instances`.

Suggestion (DET): add a `contracts.configFields` list to `workspace-configuration` and extend `upstream.test.mjs` to
compare it with the keys of `appConfigSchema`, `featureConfigSchema` and `helperStoredShape`. This works like the current
CLI and MCP checks. `docs/feature-flags.md` is the user-facing source.

### 2b. `OMB_*` environment variables

Non-test code under server, electron, companion, shared, packages, scripts, connector, relay and native reads
**513** distinct `OMB_*` names. Only **5** appear in any row: `OMB_COMPOSIO_BROKER`, `OMB_DISABLE_ANNOUNCEMENTS`,
`OMB_DISABLE_MODEL_MANIFEST_FETCH`, `OMB_SIGNIN_SMTP_URL` and `OMB_THREAD_ROWS`. Another 20 appear only in
hosted-dependencies.md. Of the 488 that no row mentions, **395** are read by product code and are not named like tests.
**206** of those 395 are also documented in docs, apps/docs or README files. The full list is in the appendix.
The most important missing ones (DET unless noted):

- Process and layout: `OMB_DATA_DIR` (`server/cli.ts:712,919`), `OMB_PORT`, `OMB_STATIC_DIR`, `OMB_RESOURCES_PATH`, `OMB_DESKTOP_PARENT`
  (`electron/main.mjs:1092`). Rows: desktop-bootstrap, cli-and-packaging, workspace-storage. No row mentions DATA_DIR or the port at all.
- Access and exposure: `OMB_PUBLIC_URL`, `OMB_LAN` (`server/cli.ts:728`), `OMB_TUNNEL_SOCKET`, `OMB_LOOPBACK_TRUST`, `OMB_SESSION_TTL_DAYS`
  (`server/sessions.ts:37`), `OMB_SESSION_MAX_DAYS`, `OMB_SIGNIN_EMAILS`/`OMB_SIGNIN_MEMBER_EMAILS` (`server/cli.ts:437,478`), `OMB_PUBLIC_IPV4`.
  Rows: workspace-access, standalone-network-exposure.
- Companion: `OMB_COMPANION_PORT/DIR/NAME/E2E/ROUTES/TAILNET_NAME/BONJOUR/RELAY_URL`, `OMB_CONTROL_PORT/TOKEN`
  (documented in `companion/README.md:119-130`). Row: mobile-direct.
- Webhooks: `OMB_WEBHOOK_PORT`, `OMB_WEBHOOK_SOCKET` (`server/index.ts:9324`), `OMB_WEBHOOK_PUBLIC_URL`. Row: webhooks.
- Licence: `OMB_LICENSE_KEY` (with `license.key`, `server/license-source.ts:13`). Row: enterprise-adapter.
- Policy and limits: `OMB_SAFETY_FLOOR` (`server/safety-floor-gate.ts:14`), `OMB_LOOP_GUARD*` (`server/host/loop-guard.ts:22,26`),
  `OMB_USAGE_CAP_*`, `OMB_UNATTENDED_TURN_MAX_*`, `OMB_ROUTINE_*` (`server/routine-run-limits.ts:3`, `routine-failure-spacing.ts:27`),
  `OMB_HANDOFF_MAX_*`, `OMB_DECISION_RETENTION_DAYS` (`server/config.ts:364`), `OMB_ATTACHMENTS_MAX_BYTES`, `OMB_BOT_MEMORY_MAX_MB`.
- Provider keys read from the environment: `OMB_OPENAI_API_KEY`, `OMB_ANTHROPIC_API_KEY`, `OMB_OPENROUTER_API_KEY`, `OMB_GROQ_API_KEY`,
  `OMB_DEEPSEEK_API_KEY`, `OMB_MODELGO_API_KEY`, `OMB_*_IMAGE_KEY`, `OMB_OPENAI_LIVE_KEY`, `OMB_TTS_KEY`, `OMB_FISH_AUDIO_API_KEY`, decider keys.
  Rows: engine-adapters, media-and-voice.
- Engine-facing internals: `OMB_HARNESS_URL` (`server/agents-turn.ts:42`), `OMB_ROOM`, `OMB_TEAM_BOARD`, `OMB_VOICE_NOTES`, `OMB_X_RESEARCH`,
  `OMB_COMPUTER_SELECTION`, `OMB_GATE_*`, `OMB_MCP_RESULT_BUDGET` (`server/bot-box/env.ts:27-59`). Row: internal-agent-contracts.
  These are a wire contract with child engines and are security-relevant.
- Sandbox: `OMB_BOT_BOX`, `OMB_PODMAN_SERVICE` (`server/bot-box/detect.ts:45`), `OMB_IMAGE`, `OMB_SERVER_IMAGE`. Row: credentials-and-sandbox.
- Cloud-only (`OMB_CLOUD_*`, `OMB_ADMIN_*`, `OMB_HOSTED_*`, `OMB_IDLE_RECLAIM`): hosted-sign-in-and-cloud should list them as hosted-only.

## 3. Durable files in the data dir, companion dir and Electron user data

No row lists durable files. `stateOwner` is free prose. The only file named precisely in the inventory is `bot-api.json`.
I found **147** literal `join(DATA_DIR|dataDir, "<name>")` targets and **~90** `*_FILE` constants. 125 of the literal targets do not
appear in any row's text, and the 17 that "match" are mostly generic-word false positives. Key uncovered state (all DET):

| File or dir (owner file:line) | Suggested row |
|---|---|
| `config.json` (`server/config.ts:518,662`) | workspace-configuration |
| `sessions.json` (`server/index.ts:682`), `environment-id` (`server/cli.ts:282`), `license.key` (`server/license-source.ts:13`) | workspace-access, enterprise-adapter |
| `messages.db` (`server/index.ts:11893`), `registry.db` (`server/registry-db.ts:15`), `runtime.db` (`server/runtime-coordinator.ts:187`), `bursts.db` (`server/burst/store.ts:72`), `groups.json`, `bots.json`, `registry-history.json`, `registry-stop.json` | workspace-storage (the data-format marker `data-format.json` `server/data-format.ts:17` is the only one implied by sources) |
| `routines.json` (`server/routines.ts:307`), `waits.json` (`server/waits.ts:186`), `routine-holds.json`, `routine-checks.json`, `check-backs.json`, `saved-steps.json`, `watch.json` (`server/host/proactive.ts:37`) | routines |
| `webhooks.json` (`server/webhooks.ts:398`), `app-triggers.json` (`server/app-triggers.ts:229`) | webhooks, chat-and-local-apps |
| `mcp-oauth.json` (`server/index.ts:1360`), `mcp-bot-servers.json`, `mcp-health.json`, `mcp-url-checks.json`, `mcp-lists/` | skills-and-tools, connected-apps |
| `skills-library/`, `imported-skills/`, `skill-state/`, `workspace-skills/`, `teammate-skills/`, `department-skills.json`, `skill-review*.json`, `skill-burger-*` | skills-and-tools |
| `memory-journal/`, `memory-upkeep.json`, `memory-capture-pending.json`, `team-memory.json`, `profile-learned.json` | agent-memory |
| `phones.json` (`server/host/phones.ts:63`), `push-devices.json`, `phone-relay-key.json`, `phone-relay-phones.json` (`server/phone-relay.ts:34-35`); Companion `devices.json` (`companion/src/devices.ts:59`), `e2e-key.json` (`companion/src/e2e/config.ts:56`) | mobile-direct, mobile-hosted-delivery |
| `board.json`, `conversation-shares.json` (`server/host/conversation-shares.ts:15`), `local-apps.json`, `published-pages.json`, `owner-pages/`, `themes/`, `brand.json` | respective rows |
| `tunnel-account.json` (`server/tunnel.ts:37`), `caddy/`, `tailscale-serve.marker`, `listen-url.json`, `network-connectors.json` | standalone-network-exposure |
| `attachments/`, `attachment-originals/`, `attachment-names.key`, `tool-results/`, `checkpoints/` | conversation-assets-and-search |
| `limit-holds.json`, `limit-failovers.json`, `usage/`, `spend alerts.json` | usage-accounting |
| `meetings/` (`server/meetings/manager.ts:87`), DuckDB `duckdb-extensions/` | new rows (see §5) |
| Electron: `profiles.json`, `place-sessions.json`, `places-seen.json`, `always-on-home.json` (`electron/*.mjs`), `.openmausbot-server-child` lease | desktop-bootstrap |
| Sentinel `issues.jsonl`, `state.json` (`server/sentinel/store.ts:9-10`, outside the data dir) | cli-and-packaging or new `sentinel` |

Suggestion: add a `durableFiles` field (name, owner, row) and a check that greps `*_FILE` constants and `join(DATA_DIR, "...")` literals.

## 4. Route-owning modules outside `server/routes`

Python scan of `ROUTES.push/unshift` in `server/index.ts` (14,694 lines). 136 pushed handlers were found. 20 resolve to
modules that are not in any row's `sources`. Modules that only wrap a cited `server/routes/*` factory are DET at most:
`host/phones.ts`, `host/share.ts`, `host/thread-pages-host.ts`, `host/bot-link-host.ts`, `pages/service.ts`, `cloud-connections-host.ts`, `board/wiring.ts`, `saved-steps/saved-steps.ts`.
The following modules own their HTTP handlers and are cited by no row:

| Module:line | What | Suggested row | Sev |
|---|---|---|---|
| `server/data/routes.ts:78` (pushed `index.ts:12296`) | DuckDB data viewer and API | new `data-workspace` | CAP |
| `server/skill-burger/routes.ts:126`, `runs.ts:115` (pushed `index.ts:11862`) | Skill Burgers | new `skill-burgers` or skills-and-tools | CAP |
| `server/meetings/routes.ts:58` via `server/host/meetings-host.ts:111` (`meetingsHost.internal`, `index.ts:12797`) | meeting bot | new `meetings` | CAP |
| `server/email-draft-card.ts:313`, `server/draft-block.ts:49` (`index.ts:11862`) | email-draft and draft-block cards | email-integrations, chat-turns | DET |
| `server/github/git-credential.ts:48` (`index.ts:11981`) | git credential helper endpoint | connected-apps or credentials-and-sandbox | DET (security) |
| `server/bot-logins.ts:220-246` | Bitwarden route deps | credentials-and-sandbox | DET |
| `server/app-trigger-host.ts:110` (`index.ts:9315`) | app trigger routes | chat-and-local-apps | DET |
| `server/host/access-requests.ts:69` (`index.ts:11926`) | access requests | workspace-access | DET |
| `server/host/team-presence-host.ts:90`, `server/host/team-away-host.ts` (`index.ts:11979`) | team presence/away | rooms-teams-and-delegation | DET |
| `server/boat-sign-in-host.ts` (`index.ts:1469`) | "Sign in with Boat" (third-party computer provider) | compute-placement-and-moves | DET |
| `server/cloud-move-http.ts:8` (inline `index.ts:12599`), `server/team-move-in.ts:205`, `server/cloud-send-*.ts` route functions | Cloud moves | hosted-sign-in-and-cloud / compute-placement-and-moves | DET |
| `server/internal-reactions.ts:8` (`index.ts:11890`) | internal reaction routes | internal-agent-contracts | DET |
| `server/places/place-proxy.ts:568` | place proxy route | compute-placement-and-moves | DET (UNCONFIRMED where it is mounted) |

## 5. Documented user workflows with no row

Only 10 of the ~110 user docs (docs/*.md not under plans/design/requirements/specs/verification, plus apps/docs/content) are cited by any row.
Workflows that no row covers:

| Doc | Capability | Suggested | Sev |
|---|---|---|---|
| `docs/meeting-notes.md` | bot joins Meet/Teams/Jitsi, posts notes | new `meetings` | CAP |
| `docs/verification/data.md`, `server/data/*` | DuckDB data viewer, sheets, charts | new `data-workspace` | CAP |
| Skill Burgers (`features.skillBurger`, `server/skill-burger/*`, `shared/skill-burger/*`) | scripted multi-step skills | new `skill-burgers` | CAP |
| `docs/sentinel.md`, `server/sentinel/*` | opt-in health scanner (the CLI verb is in contracts; the behaviour is not) | new `sentinel` or cli-and-packaging | CAP |
| `docs/org-library.md`, `docs/desktop-library.md` (`electron/org-library.mjs:42,130`, `server/org-library.ts:320`) | organization library catalog | new `org-library` (hosted dependency) | CAP |
| `docs/team-incidents.md` (`server/incidents.ts:10`) | failure incidents to Chief of Staff | rooms-teams-and-delegation | DET |
| `getting-started/move-from-grok-bot.mdx` (`server/grok-local.ts`, `grok-history.ts`, `grok-link.ts`) | Grok Bot migration (only `routes/setup-import.ts` is cited) | bot-registry | DET |
| `docs/localization*.md`; config `language` | shipped translations and server text | new `localization` or live-events | DET |
| `docs/desktop-chat-links.md` (`openmausbot://`), `docs/linux-desktop.md`, `docs/multi-device.md` | desktop deep links, Linux desktop, multi-device | desktop-bootstrap | DET |
| `docs/phone-web-app.md` | installable phone web app (PWA) | mobile-standalone-pairing | DET |
| `docs/agents-tool-bridge.md`, `docs/tool-selection.md` | find_tool/use_tool bridge | skills-and-tools | DET |
| `docs/approval-levels.md`, safety floor, loop guard, command allowlist (`command-allowlist.json`, `server/index.ts:732`) | approval policy | credentials-and-sandbox | DET |
| `docs/bot-box.md`, `docs/bitwarden.md` | sandbox and password managers | credentials-and-sandbox | DET |
| `apps/docs/.../computers/{local-vm,local-computer,lend-to-your-server,byo-vps}.mdx` | local VM, lending a computer, BYO VPS as a computer | compute-placement-and-moves | DET |
| `docs/decision-model.md` | decider | chat-turns | DET |
| `docs/image-generation.md`, `docs/video-generation.md` | providers and caps | media-and-voice | DET |
| `docs/runtime-contract.md` (`server/runtime/*`, `runtime.db`) | delegation job runtime | rooms-teams-and-delegation | DET |
| `docs/proactive-routines.md`, `docs/routine-schedules.md` | proactive watch | routines | DET |
| `self-hosting/redundancy.mdx`, `data-and-backups.mdx` | standby recipe and data-folder layout | workspace-backup / workspace-storage | DET |
| `self-hosting/connected-servers.mdx`, `connector/` (Apache-2.0, `connector/package.json:6`) | Server-plan connector | hosted-sign-in-and-cloud (needs an explicit disposition) | DET |
| `docs/phone-relay-server.md`, `relay/` source | relay server source exists in OSS tree | mobile-hosted-delivery: cite `relay/src` and record whether operators can self-host it (UNCONFIRMED) | DET |

## 6. Implausible sources and evidence claims

Sources that do not fit the row's behaviour (DET):
- `email-integrations` cites `server/routes/logins.ts`, which handles saved website logins, Bitwarden, 1Password and TOTP (`logins.ts:1-6`). It belongs in credentials-and-sandbox.
- `bot-registry` cites `server/routes/channels.ts`, which is the room and channel message queue and room tasks. It belongs in chat-turns or rooms-teams-and-delegation.
- `mobile-direct` cites test and tool modules as production sources: `companion/src/e2e/gen-vectors.ts`, `companion/src/e2e/interop-server.ts`.
- `workspace-appearance` cites 30+ `open-bot-avatar/**` renderer files, including shaders. This looks like it exists to satisfy the coverage test. Plausible but thin.
- Core module not cited while its test is cited: `agent-memory` cites `server/memory-store.test.ts` but not `memory-store.ts`. `conversation-sharing` cites `host/conversation-shares.test.ts` but not `host/conversation-shares.ts`.
- Core owners missing: `routines` lacks `server/routines.ts` and `server/waits.ts`. `webhooks` lacks `server/webhooks.ts` and `webhook-ingress.ts`. `workspace-access` lacks `server/sessions.ts`. `rooms-teams-and-delegation` lacks `server/runtime/*`. `credentials-and-sandbox` lacks `server/bot-box/*`.
- Rows whose own status text names files their sources leave out:
  - `automatic-service-requests` names `shared/privacy.ts` but does not cite it, or `server/update-check.ts` or `server/devs-report-send.ts`.
  - `model-catalog-feeds` describes models.dev but does not cite `server/model-catalog/catalog.ts`.
  - `announcements` lacks `server/announcements/remote-file.ts` and `prompts.ts`.
  - `connected-apps` lacks `electron/managed-composio.mjs`.
  - `hosted-sign-in-and-cloud` lacks `electron/cloud-account.mjs`.
- `workspace-storage.referenceEvidence` includes `backend/rust/src/workspace/projection.rs`, which is a source file and not evidence.

Evidence claims: no row claims production. Every disposition is `unverified`, and status texts say "remain open".
**12 rows state Rust or fixture results with no `referenceEvidence`, so those claims cannot be traced:**
chat-turns, conversation-branch, conversation-edit-and-retry, bot-api, bot-registry, tasks-and-threads, live-events,
community-packages, cli-and-packaging ("Pinned packaged MCP smoke passed"), cache-administration, performance-diagnostics and
announcements ("Worktree prototype preserved"). `acceptanceTests` everywhere are pinned upstream Node tests, not candidate tests.

## 7. Named areas

- Skills: `skills-and-tools` exists (DET). It lacks the learned-skill and review modules (`server/skill-learn.ts`, `skill-review.ts`),
  `skill-library.ts`, `imported-skills.ts`, `department-skills.ts`, teammate skills, Claude user skills (`features.claudeUserSkills`) and native skills.
- Plugins: only `server/plugin-folder.ts` is cited. MCP sign-in and the plugin catalog are UI-only beyond that (UNCONFIRMED). Bot-browser
  Chrome extensions (`server/browser/extensions.ts`) are not covered by `browser-extension-access` (DET).
- BotMRR and community packages: covered by `community-packages` (v1 fixture `shared/package-fixtures/legacy-botmrr.v1.md`,
  `shared/package-format.ts:771` accepts v1 and v2). The org library is missing (§5).
- Teams: covered by `rooms-teams-and-delegation` and `community-packages`. Gaps are runtime, incidents and presence (DET).
- Routines: the row exists. Core modules are missing (§6).
- MCP server mode: covered. `cli-and-packaging` cites `scripts/mcp-server.ts` and the stdio-tool contract is enforced. Engine-side
  `own-mcp-http` is in `skills-and-tools`.
- ACP: client drivers are covered through `providerDrivers` (`server/drivers/acp/*`). I found no ACP server mode at the pin: `git grep` for
  `AgentSideConnection|acp-server|runAcpServer|serveAcp` hit only driver files.

## Counts

| Category | CAP | DET |
|---|---|---|
| 1 Registries | 2 (meetings, data) | 14 |
| 2 Config | 0 | config.json: ~50 top-level fields + 30 `features.*` unlisted; OMB_*: 395 product vars unmentioned (206 documented) |
| 3 Durable files | 0 | ~125 literal targets + most `*_FILE` constants unlisted |
| 4 Route modules | 3 (data, skill-burger, meetings) | 11 |
| 5 Docs workflows | 5 (meetings, data, skill-burgers, sentinel, org-library) | 16 |
| 6 Sources and evidence | 0 | 15 source issues; 12 rows with untraceable evidence; 0 production overclaims |
| 7 Named areas | 0 new | skills, plugins/extensions, routines DET |

Distinct new rows proposed: `meetings`, `data-workspace`, `skill-burgers`, `sentinel`, `org-library` (5).

## Appendix A: OMB_* variables read by product code and mentioned by no row (395)

`name | documented? | first product reader`

- `OMB_ACP_LIMIT_QUIET_MS` | - | server/drivers/acp/quiet-status.ts:13
- `OMB_ACP_NO_SIGNS_STOP_MS` | - | server/drivers/acp/quiet-status.ts:331
- `OMB_ACP_PLAN_LINES` | doc | server/drivers/acp/session-reports.ts:79
- `OMB_ACP_QUIET_NOTICE_MS` | doc | server/drivers/acp/quiet-status.ts:29
- `OMB_ACP_QUIET_TICK_MS` | doc | server/drivers/acp/quiet-status.ts:31
- `OMB_ACP_SESSION_IDLE_` | - | server/drivers/session-idle.ts:64
- `OMB_ACP_SHARED_RECYCLE_MS` | doc | server/drivers/acp/core.ts:451
- `OMB_ADB_PATH` | - | electron/android-device.mjs:43
- `OMB_ADMIN_` | doc | server/request-auth.ts:96
- `OMB_ADMIN_MEMBERSHIP` | doc | server/cloud-home.ts:93
- `OMB_ADMIN_WORKSPACE` | doc | server/cloud-home.ts:93
- `OMB_AGENTS_DEFER_TOOLS` | - | server/bot-box/env.ts:31
- `OMB_AGENTS_TOOL_BRIDGE` | doc | server/agents-bridge-switch.ts:25
- `OMB_AGENT_BROWSER_PATH` | doc | server/browser-engine.ts:325
- `OMB_AGY_RUNTIMES` | - | server/drivers/antigravity-processes.ts:79
- `OMB_AGY_STOP` | - | server/drivers/antigravity-processes.ts:86
- `OMB_AI_CHECKS` | doc | server/tested-ai.ts:60
- `OMB_ANTHROPIC_API_KEY` | doc | electron/diagnostics.mjs:16
- `OMB_ANTHROPIC_API_URL` | - | electron/diagnostics.mjs:17
- `OMB_ANTIGRAVITY_NATIVE_CLI` | doc | server/cloud-home-start.ts:42
- `OMB_APP_HOSTING` | - | server/agents-turn.ts:60
- `OMB_APP_VERSION` | - | companion/src/index.ts:180
- `OMB_ARG_` | - | server/bot-box/env.ts:44
- `OMB_ATTACHMENTS_MAX_BYTES` | doc | server/attachments.ts:31
- `OMB_AZURE_OPENAI_LIVE_DEPLOYMENT` | doc | server/live-config.ts:121
- `OMB_AZURE_OPENAI_LIVE_ENDPOINT` | doc | server/live-config.ts:120
- `OMB_BACKGROUND_TEXT_MAX` | - | server/cloud-home-start.ts:80
- `OMB_BOARD_TIME_SCALE` | doc | server/board/wiring.ts:50
- `OMB_BOAT_API` | doc | electron/diagnostics.mjs:52
- `OMB_BOAT_SIGN_IN` | - | electron/boat-sign-in-store.d.mts:2
- `OMB_BODY` | - | server/safety-floor.ts:60
- `OMB_BOTS_FULL_SAVE` | - | server/registry-store.ts:102
- `OMB_BOTS_SAVE_CHECK` | doc | server/registry-store.ts:104
- `OMB_BOT_BOX` | doc | server/bot-box/box-check.ts:28
- `OMB_BOT_ID` | doc | server/agents-turn.ts:43
- `OMB_BOT_MEMORY_MAX_MB` | doc | server/bot-memory-cap.ts:3
- `OMB_BOX_CANARY` | - | server/bot-box/self-check.ts:98
- `OMB_BOX_PROBE` | - | server/bot-box/box-probe.ts:13
- `OMB_BOX_SELF_CHECK_MUTATE` | doc | server/bot-box/boot.ts:19
- `OMB_BRAND_FILE` | - | server/brand.ts:56
- `OMB_BROWSER_CGROUP` | - | server/browser/memory-cgroup.ts:21
- `OMB_BROWSER_CONNECTION` | - | electron/diagnostics.mjs:50
- `OMB_BROWSER_HOLD_IDLE_MS` | - | server/browser/hold.ts:14
- `OMB_BROWSER_IDLE_HANDOVER_MS` | - | server/index.ts:5545
- `OMB_BROWSER_LANG` | doc | server/browser/chrome/launcher.ts:58
- `OMB_BROWSER_LEGACY_SHELL` | doc | server/browser/chrome/launcher.ts:3
- `OMB_BROWSER_MAX_RUNNING` | doc | server/browser-room.ts:43
- `OMB_BROWSER_MEMORY_MAX` | - | server/browser/memory-cgroup.ts:7
- `OMB_BROWSER_PROFILE` | - | server/bot-box/env.ts:41
- `OMB_BROWSER_SANDBOX` | doc | server/browser/chrome/host-setup.ts:9
- `OMB_BROWSER_SCREEN` | doc | server/browser/chrome/wrapper.ts:216
- `OMB_BROWSER_TIMEZONE` | doc | server/browser/chrome/wrapper.ts:268
- `OMB_BROWSER_TIMING` | - | server/browser-runtime.ts:86
- `OMB_BURST_PART_MAX_RESTARTS` | doc | server/burst/manager.ts:22
- `OMB_CACHE_CAP_APP` | doc | server/cache-sweep/limits.ts:35
- `OMB_CACHE_CAP_TOOLS` | doc | server/cache-sweep/limits.ts:34
- `OMB_CACHE_ROOT` | doc | server/bot-box/tool-caches.ts:1
- `OMB_CACHE_SWEEP` | doc | server/cache-sweep/limits.ts:32
- `OMB_CADDY_PATH` | - | server/caddy.ts:29
- `OMB_CARTESIA_API_KEY` | - | electron/diagnostics.mjs:29
- `OMB_CHECKPOINT_GIT_MAX` | - | server/job-slots.ts:97
- `OMB_CHIEF_INCIDENT_TURNS_PER_HOUR` | doc | server/host/chief-notices.ts:55
- `OMB_CHIEF_OF_STAFF` | - | server/bot-box/env.ts:29
- `OMB_CHROME_PATH` | doc | server/browser/chrome/launcher.ts:33
- `OMB_CLAUDE_AUTOCOMPACT` | doc | server/drivers/claude.ts:179
- `OMB_CLAUDE_INHERIT_USER_CONFIG` | doc | server/agents-bridge-switch.ts:221
- `OMB_CLAUDE_SESSION_IDLE_` | - | server/drivers/session-idle.ts:64
- `OMB_CLAUDE_SIGN_IN` | - | server/claude-sign-in-viewer.ts:14
- `OMB_CLAUDE_USER_HOOKS` | doc | server/drivers/claude-hooks.ts:35
- `OMB_CLINE_PROVIDER` | - | server/drivers/acp/cline.ts:18
- `OMB_CLI_OWNER_STDIN` | - | server/cli.ts:720
- `OMB_CLI_PREFIX` | doc | server/cli-invocation.ts:2
- `OMB_CLOUDFLARED_PATH` | - | electron/managed-companion-tunnel.mjs:119
- `OMB_CLOUD_ADMIN_URL` | doc | connector/e2e/run.sh:96
- `OMB_CLOUD_AI_TOKEN` | doc | connector/src/settings.ts:80
- `OMB_CLOUD_AI_URL` | doc | server/cloud-home-start.ts:46
- `OMB_CLOUD_BOAT_TOKEN` | doc | connector/src/settings.ts:80
- `OMB_CLOUD_BOAT_URL` | doc | server/cloud-home-start.ts:46
- `OMB_CLOUD_BOOTSTRAP_SECRET` | doc | connector/e2e/run.sh:97
- `OMB_CLOUD_BROWSER` | - | server/cloud-browser/index.ts:4
- `OMB_CLOUD_BROWSER_RUNNER` | - | server/cloud-browser/index.ts:560
- `OMB_CLOUD_CAPS_DROPPED` | - | connector/src/protocol.ts:396
- `OMB_CLOUD_CLIENT_IP_HEADER` | doc | server/cloud-home-start.ts:98
- `OMB_CLOUD_CLOCK_FD` | doc | server/bot-box/env.ts:59
- `OMB_CLOUD_COMPUTER_AUTO_REPLACE` | - | server/boat-recovery.ts:67
- `OMB_CLOUD_COMPUTER_DEAD_CONFIRM_MS` | - | server/boat-health.ts:37
- `OMB_CLOUD_COMPUTER_IDLE_MS` | - | server/host/cloud-computer-power.ts:19
- `OMB_CLOUD_COMPUTER_START_BUDGET_MS` | - | server/host/cloud-computer-power.ts:25
- `OMB_CLOUD_CONNECTED_APPS_GRANT` | doc | connector/src/settings.ts:81
- `OMB_CLOUD_DECIDER_TOKEN` | doc | connector/src/settings.ts:80
- `OMB_CLOUD_DECIDER_URL` | doc | server/cloud-home-start.ts:46
- `OMB_CLOUD_EDGE_ACME_EMAIL` | doc | server/cloud-home-start.ts:123
- `OMB_CLOUD_EDGE_ACME_FALLBACK_ONLY` | - | server/cloud-home-start.ts:126
- `OMB_CLOUD_EDGE_BIN` | - | connector/src/protocol.ts:395
- `OMB_CLOUD_EDGE_CERT_ISSUERS` | doc | server/cloud-home-start.ts:122
- `OMB_CLOUD_EDGE_CLIENT_IP_HEADER` | doc | server/cloud-home-start.ts:182
- `OMB_CLOUD_EDGE_CONFIG` | - | connector/src/protocol.ts:395
- `OMB_CLOUD_EDGE_HOLD` | doc | connector/src/protocol.ts:395
- `OMB_CLOUD_EDGE_STORAGE` | doc | server/cloud-home-start.ts:297
- `OMB_CLOUD_EDGE_TLS` | doc | connector/src/home.ts:52
- `OMB_CLOUD_EDGE_TRUSTED_PROXIES` | doc | server/cloud-home-start.ts:182
- `OMB_CLOUD_EXPORT_ONLY` | doc | server/cloud-home-start.ts:67
- `OMB_CLOUD_FOCUS_WAKE` | - | electron/cloud-focus-wake.mjs:3
- `OMB_CLOUD_HARDEN` | doc | connector/src/protocol.ts:395
- `OMB_CLOUD_HOME` | - | server/agents-turn.ts:50
- `OMB_CLOUD_HOSTING_TOKEN` | doc | connector/src/settings.ts:81
- `OMB_CLOUD_HOSTING_URL` | doc | server/cloud-home-start.ts:46
- `OMB_CLOUD_IMAGE` | - | connector/src/home.ts:50
- `OMB_CLOUD_LEGACY_ORIGINS` | doc | server/cloud-home-start.ts:51
- `OMB_CLOUD_MACHINE_ID` | doc | connector/e2e/run.sh:96
- `OMB_CLOUD_MOVES` | - | electron/move-status.d.mts:8
- `OMB_CLOUD_PUBLIC_HOST` | doc | server/cloud-home-start.ts:293
- `OMB_CLOUD_ROLE` | doc | connector/e2e/run.sh:96
- `OMB_CLOUD_SECRETS_FD` | doc | connector/src/protocol.ts:396
- `OMB_CLOUD_STOPPED_HOLD_DAYS` | - | electron/cloud-list.mjs:138
- `OMB_CLOUD_TEAM_ID` | doc | server/cloud-home-start.ts:46
- `OMB_CLOUD_TEAM_LANGUAGE` | doc | server/cloud-home.ts:122
- `OMB_CLOUD_TEAM_NAME` | doc | server/cloud-home-start.ts:46
- `OMB_CLOUD_TRUSTED_PROXIES` | doc | server/cloud-home-start.ts:98
- `OMB_CLOUD_TUNNEL_BIN` | - | connector/src/protocol.ts:396
- `OMB_CLOUD_TUNNEL_TOKEN` | doc | connector/src/settings.ts:81
- `OMB_CLOUD_TURN_CAP` | doc | server/cloud-home-start.ts:85
- `OMB_CLOUD_VOICE_TOKEN` | doc | connector/src/settings.ts:80
- `OMB_CLOUD_VOICE_URL` | doc | server/cloud-home-start.ts:46
- `OMB_CLOUD_X_TOKEN` | doc | connector/src/settings.ts:81
- `OMB_CLOUD_X_URL` | doc | server/cloud-home-start.ts:46
- `OMB_CODEX_AUTH_SECRET` | - | server/bot-box/env.ts:40
- `OMB_CODEX_AUTH_SOCKET` | - | server/bot-box/env.ts:40
- `OMB_CODEX_LAUNCH_SLOTS` | - | server/drivers/codex-process.ts:9
- `OMB_CODEX_SESSION_KEEP` | - | server/drivers/codex-warm.ts:260
- `OMB_COMMS_TOKEN` | doc | server/agents-turn.ts:45
- `OMB_COMPANION_BONJOUR` | doc | companion/README.md:129
- `OMB_COMPANION_DIR` | doc | companion/README.md:124
- `OMB_COMPANION_EXTRA_URL` | - | companion/src/control.ts:29
- `OMB_COMPANION_HOSTED_URL` | - | companion/src/endpoints.ts:23
- `OMB_COMPANION_INTERNAL_ORIGIN` | - | companion/src/index.ts:99
- `OMB_COMPANION_NAME` | doc | companion/README.md:125
- `OMB_COMPANION_PORT` | doc | companion/README.md:121
- `OMB_COMPANION_RELAY_URL` | doc | companion/README.md:130
- `OMB_COMPANION_ROUTES` | doc | companion/README.md:127
- `OMB_COMPANION_TAILNET_NAME` | doc | companion/README.md:128
- `OMB_COMPOSIO_API` | doc | server/composio-files.ts:65
- `OMB_COMPOSIO_BROKER_TOKEN` | doc | electron/diagnostics.mjs:41
- `OMB_COMPOSIO_TOOLKITS_API` | - | server/composio.ts:46
- `OMB_COMPUTER_CALL_ACT_WITHIN_MS` | - | server/index.ts:5543
- `OMB_COMPUTER_CALL_WAIT_MS` | - | server/index.ts:5542
- `OMB_COMPUTER_JOURNAL` | doc | server/bot-box/env.ts:39
- `OMB_COMPUTER_SELECTION` | doc | server/agents-turn.ts:61
- `OMB_COMPUTER_WAIT_MAX_MS` | doc | server/index.ts:4907
- `OMB_CONNECTOR_ALLOWED_TOOLS` | - | server/bot-box/env.ts:35
- `OMB_CONNECTOR_APP_TOOLS` | - | server/bot-box/env.ts:36
- `OMB_CONNECTOR_APP_TOOL_NAMES` | - | server/bot-box/env.ts:36
- `OMB_CONNECTOR_SERVICE_SLUGS` | - | server/bot-box/env.ts:36
- `OMB_CONNECTOR_TOKEN` | - | server/bot-box/env.ts:35
- `OMB_CONNECTOR_UPSTREAM_HEADERS` | - | server/bot-box/env.ts:35
- `OMB_CONNECTOR_UPSTREAM_URL` | - | server/bot-box/env.ts:35
- `OMB_CONTROL_PORT` | doc | companion/README.md:122
- `OMB_CONTROL_TOKEN` | doc | companion/README.md:123
- `OMB_CONTROL_URL` | - | server/bot-box/env.ts:39
- `OMB_CONVERSATION_FOLDER_CLEANUP` | - | server/cloud-home-start.ts:71
- `OMB_COPILOT_MCP_CONFIG` | - | server/bot-box/env.ts:41
- `OMB_CREDENTIAL_STORE` | - | electron/main.mjs:1104
- `OMB_CUA_ARGS` | - | server/bot-box/env.ts:39
- `OMB_CUA_COMMAND` | doc | server/bot-box/env.ts:39
- `OMB_CUA_PLATFORM` | - | server/bot-box/env.ts:39
- `OMB_CUSTOM_DECIDER_KEY` | doc | electron/diagnostics.mjs:33
- `OMB_CUSTOM_IMAGE_KEY` | - | electron/diagnostics.mjs:35
- `OMB_CUSTOM_LIVE_ENDPOINT` | doc | server/live-config.ts:122
- `OMB_CUSTOM_LIVE_MODEL` | doc | server/live-config.ts:123
- `OMB_DATA_DIR` | doc | connector/src/customer-run.ts:406
- `OMB_DECISION_RETENTION_DAYS` | doc | server/config.ts:364
- `OMB_DEEPSEEK_API_KEY` | doc | electron/diagnostics.mjs:15
- `OMB_DEEPSEEK_SPEECH_API` | doc | server/tts/deepseek.ts:6
- `OMB_DESKTOP_LAUNCH_ID` | doc | electron/main.mjs:1094
- `OMB_DESKTOP_PARENT` | doc | electron/main.mjs:1092
- `OMB_DEVS_STATUS_MS` | - | server/index.ts:2772
- `OMB_DEV_TRUST_LOCAL_BROWSER` | doc | server/dev-server.ts:2
- `OMB_DUCKDB_DIR` | doc | connector/src/protocol.ts:396
- `OMB_DUCKDB_MAX_TEMP_SIZE` | - | server/data/engine.ts:109
- `OMB_DUCKDB_MEMORY_LIMIT` | - | server/data/engine.ts:107
- `OMB_ELEVENLABS_API` | doc | server/included-services.ts:86
- `OMB_END__` | - | server/env-path.ts:150
- `OMB_ENGINE_PRESTART` | - | server/drivers/session-idle.ts:249
- `OMB_ENGINE_SESSION_SWEEP` | - | server/cloud-home-start.ts:49
- `OMB_ENGINE_TAG` | - | server/engine-records.ts:18
- `OMB_ENTERPRISE_DIR` | doc | server/enterprise.ts:55
- `OMB_ENVIRONMENT_LABEL` | - | server/cli.ts:724
- `OMB_EOF` | - | server/fleet.ts:527
- `OMB_EVENT_LOG_BATCH_LINES` | - | server/cloud-home-start.ts:65
- `OMB_EVENT_LOG_DRAIN_THREADS` | - | server/cloud-home-start.ts:65
- `OMB_EVENT_LOG_QUEUE_BYTES` | - | server/cloud-home-start.ts:65
- `OMB_EVENT_LOG_QUEUE_EVENTS` | - | server/cloud-home-start.ts:65
- `OMB_EXTENSION_IDS` | - | electron/extension-grants.mjs:9
- `OMB_EXTERNAL_RUNTIME` | doc | server/bot-box/env.ts:28
- `OMB_EXTRA_PATH` | doc | server/bot-box/env.ts:41
- `OMB_FIRST_REPLY_NOTICE_MS` | doc | server/first-reply-rescue.ts:13
- `OMB_FISH_AUDIO_API` | - | server/tts/fish.ts:5
- `OMB_FISH_AUDIO_API_KEY` | doc | electron/diagnostics.mjs:27
- `OMB_FISH_LIVE_AGENT_ID` | doc | server/live-config.ts:12
- `OMB_FISH_LIVE_URL` | doc | server/live-fish.ts:24
- `OMB_FLEET_SOCKET` | - | server/fleet-client.ts:11
- `OMB_GATE_` | - | server/mcp-gate.ts:242
- `OMB_GATE_APPS` | doc | server/bot-box/env.ts:38
- `OMB_GATE_BUDGET` | - | server/bot-box/env.ts:37
- `OMB_GATE_CONFIG_` | doc | server/bot-box/env.ts:45
- `OMB_GATE_DIRECTORY` | - | server/bot-box/env.ts:38
- `OMB_GATE_NAME` | - | server/bot-box/env.ts:37
- `OMB_GATE_RECORD` | - | server/bot-box/env.ts:38
- `OMB_GATE_SEARCH` | - | server/bot-box/env.ts:38
- `OMB_GATE_SPILL_DIR` | - | server/bot-box/env.ts:37
- `OMB_GATE_SPILL_HINT` | - | server/bot-box/env.ts:37
- `OMB_GATE_TOOL_SCOPE` | doc | server/bot-box/env.ts:37
- `OMB_GATE_UPSTREAM` | - | server/bot-box/env.ts:37
- `OMB_GEMINI_API_KEY` | - | electron/diagnostics.mjs:28
- `OMB_GEMINI_IMAGE_KEY` | doc | electron/diagnostics.mjs:36
- `OMB_GEMINI_LIVE_MODEL` | - | server/live-gemini.ts:24
- `OMB_GEMINI_LIVE_URL` | - | server/live-gemini.ts:20
- `OMB_GEMINI_TTS_API` | doc | server/tts/gemini.ts:5
- `OMB_GOAL_WAIT_MAX_MS` | - | server/group-goal-run.ts:8
- `OMB_GREENFERENCE_API_KEY` | - | electron/diagnostics.mjs:12
- `OMB_GROK_BUILD_DIR` | - | server/drivers/grok-build/bridge.ts:4
- `OMB_GROQ_API_KEY` | doc | electron/diagnostics.mjs:11
- `OMB_HANDOFF_MAX_FAILURES` | doc | server/runtime/handoff-limits.ts:11
- `OMB_HANDOFF_MAX_TURNS` | doc | server/runtime/handoff-limits.ts:11
- `OMB_HARNESS_URL` | doc | server/agents-turn.ts:42
- `OMB_HELPER_INSTANCE` | doc | server/side-jobs.ts:32
- `OMB_HELPER_MODEL` | doc | server/side-jobs.ts:32
- `OMB_HOOKS` | doc | server/index.ts:1810
- `OMB_HOOK_` | - | server/drivers/claude-keepwarm.ts:162
- `OMB_HOOK_TIMEOUT_MS` | - | server/bot-box/env.ts:34
- `OMB_HOOK_TOKEN_FILE` | - | server/bot-box/env.ts:34
- `OMB_HOOK_URL` | - | server/bot-box/env.ts:34
- `OMB_HOSTED_` | doc | server/hosted-models.ts:79
- `OMB_HOSTED_MODELS` | doc | electron/diagnostics.mjs:19
- `OMB_HOSTED_MODEL_TOKEN` | doc | electron/diagnostics.mjs:18
- `OMB_HOSTED_MODEL_URL` | doc | server/cloud-home.ts:23
- `OMB_HOST_FILES` | - | server/bot-box/env.ts:39
- `OMB_HOST_LOCALE` | - | electron/main.mjs:1100
- `OMB_IDLE_ENGINES_MAX` | - | server/cloud-home-start.ts:80
- `OMB_IDLE_RECLAIM` | doc | server/cloud-home-start.ts:75
- `OMB_IMAGE` | doc | server/bot-box/detect.ts:34
- `OMB_IMAGE_ENGINES` | doc | server/cloud-home-start.ts:61
- `OMB_IMAGE_GENERATION` | - | server/agents-turn.ts:57
- `OMB_INSTALLED_BY` | - | electron/server-install-plan.mjs:428
- `OMB_JEV_API_KEY` | doc | electron/diagnostics.mjs:30
- `OMB_LAN` | doc | server/cli.ts:728
- `OMB_LAUNCHER_PATH` | - | server/browser/chrome/wrapper.ts:175
- `OMB_LAUNCHER_SOURCE` | - | server/browser/chrome/wrapper.ts:175
- `OMB_LICENSE_KEY` | doc | connector/src/protocol.ts:162
- `OMB_LINUX_GPU` | doc | electron/linux-gpu.mjs:6
- `OMB_LIVE_PROVIDER` | doc | server/live-config.ts:114
- `OMB_LOCAL_VM` | - | server/agents-turn.ts:62
- `OMB_LOCAL_VM_PATH_MAP` | doc | server/container-host-path.ts:4
- `OMB_LOCAL_VM_UPDATE_WAIT_MS` | - | server/desktop-updates.ts:125
- `OMB_LOOPBACK_TRUST` | doc | server/bot-box/env.ts:59
- `OMB_LOOP_GUARD` | doc | server/host/loop-guard.ts:22
- `OMB_LOOP_GUARD_STOP_AT` | doc | server/host/loop-guard.ts:26
- `OMB_LOOP_GUARD_UNATTENDED_STOP_AT` | doc | server/host/loop-guard.ts:30
- `OMB_MAUSBOT` | - | server/bot-box/env.ts:29
- `OMB_MCP_CLOCK_DIR` | - | server/bot-box/env.ts:32
- `OMB_MCP_CONFIG` | - | server/bot-box/env.ts:33
- `OMB_MCP_LIST_CACHE` | - | server/mcp-list-front.ts:20
- `OMB_MCP_LIST_WAIT_MS` | - | server/mcp-list-front.ts:22
- `OMB_MCP_RESTART` | - | server/bot-box/env.ts:33
- `OMB_MCP_RESULT_BUDGET` | doc | server/bot-box/env.ts:33
- `OMB_MCP_TEXT_ONLY` | - | server/bot-box/env.ts:32
- `OMB_MCP_TOKEN_` | - | server/bot-box/env.ts:45
- `OMB_MCP_TOKEN_COMPUTER` | - | server/skill-burger/desk-caller.ts:35
- `OMB_MEETINGS` | - | server/agents-turn.ts:59
- `OMB_MEMORY_ENABLED` | - | server/agents-turn.ts:48
- `OMB_META_API_KEY` | - | electron/diagnostics.mjs:14
- `OMB_MINIMAX_API_KEY` | - | electron/diagnostics.mjs:9
- `OMB_MODELGO_API_KEY` | doc | electron/diagnostics.mjs:13
- `OMB_NAME` | - | server/safety-floor.ts:61
- `OMB_NAMES` | doc | server/bot-box/env.ts:27
- `OMB_OPENAI_API_KEY` | doc | electron/diagnostics.mjs:22
- `OMB_OPENAI_IMAGE_KEY` | doc | electron/diagnostics.mjs:34
- `OMB_OPENAI_LIVE_KEY` | doc | electron/diagnostics.mjs:37
- `OMB_OPENAI_LIVE_URL` | doc | server/live-call.ts:67
- `OMB_OPENROUTER_API_KEY` | doc | electron/diagnostics.mjs:23
- `OMB_OPENROUTER_DECIDER_KEY` | doc | electron/diagnostics.mjs:31
- `OMB_ORPHAN_SWEEP` | - | server/cloud-home-start.ts:73
- `OMB_ORPHAN_SWEEP_MAX_SHARE` | - | server/cloud-home-start.ts:73
- `OMB_OWN_MCP_HTTP` | doc | server/drivers/own-mcp-http.ts:15
- `OMB_PATH__` | - | electron/shell-path.mjs:8
- `OMB_PERMISSION_TOOL_SCOPE` | - | server/bot-box/env.ts:34
- `OMB_PERSON_FIRST_MS` | doc | server/index.ts:6973
- `OMB_PHONE_SECRET_PUBLIC_KEY` | - | companion/src/index.ts:101
- `OMB_PHONE_TOKEN` | - | server/bot-box/env.ts:40
- `OMB_PI_SESSION_KEEP` | - | server/drivers/pi-warm.ts:10
- `OMB_PODMAN_SERVICE` | doc | server/bot-box/detect.ts:45
- `OMB_PORT` | doc | companion/README.md:119
- `OMB_POSTIZ_API_KEY` | - | electron/diagnostics.mjs:39
- `OMB_POSTIZ_CLOUD_URL` | - | server/postiz/connection.ts:41
- `OMB_PREFIXES` | - | server/bot-box/env.ts:45
- `OMB_PROCESS_ID` | - | server/browser-processes.ts:265
- `OMB_PUBLIC_IPV4` | doc | server/custom-domain.ts:67
- `OMB_PUBLIC_URL` | doc | connector/e2e/run.sh:97
- `OMB_QUOTA_SWITCH` | doc | server/host/limit-takeover.ts:76
- `OMB_REGISTRY_RECOVERY` | doc | electron/registry-recovery.mjs:19
- `OMB_REMOTE_MCP_APPS` | doc | server/bot-box/env.ts:38
- `OMB_REMOTE_MCP_CONFIG_` | - | server/bot-box/env.ts:45
- `OMB_REMOTE_MCP_DIRECTORY` | - | server/bot-box/env.ts:38
- `OMB_REMOTE_MCP_SERVER` | - | server/bot-box/env.ts:38
- `OMB_REPLAY_TOOL_HISTORY` | doc | server/replay-settings.ts:6
- `OMB_RESEARCH` | - | server/agents-turn.ts:54
- `OMB_RESOURCES_PATH` | doc | electron/main.mjs:1096
- `OMB_ROOM` | doc | server/agents-turn.ts:50
- `OMB_ROOM_SESSIONS` | doc | server/room-context-settings.ts:10
- `OMB_ROUTINE_FAILURES_BEFORE_SPACING` | doc | server/routine-failure-spacing.ts:27
- `OMB_ROUTINE_FAILURE_SPACING_MAX_MS` | doc | server/routine-failure-spacing.ts:27
- `OMB_ROUTINE_FAILURE_SPACING_MS` | doc | server/routine-failure-spacing.ts:27
- `OMB_ROUTINE_GOAL_RUN_LIMIT_HOURS` | doc | server/routine-run-limits.ts:3
- `OMB_ROUTINE_RESTART_STAGGER_MS` | doc | server/routine-restarts.ts:4
- `OMB_ROUTINE_RUN_LIMIT_HOURS` | doc | server/routine-run-limits.ts:3
- `OMB_SAFETY_FLOOR` | doc | server/safety-floor-gate.ts:14
- `OMB_SERVER_COMPILE_CACHE` | - | electron/main.mjs:1109
- `OMB_SERVER_IMAGE` | doc | server/bot-box/box.ts:343
- `OMB_SERVER_NAME` | doc | server/environment.ts:139
- `OMB_SERVER_UPDATE_DIR` | - | server/server-update.ts:19
- `OMB_SERVES_TUNNEL` | - | server/cli.ts:725
- `OMB_SERVE_READY_TIMEOUT_MS` | - | server/headless/args.ts:268
- `OMB_SESSION_IDLE_MIN_MS` | - | server/drivers/session-idle.ts:65
- `OMB_SESSION_IDLE_MS` | doc | server/drivers/session-idle.ts:4
- `OMB_SESSION_MAX_DAYS` | doc | server/headless/main.ts:150
- `OMB_SESSION_TOOL_BUDGET` | - | server/drivers/session-tool-budget.ts:23
- `OMB_SESSION_TTL_DAYS` | doc | server/sessions.ts:37
- `OMB_SHARED_COMPUTERS_ENABLED` | - | server/agents-turn.ts:49
- `OMB_SHARED_WORKSPACE_FULL_ACCESS` | doc | server/enterprise.ts:134
- `OMB_SIGNIN_EMAILS` | doc | server/cli.ts:437
- `OMB_SIGNIN_MEMBER_EMAILS` | doc | server/cli.ts:478
- `OMB_SKILLS_DIR` | - | electron/main.mjs:1097
- `OMB_SKILL_AUTHORING_ENABLED` | - | server/agents-turn.ts:46
- `OMB_SKILL_BURGER` | - | server/agents-turn.ts:47
- `OMB_SMOKE_BUNDLED_CUA` | - | electron/main.mjs:2103
- `OMB_SMOKE_CUA` | - | electron/main.mjs:2047
- `OMB_SMOKE_KEEP_OPEN` | - | electron/main.mjs:2141
- `OMB_SPEECH` | - | server/agents-turn.ts:52
- `OMB_SSE_HEARTBEAT_MS` | - | server/index.ts:4649
- `OMB_STARTUP_ROUTINE_GAP_MS` | doc | server/routine-restarts.ts:2
- `OMB_STATIC_DIR` | doc | connector/src/protocol.ts:396
- `OMB_SYNC_ROOT` | - | server/cloud-sync-paths.ts:10
- `OMB_TAILNET_ADDRESSES` | - | server/tailnet-listener.ts:68
- `OMB_TAILNET_CUSTOM_DOMAIN` | - | server/tailnet-listener.ts:69
- `OMB_TAILNET_NAME` | - | server/cli.ts:751
- `OMB_TAILNET_SERVED` | - | server/cli.ts:751
- `OMB_TASK_WORKSPACE_RETENTION` | - | server/cloud-home-start.ts:69
- `OMB_TEAMMATE_SKILLS` | - | server/agents-turn.ts:56
- `OMB_TEAM_AWAY_WINDOW_MS` | - | server/host/team-away-host.ts:43
- `OMB_TEAM_BOARD` | doc | server/agents-turn.ts:50
- `OMB_TEAM_PEOPLE` | - | server/agents-turn.ts:50
- `OMB_TEAM_PRESENCE_GRACE_MS` | - | server/host/team-presence-host.ts:34
- `OMB_THREAD_CACHE_MB` | - | server/cloud-home-start.ts:80
- `OMB_THREAD_ID` | doc | server/agents-turn.ts:44
- `OMB_THREAD_LOG_CAP` | - | server/cloud-home-start.ts:63
- `OMB_THREAD_LOG_CUT` | - | server/cloud-home-start.ts:63
- `OMB_THREAD_LOG_SWEEP` | - | server/cloud-home-start.ts:63
- `OMB_THREAD_ROWS_CHECK` | doc | server/thread-rows-switch.ts:14
- `OMB_TOOLS_OFF` | - | packages/phone-protocol/src/tool-groups.ts:17
- `OMB_TOOL_LIMIT` | - | server/bot-box/env.ts:31
- `OMB_TOOL_LIST_RECORD` | - | server/bot-box/env.ts:32
- `OMB_TOOL_LIST_SHARE` | - | server/bot-box/env.ts:32
- `OMB_TOOL_RESULTS_SWEEP` | - | server/cloud-home-start.ts:77
- `OMB_TOOL_SCHEMA_PROFILE` | - | server/bot-box/env.ts:31
- `OMB_TOOL_STALL_MS` | doc | server/index.ts:4906
- `OMB_TREG_KEY` | - | electron/diagnostics.mjs:38
- `OMB_TREG_URL` | doc | server/included-services.ts:165
- `OMB_TTS_DEFAULT_VOICE` | doc | server/cloud-home-start.ts:46
- `OMB_TTS_KEY` | doc | electron/diagnostics.mjs:26
- `OMB_TUNNEL_ORIGIN_PORT` | - | server/tunnel.ts:265
- `OMB_TUNNEL_SOCKET` | doc | server/cli.ts:725
- `OMB_TURNS_MAX_RUNNING` | doc | server/engine-memory.ts:236
- `OMB_TURN_STALL_MS` | doc | server/index.ts:4905
- `OMB_UNATTENDED_TURN_MAX_DENIALS` | doc | server/host/unattended-turns.ts:30
- `OMB_UNATTENDED_TURN_MAX_MS` | doc | server/host/unattended-turns.ts:30
- `OMB_UNATTENDED_TURN_MAX_REQUESTS` | doc | server/host/unattended-turns.ts:30
- `OMB_UNDER_IMAGE_INIT` | - | server/container-init.ts:6
- `OMB_UPDATE_INSTALL` | doc | electron/elevated-install.mjs:36
- `OMB_USAGE_CAP_DAILY_TOKENS` | doc | server/usage-caps.ts:23
- `OMB_USAGE_CAP_DAILY_USD` | doc | server/usage-caps.ts:21
- `OMB_USAGE_CAP_MONTHLY_TOKENS` | doc | server/usage-caps.ts:24
- `OMB_USAGE_CAP_MONTHLY_USD` | doc | server/usage-caps.ts:22
- `OMB_USAGE_CAP_STOPS` | doc | server/usage-caps.ts:26
- `OMB_USAGE_DATA_OPTED_OUT` | - | electron/main.mjs:1094
- `OMB_USER_DATA` | - | electron/diagnostics.mjs:51
- `OMB_VIDEO_GENERATION` | - | server/agents-turn.ts:58
- `OMB_VOICE_NOTES` | doc | server/agents-turn.ts:51
- `OMB_WARM_SUMMARY` | doc | server/host/warm-summary-host.ts:67
- `OMB_WARM_SUMMARY_TIME_SCALE` | doc | server/host/warm-summary-host.ts:172
- `OMB_WEBHOOK_PORT` | doc | companion/README.md:120
- `OMB_WEBHOOK_PUBLIC_URL` | doc | server/cloud-home-start.ts:45
- `OMB_WEBHOOK_SOCKET` | doc | server/index.ts:9324
- `OMB_WORKERS_AI_TOKEN` | doc | electron/diagnostics.mjs:32
- `OMB_XAI_TTS_API` | - | server/tts/grok.ts:4
- `OMB_X_RESEARCH` | doc | server/agents-turn.ts:53
