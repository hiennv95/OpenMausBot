# Standalone decision and extraction settings

The owner `GET /api/config` response now projects the decision and extraction
provider, readiness, key source, jobs, and timeouts. The tests read both
backends on isolated Node-created workspaces. They cover defaults, the shared
OpenRouter key, Workers AI precedence and timeout settings, a custom decision
gateway with separate extraction, the Gemini fallback when a shared key cannot
be used, and the disabled switch with saved credentials.

```sh
OMB_RUST_STARTUP_SSE_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern="standalone helper config" verification/startup-catalog-replay.test.mjs
```

Use Node 26. Only fake keys and the repository fake Claude CLI are available
to these fixtures, with dispatch off. `red.log` records both fields omitted by
the previous default release. `green.log` is from the isolated default debug
build. The mutant drops the OpenRouter endpoint restriction on shared-key
availability, which the fallback fixture catches.

This slice projects the status of configured helpers. Provider requests, the
included relay lifecycle, paired-client projection, and complete startup SSE
remain open. Rust blanks a custom base URL carrying inline HTTP credentials.
