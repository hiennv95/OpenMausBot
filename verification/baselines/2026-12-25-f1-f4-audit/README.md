# F1 standalone and F4 Node dependencies: audit and guard (25 December 2026)

Branch `rust/team2-f1-f4-audit` from `codex/rust-backend-replay-baseline` at `b123260e9`, fast-forwarded to `12aebcb46` (documentation only) before the commit. Node reference: 0.1.213, `7e949472abb5b3d55549423665845e325070de2a` ([upstream.lock](../../upstream.lock)); Node citations are at that revision (`git show 7e949472:<path>`). Rust citations are at this commit. One Mac, macOS 27.3, arm64.

This audit builds on [2026-12-22-standalone-network](../2026-12-22-standalone-network/README.md) (runtime confinement of the release binary), [2026-12-23-f4-packaging](../2026-12-23-f4-packaging/README.md) (desktop package with `omb-backend`) and [hosted-dependencies.md](../../hosted-dependencies.md) (every hosted service of the Node app). It does not repeat them.

**No build was made and no Rust code was changed.** The disk had 7.8 GB free, under the 40 GB floor set for builds, so nothing that needs a fresh `omb-backend` was run. Everything new here is either read from the code or checked by the static guard below.

**Commit.** This file, the test and the logs land in one commit on top of `12aebcb46`, the only commit of `rust/team2-f1-f4-audit` (`git log -1 -- verification/baselines/2026-12-25-f1-f4-audit`). A file cannot name the hash of its own commit, so the tested content is pinned by object id. The guard was run on that commit (7 pass, 0 fail) on:

| Path | Git object |
| --- | --- |
| `verification/standalone-dependencies.mjs` | `1683cfc103c6afeb5480cd21e07543ce29bd1bd9` |
| `verification/standalone-dependencies.test.mjs` | `63775f0303abacab68d3d1caa4ca3c94d6862285` |
| `backend/rust/src` | `c1269fc576400d64a26dfc8809bfa4e9087cb9f0` |
| `backend/rust/Cargo.lock` | `d691d8b9e88441d7f3dbe0191ffbf3d63a3b547c` |
| `electron` | `50fd9fcb0cbf48db761cec6aa57672cf33b9e12a` |

Column **Checked** in both tables:

- **guard**: the static test [`standalone-dependencies.test.mjs`](../../standalone-dependencies.test.mjs) checks this row at this commit;
- **run 22/12**: the runtime test in `standalone-network.test.mjs` ran it on the release binary at `7bd6815bd`. The Rust sources have changed since then (281 files) and it was not run again;
- **read**: code reading only.

## Guard

[`verification/standalone-dependencies.mjs`](../../standalone-dependencies.mjs) works out which Rust module files the default release build compiles. It follows `mod` declarations from `lib.rs` and `main.rs`, including `#[path]`, and evaluates each `#[cfg]` with `test` and `contract-fixture` off. It fails on a file that no declaration reaches. Comments, strings and inline `#[cfg(test)]` items are masked out. It then lists:

- every process launch (`Command::new`, `exec*`, `posix_spawn`);
- every socket and client: TCP, UDP or unix connect or listen, name lookups, TLS connectors, hyper handshakes, WebSocket clients;
- every external URL host and every Node tool name (`node`, `npm`, `npx`, `pnpm`, `yarn`, `bun`, `bunx`, `deno`, `corepack`, …) in a string literal;
- every name of a hosted credential (`OMB_CLOUD_*`, `OMB_ADMIN_*`).

It does the same for hosts and Node tool names in the desktop main process (`electron/**`, without tests or vendored code). `node verification/standalone-dependencies.mjs` prints the inventory with file:line.

The test compares that inventory with lists that are declared in it:

- each Rust launch, with whether it can need Node;
- each socket and where it can reach;
- each external host, and why it is never contacted;
- the files that name hosted credentials;
- the desktop's external hosts.

