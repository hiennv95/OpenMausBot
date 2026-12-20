# Standalone image-generation status

The owner `GET /api/config` response describes image provider selection and
readiness using the media credential resolution also used by video status.
The differential compares defaults, automatic connection priority, a
configured custom fallback, dropped credential-like model inputs and duplicate
fallbacks, and rejection of remote HTTP custom URLs. An invalid custom URL
leaves the saved provider and model visible with readiness false, as Node does.

```sh
OMB_RUST_STARTUP_SSE_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern="standalone image config" verification/startup-catalog-replay.test.mjs
```

Use Node 26. The fixtures use fake keys, the repository fake Claude CLI and
isolated workspaces. No image generation request is made. `red.log` records the
missing field on the previous release. `green.log` records the fixture against
the updated default debug build. `mutant-duplicate-fallback.log` records the
failed comparison when a second slot with the same normalized model remains
visible.

Connected Higgsfield readiness needs the Higgsfield MCP runtime. Live image
generation and paired-client
projection and full startup configuration replay remain open.
