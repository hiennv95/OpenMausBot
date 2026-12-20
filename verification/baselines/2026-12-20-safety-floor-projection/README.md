# Standalone safety-floor status

The standalone owner endpoint now reports the same `safetyFloor.enabled`
setting as pinned Node. The projection shares the switch with Rust's existing
Ask-mode gate. The fixture exercises an unset field, an explicitly enabled
field, and a disabled field with an enabled environment override surrounded by
JS whitespace. The first two cases use pinned Node's actual owner endpoint. The
third calls pinned Node's environment resolver in an isolated subprocess because
the Node fixture launcher filters engine host environment variables.

```sh
OMB_RUST_STARTUP_SSE_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern="standalone safety-floor config" verification/startup-catalog-replay.test.mjs
```

Run through Node 26. Dispatch stays off, with one repository fake Claude CLI and
temporary workspaces. `red-isolated.log` records that the old Rust endpoint
omitted the field in all three cases. `green.log` records all three passing in
the default debug build. The mutant restores host-language trimming. The
environment override test catches it while both stored-setting cases pass.

Startup config SSE remains open. The complete standalone status validator
still requires `box`, `browserEngine`, `composio`, `decider`, `fleet`,
`helpers`, `imageGen`, `managedPolicy`, `threadTitles`, `toolGroups`, and
`waitingForRoom`. These fields come from settings and runtime services. They
need owner and client projection checks before Rust can emit complete config
frames.
