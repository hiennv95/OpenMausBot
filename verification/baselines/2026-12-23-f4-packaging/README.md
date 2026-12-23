# Desktop package with omb-backend, Node kept as the default, 23 December 2026

Tasks F4 and F3, branch `rust/team2-f4-packaging`. Checked on one Mac only: macOS 27.3, arm64, Node 26.13.0, Electron 43.8.13, rustc 1.100.0. macOS x64, Windows and Linux are not checked: the x64 Rust target is not installed here, and no Windows or Linux machine was used.

## What changed

- `electron/rust-server-child.mjs`: the Node server is the default. `omb-backend` starts only with `OMB_DESKTOP_BACKEND=rust`, per the user's decision of 2026-12-14 in `tasks/plan.md`. With `rust` chosen, a missing binary, a file that is not an executable, or a binary built for another architecture ends the start with `OMB_DESKTOP_BACKEND=rust, but …. The Node server was not started.` in `server.log`; the desktop shows its existing start-failure page. On Windows the bundled name is `omb-backend.exe`.
- `scripts/prepare-omb-backend.mjs` (`pnpm build:rust-backend`, part of `package:prepare`): `cargo build --locked --release --target <triple>` with default features and `CARGO_BUILD_JOBS=4`; Linux goes through `pinned-sqlite.sh run` and `verify`. It checks the built header against the target and stages `dist-native/omb-backend/<platform>-<arch>/` with `THIRD-PARTY-NOTICES.txt`: every crate linked into the binary (normal edges of `cargo metadata --filter-platform`), its SPDX expression, source and license files.
- `electron-builder.yml`: mac, win and linux ship `omb-backend` at the resource root and `licenses/omb-backend-THIRD-PARTY-NOTICES.txt`. The `server` resource leaves out `enterprise/**`.
- `scripts/after-pack.mjs`: a real package fails when `omb-backend` is missing, is not a regular file, is for another target, or lacks its notices, and when any `enterprise` path is under the resources.

## Evidence

- `packaged-handover-green.log`: `verification/packaged-desktop-backend.test.mjs` against `release/mac-arm64/OpenMausBot.app` (unsigned `electron-builder --mac dir --arm64`). Electron runs `verification/fixtures/packaged-backend-phase.cjs`, which uses the repository's `data-dir-lease.mjs`, `rust-server-child.mjs`, `desktop-mutation-token.mjs`, `server-child-launch.mjs` and `server-boot-probe.mjs` (byte-identical to the copies in the package's `app.asar`), the package's `server/` through `utilityProcess` and its `omb-backend`. Formats 2 and 3 (3 flipped with `backend/rust/tests/fixtures/flip-folder.mjs`):
  1. no `OMB_DESKTOP_BACKEND`: packaged Node starts, reports the open-source edition, takes the owner token over the private channel and writes the banner; `omb-backend` started beside it is refused (`workspace lease owner is still active`) while Node keeps serving; SIGTERM, exit 0, no lease left;
  2. `rust`: on a taken port the child exits and the next port serves; Rust reads Node's banner, writes another, rejects an unported bridge with `OMB_RUST_BACKEND_UNSUPPORTED`, and a Node child started beside it is refused; SIGTERM, exit 0, no lease left, data-format marker unchanged;
  3. default again: packaged Node reads Rust's banner and writes;
  4. `rust` again: Rust reads what Node wrote and writes.
  A third test sets `OMB_RUST_BIN` to a missing path and to an x64 Mach-O: exit 1, the explicit message, no server listening.
- `packaged-handover-mutant-rust-default.log`: with the old Rust default put back, the format 2 run fails on `the default desktop backend is Node`.
- Faults caught by `afterPack` while packaging: without the `enterprise/**` filter, `Enterprise-licensed code in the open-source package: server/enterprise`; without the staged binary, `ENOENT … Resources/omb-backend`.
- Enterprise check on the final package: no path named `enterprise` in the resources or `app.asar`; `backend/rust/src` never mentions it; the only matches in the binary's strings are a CA name in `webpki-roots`. Of 115 string literals from `enterprise/server/*.ts`, 18 appear in `dist-server/enterprise/server/index.js` (positive control) and only two generic ones (`text/html; charset=utf-8`, `).update(verifier).digest(`) appear in the packaged `server/`, `companion/` or `ui/`.

## Known open risks

- macOS links the system `/usr/lib/libsqlite3.dylib`. `deny.toml` ignores RUSTSEC-2026-0459 because the linked SQLite is ≥ 3.54.0; on an older macOS that a user still runs, the system SQLite may predate it.
- `package:prepare` now needs a Rust toolchain on every machine that packages, including CI packaging jobs; the workflows were not run. macOS is packaged for Apple silicon only.
- The npm package and the Docker image leave out `enterprise/` (`scripts/oss-distributions.test.mjs`); the Docker image was not built here.
- Not checked: signing and notarisation with `omb-backend` inside, the installer and updater, launching the packaged GUI (not started, to keep the person's keychain and login items untouched), macOS x64, Windows, Linux.

## Merged with 3f004ef9 (macOS arm64, Rust 1.100.1)

- `omb-backend` built by `scripts/prepare-omb-backend.mjs`; the server, UI and binary laid out as package resources, not a full `electron-builder` package. `validateOmbBackend` and `validateNoEnterprise` pass on them.
- `verification/packaged-desktop-backend.test.mjs` on those resources, Electron 43.8.13: 3 pass, 0 fail.
- `electron/*.node-test.mjs`: 3406 tests, 3391 pass, 0 fail, 15 skipped. `oxlint --deny-warnings .` clean.
- `vitest run scripts src/locales`: 1264 tests, 1090 pass, 3 fail, 168 skipped, 3 todo, and one file that does not load. They need `enterprise/`, which this checkout leaves out: with it present, `scripts/testing` is 262 pass, 0 fail, 135 skipped.