On top of that, every Rust listener must bind `Ipv4Addr::LOCALHOST` or `"127.0.0.1"`, or for the Companion, come right after the private-address filter. `Cargo.lock` may pull in an HTTP, DNS or WebSocket client crate only through the declared packages. A self-test runs the scanner on a made-up source tree. It must find a launch, a socket and a host in shipped code, skip the same in `#[cfg(test)]`, contract-fixture and test-only files, follow `#[path]`, keep `#[cfg(not(test))]` and `#[cfg(any(unix, feature = "contract-fixture"))]` as shipped, and reject a file no module declaration reaches.

| Log | Result |
| --- | --- |
| [green.log](green.log) | `node --test verification/standalone-dependencies.test.mjs` on the committed tree: 7 pass, 0 fail |
| [mutant-npx-spawn.log](mutant-npx-spawn.log) | `std::process::Command::new("npx")` added to `announcements.rs`: 1 fail, "process launch not declared … `announcements.rs "npx"`" |
| [mutant-new-destination.log](mutant-new-destination.log) | `TcpStream::connect(("telemetry.f1-fixture.example", 443))` and its URL added: 1 fail, "socket or client not declared … tcp-connect" |
| [mutant-rust-host.log](mutant-rust-host.log) | Only the constant `"https://telemetry.f1-fixture.example/e"` added: 1 fail, "external host not declared" |
| [mutant-listen-any.log](mutant-listen-any.log) | Webhook receiver bound to `"0.0.0.0"`: 1 fail, "binds beyond loopback" |
| [mutant-electron-host.log](mutant-electron-host.log) | `"https://f1-mutant.example.net/e"` added to `electron/launch-probes.mjs`: 1 fail, "external host not declared" |

Every fault was put back with `git checkout` before the next one. The mutants never reached a commit.

What the guard does not see: an address that arrives at run time (from config, from a peer, or built from parts), Node's server and Companion code (the pinned reference, not part of this guard), and traffic that engine CLIs make on their own.

## Table 1: where node, npm or npx is called or needed

