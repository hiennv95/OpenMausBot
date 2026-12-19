# Stored avatar at desktop bot creation

The existing creation trace now seeds a fixture PNG and supplies its URL in the
saved profile defaults. It also asks for a missing image. The pinned Node
comparison covers the create response, SSE, disk, restart, and Node reopen.
The format 2 trace also runs with dispatch off. Fake Claude and temporary
fixture data are used throughout.

- `red.log` records 501 instead of Node's 400 for a missing image.
- `green.log` includes the three creation traces and both unchanged profile edit traces.
- The missing-file check is shared with profile edits. Removing just the
  creation call allows an invalid reference and is caught by the same trace.
- `setup-local-deps.log` records the initial worktree dependency setup failure.

Smart setup still needs the provider side-job runner, privacy-aware suggestion
basis, persisted pending state, and message patches. The special setup request
remains guarded. The scope here is stored avatars only.

With Node 26 and a default binary, run:

```sh
OMB_RUST_DISPATCH_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='bot creation without smart setup|bot profile edits, validation' \
  backend/rust/tests/differential/conversation-writes.test.mjs
```
