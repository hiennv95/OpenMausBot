# Seatbelt launcher for an engine, 22 December 2026 (#9726 phase 2, fake engine)

Base: `codex/rust-backend-replay-baseline` at 827071067. macOS, Darwin 27.3.0, `/usr/bin/sandbox-exec`. No real engine, account, credential or user data: the engine is `/bin/bash` in temporary directories.

`backend/rust/src/engine/seatbelt.rs` builds an engine command under `seatbelt.sb`: deny by default; the engine, its read-only runtime and system libraries readable; only the bot's workspace, HOME and temp writable; no network; an empty environment apart from HOME and TMPDIR; the workspace as working directory. Paths reach the profile as `-D` parameters, never as profile text. There is no unsandboxed path: a missing directory fails before launch and a profile the kernel refuses runs nothing. It is not wired into Claude dispatch: that needs the network and Keychain allowlist measured with a real engine and an account, which `verification/sandbox-decision.md` leaves to the user.

`verification/sandbox/default-deny-draft.sb` could not start a shell: [draft-profile-probe.log](draft-profile-probe.log) aborts with 134 in every case. dyld also needs to read `/`, the shared cache under `/System/Volumes/Preboot/Cryptexes` and `sysctl`; with those, [new-profile-probe.log](new-profile-probe.log) reads and writes its own workspace and is refused another bot's `.env`, a symlink to it and a subshell reading it. `/bin/sh` is a shim that executes another shell, so a profile that allows only `ENGINE` must name the real executable. Script: [probe.sh](probe.sh) `<profile>`.

| Log | Result |
| --- | --- |
| [green.log](green.log) | `cargo test --locked --lib seatbelt`: 9 pass, including a 16-case property test over odd directory names |
| [mutant-allow-default.log](mutant-allow-default.log) | `(deny default)` turned into `(allow default)`: the five refusal tests fail (another bot's files and another project's `.git`, symlink, subprocess, network, odd names) |
| [mutant-no-env-clear.log](mutant-no-env-clear.log) | Without `env_clear`: the inherited-environment test fails |
| [clippy.log](clippy.log) | `cargo clippy --locked --all-targets -- -D warnings` |

The property test's first run found a quoting bug in the test itself for a directory named `'`; its seed is kept in `backend/rust/proptest-regressions/engine/seatbelt.txt`.

#9726 cases covered here with a fake engine: another bot's `.env`, a file outside the workspace, another project's git history, a symlink escape, a subprocess, the inherited environment, another bot's session file, a sandbox that cannot start, and the bot's own workspace. Pinned Node has no sandbox, so there is no Node comparison: the decision requires Rust to differ.

Still open: Claude dispatch integration, the measured allowlist for the real CLI (network endpoints, Keychain and Mach services, runtime paths), CRM without a grant (needs the credential broker), Claude startup, resume and authentication under the sandbox, and 34 engines at once.
