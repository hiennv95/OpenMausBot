# F3: no Enterprise-licensed code in the open-source edition

macOS arm64, 2026-12-24, on 1ecf7dc3. The project owner dropped one condition the same day: **the Docker image was not test-built**. Its build context excludes `enterprise` and the image workflow checks for it; neither was run here.

- **Source:** no file of `backend/rust/src` names Enterprise code. Pinned Node boots as the open-source edition without `enterprise/` (`oss-baseline`); the default Rust backend refuses hosted workspace settings and serves with every outside connection refused (`hosted-independence`): 3 pass, 0 fail. `server/enterprise.test.ts` and `server/brand.test.ts`: 19 pass.
- **Rust dependencies:** all 221 crates of the all-features graph come from crates.io and declare a licence that `backend/rust/deny.toml` allows, `webpki-roots` by its named exception. Read from `cargo metadata`; `cargo-deny` itself is not installed here and was not run.
- **JavaScript dependencies:** the declared licences of the installed packages were listed. None is under the OpenMausBot Enterprise License. `@cursor/sdk` and `@anthropic-ai/claude-agent-sdk` carry their vendors' own terms, as they do upstream; `khroma` declares none in its package file.
- **npm package:** assembled for real with `build-npm-package.mjs` from the bundle and UI of 23d149b7 (the packaged sources are unchanged since): 877 files, no `enterprise` path. Of 54 long string literals in `enterprise/server`, 4 occur in it: two generic ones, and `installation_removed` and `session_role_changed`, which the open-source `server/` uses itself. The same search over `enterprise/` finds the Enterprise strings, so it does work.
- **Desktop package:** the unsigned macOS arm64 package was checked in `../2026-12-23-f4-packaging/`.
- **Guards:** `after-pack`, `oss-distributions` and `prepare-omb-backend` tests: 30 pass, 0 fail. `afterPack` stops any desktop package, on every platform, that holds an `enterprise` path.

Not checked: signed, Windows and Linux packages, which do not exist yet. The guard covers them when F4 and R2–R4 build them.
