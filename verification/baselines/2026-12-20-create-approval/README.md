# Approval validation at desktop bot creation

Both storage formats compare the exact pinned Node refusal bodies for explicit
or inherited Custom approval and for malformed approval settings. Each request
also checks the original `bots.json` bytes. The fixture disables Claude dispatch
and uses temporary data and fake credentials.

- `red.log` records Rust returning 501 for Custom approval where Node returns 403.
- `green.log` covers both storage formats with a default debug binary.
- `mutant-custom-status.diff` changes the Custom approval response to 400.
- `mutant-custom-status.log` records both formats rejecting that change.

The public creation route still guards Auto approval. The desktop permission
flow for Custom approval remains open.

With Node 26 and a default binary, run

```sh
OMB_RUST_DISPATCH_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='bot creation refuses invalid approval' \
  backend/rust/tests/differential/conversation-writes.test.mjs
```
