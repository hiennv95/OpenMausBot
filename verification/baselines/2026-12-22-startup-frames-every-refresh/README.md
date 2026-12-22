# One startup `config` frame per refresh that ran, 22 December 2026

Base: `codex/rust-backend-replay-baseline` at 042276da. Upstream: `7e949472` (v0.1.213). macOS arm64, Node v26.13.0, Rust release build with `CARGO_BUILD_JOBS=4`. Binary SHA-256 `854e4f18fc2681dd2193557e88d71f10e7413b5f9c1015d8b5c1d117cf64fa5c`.

## What pinned Node does

`server/index.ts:2824-2834` broadcasts one `config` frame when each instance's `startupModelRefresh` settles. `openStartupModelCatalog` (`server/startup-model-catalog.ts:206-250`) returns that promise as `.then(() => undefined, () => undefined)`, so it settles whether the read worked or not, and a read that fails saves nothing. An instance whose saved list is fresh gets no promise and no frame. All nine frames in the full replay come from that loop: claude, claudeApi, grokBuild, grok, chatgpt, qwen, hermes, cline and pi. Their payloads are identical.

This corrects `2026-12-22-startup-frame-sources`: Node does send a frame for a read that saved nothing. Its probe turned engine groups off and still saw nine Node frames, which this trace explains.

## What changed in Rust (`src/workspace/provider_startup.rs`)

- `save_refresh` announces every refresh that ran and writes a list only when it has one.
- `hermesAgent` instances are refreshed as a read that returns nothing: Rust has no Hermes model reader yet.
- `codex` instances with no `endpoint` or `managed` that the anonymous native refresh does not serve, such as the ChatGPT plan, announce one frame and write nothing: Rust does not read a plan's models from the account yet.

## Evidence

| Log | Result |
| --- | --- |
| [green-startup-file.log](green-startup-file.log) | `verification/startup-catalog-replay.test.mjs`: 45 tests, 45 pass. Before the change the same file had 44 of 45 (`2026-12-22-startup-frame-sources/startup-file.log`), the full replay failing 9 Node frames against 5 |
| [mutant-no-frame-without-list.log](mutant-no-frame-without-list.log) | The previous `save_refresh`, returning before it announces when there is no list: the full replay fails with 5 Rust frames |
| [typed-code-session.log](typed-code-session.log) | `the default Rust standalone typed-code session matches pinned Node over HTTP`: `startup` and `workspace` now match. It still fails on `paired`, the `botLink`, `botMove` and `move` capabilities Rust does not implement (deviation registry, B3) |

`cargo fmt --check` and `cargo clippy --locked --all-targets -- -D warnings` pass. [cargo-test.log](cargo-test.log): `node verification/with-upstream.mjs cargo test --locked --manifest-path backend/rust/Cargo.toml --no-fail-fast`, default features, 39 suites, 504 pass, 0 fail, 11 ignored.

No state-machine logic changed, so there is no new property test: the pinned Node replay is the reference.

## Still open

- Hermes and ChatGPT plan model reads: the frame count matches, the saved lists do not when those reads succeed on Node.
- Native Codex announces only when it writes the official cache, and judges freshness by that cache rather than each instance's own entry as Node does.
- Other ACP engines Node refreshes at startup (`resolveModels` in `server/drivers/acp/core.ts:351`) and that Rust does not list.
