# Engine invocation parity (P0)

Pinned oracle: 0674580efe916bd6853dcaa52ec452f4b052f10b.

## Result

- Builder: `ClaudeInvocation::build` already matches the pinned goldens. `tests/claude_invocation.rs` gains `matches_the_pinned_invocation_summary_field_by_field` (flags, flag values, env names, MCP servers, hook events, system prompt halves). `claude_invocation` 13/13, `prompt` 2/2 (`golden-tests.log`).
- Mutants (`mutants.tsv`): 21 of 21 caught (15 driver flags, agents/phone/data MCP, system prompt, volatile prompt half, hook settings).
- fmt, `cargo build --release` and clippy `-D warnings`: exit 0 (`gates.txt`).
- Differential on the default release binary (`OMB_RUST_DEFAULT_BIN`): NOT COMPLETED. Three attempts failed before reaching Rust because the pinned Node server did not become ready within `hostTimeout(20_000)` at load average 51-57 (`differential-default.log`). Re-run when the host is quiet.
- `full-tests.log` was run without `verification/with-upstream.mjs`, so every test that needs the pinned source fails with "run Cargo tests through node verification/with-upstream.mjs". No claude_invocation or prompt test failed.

## Open gap

Release dispatch (`workspace/claude_dispatch/prepare.rs`) passes `Integrations::default()`, so the default binary omits the agents, data and phone MCP servers and the hook settings. Recorded in `verification/deviation-registry.md`.