| # | Part | Site | When it runs | Must the person install Node? | How to remove the need | Checked |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | Rust backend | Claude CLI: `backend/rust/src/engine/claude_invocation.rs:809` (turn), `engine/claude_invocation/probe.rs:42` (`--version`, catalog), `workspace/provider_startup.rs:945`, `:1189` (startup probes) | A turn with `OMB_CLAUDE_DISPATCH=1`; startup catalog refresh | Only if the `claude` found on PATH is an npm install (a `#!/usr/bin/env node` script). Rust runs whatever `resolve_cli` (`engine/claude_invocation/provider.rs:100`) finds and never runs `node` itself | Native Claude installer. See Gap 2 for PATH | guard; read |
| 2 | Rust backend | Codex CLI: `codex/run.rs:479`, `codex/login.rs:234`, `:257`; `workspace/provider_startup.rs` | Codex turns, sign-in and status, startup catalog | Only if the `codex` on PATH is the npm wrapper | Native Codex binary | guard; read |
| 3 | Rust backend | Pi `engine/pi_catalog.rs:216`; Droid `engine/droid_catalog.rs:142`; Hermes `engine/hermes_catalog.rs:374` (the command the person configured) | Startup catalog refresh, when that engine is set up | Only when that CLI or command is a Node program. Pi ships on npm, so using Pi needs Node; this was not checked here | Up to the engine | guard; read |
| 4 | Rust backend | Harness MCP servers: `backend_executable` = `current_exe()` (`workspace/claude_dispatch/prepare.rs:435`) for agents (`:237`), data (`:306`), phone (`:367`) | Every dispatched Claude turn | No. They run as `omb-backend mcp <name>` (`main.rs:43`). Pinned Node runs them on its own Node | — | guard; read |
| 5 | Rust backend | Command MCP servers the person configured (`npx …` is the usual form) | Started by the engine, not by Rust ([deviation row](../../deviation-registry.md), "Command MCP servers are not tried in the background") | Only for servers the person writes with `npx` or `node` | Person's choice | read |
| 6 | Rust backend | Helpers: `/bin/ps` (`engine/probe_process.rs:167`, `:297`), `/usr/bin/sandbox-exec` (`engine/seatbelt.rs:32`), `adb` (`harness_mcp/phone.rs:146`), `sysctl` (`launch_timings.rs:810`, `settings_status.rs:284`), `sysctl`/`ioreg` (`workspace_lease.rs:219`), `/usr/bin/id` (`workspace/share/template_export.rs:84`) | Turn timing, sandbox, phone discovery, settings, lease, export | No | — | guard; read |
| 7 | Rust backend, contract fixture only | `workspace/fixture_turn.rs:204` runs `OMB_CONTRACT_ENGINE_NODE` (`:883`) with the repository's fake CLI | Only in `--features contract-fixture` builds. `scripts/prepare-omb-backend.mjs` builds default features | No. Not in shipped builds | — | guard (classed fixture); read |
| 8 | Rust tests | 111 entries in `backend/rust/tests/needs-node.txt` | `cargo test` on a developer or CI machine | No (developer only). `test-without-node.sh` skips them | — | read |
| 9 | Rust Companion | `companion_host.rs`, inside `omb-backend` | `OMB_COMPANION_DIR` set | No | — | guard; run 22/12 |
| 10 | Node Companion | `electron/companion.mjs:237` forks `dist-companion` with `utilityProcess` | Desktop with phone access on, for either backend (the file never reads `OMB_DESKTOP_BACKEND`) | No. It runs on Electron's bundled Node | Rust Companion taking over in the desktop (Gap 4) | read |
| 11 | CLI | npm package `openmausbot`: `scripts/build-npm-package.mjs:30` (`#!/usr/bin/env node`), `:41` (bin), `:56` (`engines.node >=24`) | `npx openmausbot` or `npm i -g openmausbot` | **Yes.** It is the Node server and does not carry `omb-backend` | A standalone `omb-backend` download (Gap 3) | read |
| 12 | CLI | `omb-backend` itself, including subcommands `mcp phone`, `mcp data`, `mcp agents` (`main.rs:43`) | — | No | — | guard; read |
| 13 | Desktop | Electron main, Node server and Companion run on Electron's Node (`electron-builder.yml:31-35`, `electron/main.mjs:1103`) | Every launch. Node is the default backend (`electron/rust-server-child.mjs:38`) | No | — | read; packaged run 23/12 |
| 14 | Desktop, default Node server | Needs a system npm or node for: engine install `npm install -g` (`server/cli-setup.ts:169`), CLI updates (`server/cli-updates.ts:184`, `:443`), Codex update (`server/drivers/codex-update.ts:38`), `service-cli` (`server/service-cli.ts:124`), fleet update (`server/fleet.ts:480`), ACP Node version check (`server/drivers/acp/node-version.ts:6`), box bridge (`server/bot-box/bridge.ts:10`) | Each on its own action or driver | Yes, for those actions only | Rust has none of these routes. They go away when Rust is the default backend | read |
| 15 | Packaging | `scripts/prepare-omb-backend.mjs`, `pnpm package:prepare` | Packaging machine | No (a packaging machine needs Node and Rust) | — | read |

## Table 2: outbound connections at install, upgrade, update, startup and on errors

"Rust: none" means the default build has no client that could make the request. The guard lists all eight client sites: the bot link dialer and seven loopback clients.

