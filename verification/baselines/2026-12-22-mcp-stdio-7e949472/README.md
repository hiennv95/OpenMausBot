# Pinned MCP stdio tools at 7e949472

Base: `codex/rust-backend-replay-baseline` at 967545d0. Upstream: `7e949472abb5b3d55549423665845e325070de2a` (v0.1.213). Run on macOS arm64 with Node v26.13.0 and pnpm 10.33.0, in the temporary extraction `verification/with-upstream.mjs` makes and removes.

Command:

```bash
node verification/with-upstream.mjs node --test --test-name-pattern="MCP stdio" verification/upstream.test.mjs
```

## Evidence

- `upstream-mcp-stdio.log`: 2 tests, 2 pass. The pinned source `scripts/mcp-server.ts` answers `tools/list` with exactly the tools the inventory names in `contracts.mcpStdioTools`, and the CLI and desktop bridge declarations still match.

This replaces the 2026-12-15 logs for this check, which ran against upstream `0674580e`. It runs the source server, not a packaged one, so the packaged MCP smoke stays open.
