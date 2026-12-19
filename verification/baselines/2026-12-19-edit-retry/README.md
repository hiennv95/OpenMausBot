# Desktop edit and automation retry

The default release exposes the desktop edit route when
`OMB_CLAUDE_DISPATCH=1`. The route shares validation and receipt lookup with
the contract fixture, stores a sibling on the original branch and dispatches it
through the ordinary Claude runner. Tests use pinned Node and fake Claude with
isolated workspace directories and fake desktop tokens.

- `red.log` captures both formats before promotion. The original strict JSON
  request helper fails on the missing route's empty response.
- `green-debug.log` and `automation-green-debug.log` capture the initial four
  passing debug cases. `release-green.log` exercises the same cases on the
  default release binary.
- `mutant-retains-wait.diff` and `mutant-retains-wait.log` show the assertion
  catching a changed edit that wrongly retains the automation wait ID.
- `mutant-send-envelope.diff` and `mutant-send-envelope.log` show both layouts
  reject the normal send response envelope on an edit.
- `setup-stale-fixture.log` and `setup-node22.log` preserve earlier setup
  failures. The latter selected the wrong Node executable.

The differential covers malformed fields, missing or non-user sources, wrong
thread and owner, busy edits, rollback on a failed durable branch update,
duplicate concurrent requests, live branch and message frames, settled history,
Rust restart and Node reopen. For a retry of an automation line, identical text
retains the stored wait ID and changed text clears it. Both cases reject a
client-supplied wait ID. Companion edits, Bot API retries, other provider
execution and full Data draft parity remain open.

Run with Node 26 and the default release binary:

```sh
OMB_RUST_EDIT_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='editing a request on format|retry on format' \
  backend/rust/tests/differential/task-writes.test.mjs
```