| Phase | Destination (file:line) | Data sent | Can it be turned off? | Node 0.1.213 | Rust | Checked |
| --- | --- | --- | --- | --- | --- | --- |
| Install | Installer (DMG, NSIS, deb) | — | — | Not run here | Same package | Gap 5 |
| Install | Engine install, `registry.npmjs.org` through `npm install -g` (`server/cli-setup.ts:169`) | Package name, IP | Person's action | Yes | None (no route) | read; guard (no client) |
| Update | Desktop auto-update from GitHub Releases (`electron-builder.yml:16-19`; `electron/updater.mjs:351-352`, 15 s after start then hourly) | Version, platform, IP | `autoUpdates` off (`electron/updater.mjs:38`); release builds only (`:302`) | Yes | Same: the Electron shell does it for either backend | read |
| Update | Server update check, `api.github.com/.../releases/latest` and `raw.githubusercontent.com/.../channels/stable.json` (`server/update-check.ts:5`, `:7`) | IP | Channel only (`OMB_UPDATE_CHANNEL`) | Page asks | None | read; guard |
| Update | Engine CLI version, `registry.npmjs.org/<pkg>/latest` (`server/cli-updates.ts:223`, `server/drivers/codex-release.ts:75`) | Package name, IP | — | Yes | None | read; guard |
| Startup | PostHog launch stages, `us.i.posthog.com` (`electron/launch-analytics.mjs:10`, sent `:64`) | Stage, version, OS, install id | `OMB_TELEMETRY=0`, `DO_NOT_TRACK=1`, usage data off (`electron/desktop-privacy.mjs:9`), `OMB_OFF_THE_GRID=1` (`:14`) | Yes | Same (Electron) | read; guard (host declared) |
| Startup | Daily check-in `app_active`, desktop (`electron/desktop-active.mjs:33`) | Random id, version, OS | `OMB_DAILY_CHECKIN=0` (`electron/desktop-privacy.mjs:11`), not `DO_NOT_TRACK` | Yes | Same (Electron) | read |
| Startup | Daily check-in, server without a desktop (`server/daily-checkin.ts:15`, `:71`) | Random id, version, OS, server kind | `OMB_DAILY_CHECKIN=0` | Yes | None; settings only report the choice (`backend/rust/src/settings_status.rs:196`) | read; guard; run 22/12 (env unset, nothing sent) |
| Startup | Remote storage flag for thread rows (`server/thread-rows/flag.ts:19`, timer from `server/registry-dual.ts:311`, within a minute then hourly, even with no page open) | IP | `OMB_DISABLE_ANNOUNCEMENTS=1` or `OMB_THREAD_ROWS=off` | Yes | None: no fetch and no HTTP client | read; guard |
| Startup | Model manifest (`server/model-manifest/manifest.ts:15`), models.dev (`server/model-catalog/catalog.ts:43`) | IP | `OMB_DISABLE_MODEL_MANIFEST_FETCH=1` (`:16`), `OMB_DISABLE_MODEL_CATALOG_FETCH=1` (`:47`) | Yes | None; reads the bundled manifest (`workspace/provider_startup.rs:448`) | read; guard |
| Startup | Announcements, release notes, prompt switch (`shared/announcements.ts:15`) | IP | `OMB_DISABLE_ANNOUNCEMENTS=1` | Yes | None; the URLs in `announcements.rs:6-12` are constants only ([registry](../../deviation-registry.md), "announcements") | guard |
| Startup | Bot link dialer resumes the links the owner paired (`workspace/history.rs:2299` → `workspace/history/bot_link_dial.rs:500` → `bot_link/dial.rs:137`) | The link's sign-in, in one header, to the address the owner named | Unpair the link | Yes | Yes, same scope; TLS checked against webpki-roots (`bot_link/dial.rs:103`) | guard; read |
| Startup | Engine CLI probes (`workspace/provider_startup.rs:945`, `:1189`; `engine/claude_invocation/probe.rs:42`) | Whatever the CLI sends on its own | Remove the engine | Yes | Yes | Gap 6 |
| Startup | Phone relay `relay1`/`relay2.openmausbot.com`, account at `accounts.openmausbot.com` (`electron/companion-account-service.mjs:53`) | Relay token, host id | Phone relay route off | Yes (Node Companion) | Rust has no relay client | read; guard |
| On action | Cloud account (`electron/cloud-account.mjs:11`), managed connected apps (`electron/managed-composio.mjs:4`, `:6`), voice models (`electron/voice-models.mjs:10`) | Account or request data | Person's action | Yes | Same (Electron) | read; guard (hosts declared) |
| Error | `@devs` bug report ([hosted-dependencies A4](../../hosted-dependencies.md)) | Report text and diagnostics | Usage data off | Yes, when the person types `@devs` | No sender in Rust (only the tool description in `harness_mcp/catalog.json:2154`) | read; guard |
| Error | Crash reporting | — | — | `crashReporter` not used in `electron/` | No crash-report crate (`CLIENT_CRATES` check) | read; guard |
| Error | Engine missing, turn fails | — | — | — | Settles locally as "Claude CLI is unavailable" | run 22/12 |

## Hosted credentials, remote storage flag, listeners

