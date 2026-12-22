# F1: the Rust backend standalone, nothing leaves loopback (22 December 2026)

Base: `codex/rust-backend-replay-baseline`. macOS 27.2.1 (Seatbelt, `/usr/bin/sandbox-exec`), default release `omb-backend` (`cargo build --release --locked`, no features). Test: [`verification/standalone-network.test.mjs`](../../standalone-network.test.mjs). Isolated temp workspaces, the repository's fake Claude CLI, no real engine, account or user data. Skipped with a stated reason off macOS; no Linux claim.

## How an attempt is detected

The backend runs under a profile that kills the process with `SIGKILL` on any outbound connection that is not loopback or a unix socket, and on any name lookup (`getaddrinfo` goes through the mDNSResponder socket and the dnssd Mach service, so both are denied; even `localhost` is killed). The kill happens in the kernel before the packet or query leaves, so no traffic is sent, and it cannot be caught or swallowed like an `EPERM`. Polling `lsof` would miss short connections and is used only for the listener checks.

Positive control, in the same file and under the same profile: a child connects to 192.0.2.1:443, a child resolves a documentation name, a child sends UDP to 192.0.2.1:53, and a child that installs an `uncaughtException` handler and ignores connect errors. All four die with `SIGKILL` after printing `attempt <kind>` ([green.log](green.log)). Negative control: a child still connects over loopback TCP and a unix socket.

One hole, deliberate: the backend runs the setuid `/bin/ps` to time a turn, and Seatbelt refuses to exec a setuid binary (`EPERM`; without the hole every chat turn fails with "Could not start Claude" under any `sandbox-exec` profile, even `(allow default)`). `/bin/ps` alone runs outside the profile (`with no-sandbox`); it opens no socket.

## What is proved

| Case | Result |
| --- | --- |
| Seeded workspace: chat-UI reads (health, edition, session, bots, inbox, notifications, thread messages, `/api/events` hello), one chat turn through the fake Claude CLI (`OMB_CLAUDE_DISPATCH=1`), stop, restart, reads and the turn again, stop | Exit 0 both times, never killed, every socket of the process loopback |
| Fresh directory: plain start (health only), then desktop mode with only `environment-id` | Starts, restarts, stops, loopback only. At this baseline a fresh directory has no workspace: `/api/bots` and `/api/inbox` answer 404, so no chat turn exists to run |
| No engine installed (no `config.json`, `PATH=/usr/bin:/bin`) | The turn is accepted and settles as "Claude CLI is unavailable"; nothing goes out |
| `OMB_TELEMETRY` and `DO_NOT_TRACK` unset | Asserted on the environment of every backend the test starts (the environment is built explicitly, nothing inherited) |
| Fake `OMB_CLOUD_*` values (machine id, admin URL, bootstrap secret, boat, voice and decider tokens and URLs, image), with and without `OMB_CLOUD_ROLE=home` | No request. Five requests (reads, a message send, cache clear, bot patch) by callers presenting each value as bearer or header, or no credential, get the same status as on a server without the values, and every mutation is refused (403/405); no value is echoed. With the role set a turn is accepted and fails locally; without it the turn answers |
| `OMB_ADMIN_URL`, `OMB_ADMIN_WORKSPACE`, `OMB_ADMIN_MEMBERSHIP` | Exit 1 with "requires a hosted workspace authority", empty stdout, nothing written, no listener, not killed |
| Companion: `OMB_COMPANION_DIR` alone | Listening sockets all on 127.0.0.1 |
| `OMB_COMPANION_LAN` without the directory, or `127.0.0.1`, `0.0.0.0`, `203.0.113.9`, `[::1]` | Refused with the config message before any bind |
| `OMB_COMPANION_LAN=169.254.231.17:0` (link-local, not on this machine; the test checks no interface owns it) | Passes the config check; only the bind fails (`EADDRNOTAVAIL`), no listener |

## Logs

| Log | Result |
| --- | --- |
| [green.log](green.log) | `OMB_RUST_BIN=<default release> node verification/with-upstream.mjs node --test verification/standalone-network.test.mjs`: 9 pass, 0 fail |
| [mutant-connect.log](mutant-connect.log) | Same test against a binary that at startup does `let _ = TcpStream::connect_timeout("192.0.2.1:443", 1ms)`, error ignored: 3 pass (both controls, the admin refusal, which exits before the line), 6 fail, each "the backend was killed by the confinement" |
| [mutant-lookup.log](mutant-lookup.log) | A binary that resolves `usage.f1-fixture.example:443` at startup: 3 pass, 6 fail, same message |

The mutants are throwaway builds (production source is unchanged; `main.rs` was restored and the rebuilt binary is byte-identical to the one in green.log). They were run on the version of the test before two lines of dead code were removed.

## Not proved

- No request was found. Production code is unchanged.
- Only what runs in these sessions is covered: start, reads, a turn, restart, stop. Not install, upgrade, a crash, the updater, engine login, or a real engine: **engine CLIs' own traffic is outside this test**, and the fake CLI runs under the same kill profile, so a real one would need its own profile.
- A private `OMB_COMPANION_LAN` address that exists was not bound: that would expose a listener on this machine's real network. The refusal cases and the pre-bind check are covered; the bound address being exactly the configured one is not.
- The paths run are the ones listed. A request on a path the test does not reach (a timer, a feature behind another setting) would not be seen.
- Confinement is macOS only; `/bin/ps` is outside it.