- **Hosted credentials do not give local access.**
  - `main.rs:48-58` refuses `OMB_ADMIN_URL`, `OMB_ADMIN_WORKSPACE` and `OMB_ADMIN_MEMBERSHIP` before anything listens.
  - `engine/claude_invocation/environment.rs:47-53` and `:87` strip `OMB_CLOUD_*` from engine environments.
  - `workspace/claude_dispatch/prepare.rs:333-345` mounts no phone server when a Cloud or admin value is set.
  - No `OMB_CLOUD_*` or `OMB_ADMIN_*` name appears in the desktop authorization code. The guard fails when a new file names one.
  - With fake values, requests presenting them get the same status as on a plain server, and every mutation is refused (run 22/12).
- **Remote storage flag.** Node fetches the thread-rows flag on its own timer. Rust has no such request, and the guard keeps it client-free: no new socket, client site or client crate. Rust ignores `OMB_THREAD_ROWS`. Its tests set it off only for the Node oracle they start (`workspace/claude_turn.rs:2208`).
- **Listeners.** These are the only listeners:
  - `main.rs:66`, `127.0.0.1:OMB_PORT`;
  - `workspace/webhooks.rs:122`, `127.0.0.1`;
  - `companion_host.rs:63`, `OMB_COMPANION_LAN`, accepted only as a private or link-local IPv4 address (`:52-62`).

  The guard checks all three. The refusals and the loopback-only Companion ran on 22/12. Gap 1 covers `OMB_LAN`.

## Gaps

| # | Gap | Why not closed here | Proposal |
| --- | --- | --- | --- |
| 1 | `OMB_LAN=1`: Node listens on `0.0.0.0` with a private-peer filter (`server/lan-address.ts:53-58`). Rust never reads it and stays on 127.0.0.1 without a word, so the person's setting is ignored | The fix is in `main.rs`, which belongs to another session; and no build | Refuse to start with `OMB_LAN` set, the way `OMB_ADMIN_*` is refused, until LAN serving is ported. Recorded in the deviation registry |
| 2 | Engine PATH: Rust passes the inherited `PATH` to engines (`workspace/claude_dispatch/prepare.rs:421`, `:434`). Node adds `~/.local/bin`, Homebrew, nvm, volta and others (`server/env-path.ts:27-49`, `augmentedPath` `:117`). A desktop opened from Finder gets launchd's bare PATH, so under `OMB_DESKTOP_BACKEND=rust` it misses a native `claude` in `~/.local/bin` and the `node` that an npm-installed CLI needs | `claude_dispatch*` and `codex*` belong to other sessions; it needs a build and an app launch from Finder | Port `augmentedPath` into one shared Rust module used by the Claude, Codex and startup hosts. Pin it with a test that starts with PATH=`/usr/bin:/bin`. Recorded in the deviation registry |
| 3 | The npm CLI requires Node ≥ 24 and does not carry `omb-backend` | Distribution choice | Owner decision: a standalone `omb-backend` archive or Homebrew formula, or keep the npm CLI on Node |
| 4 | The desktop always runs the Node Companion, under either backend | Electron wiring; part of switching the launcher (F4) | Start the Rust Companion (`OMB_COMPANION_DIR`) when `OMB_DESKTOP_BACKEND=rust`, together with the launcher switch |
| 5 | Installer, upgrade from an older install, updater, packaged GUI launch, signing | Needs an Apple certificate, an install on this machine, Windows or Linux | F4 and R4 on a clean machine |
| 6 | Traffic of real engine CLIs (login, probes, turns) | Needs real accounts and outside network | Each engine under its own Seatbelt profile with a real account (R4) |
| 7 | `standalone-network.test.mjs` not run again on the current sources (281 Rust files changed since 7bd6815bd) | Disk below the 40 GB build floor (7.8 GB free) | Rebuild the release binary and run it once there is space |
| 8 | Linux and Windows | Not on this machine; Linux deferred by the 24/12 decision | — |
| 9 | Electron shell traffic is the same as Node 0.1.213 for either backend: launch stages, daily check-in, updater | Product decision, not a Rust change | Owner decision on the defaults (see hosted-dependencies A2, A3, D7) |
