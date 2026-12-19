# Message pin persistence on the default backend

The ordinary desktop conversation route is already mounted. A new differential runs the original pin lifecycle on the default binary with both storage formats. Format 2 opts in to the existing Claude dispatch switch but sends no turns. Format 3 works without the switch. Both sides use a Node-created fixture and isolated data. The existing contract-format-3 assertions remain in their original case.

- `red.log` shows Node mirroring the selected task's message pin on the inline bot while Rust drops it. Format 3 passes.
- `debug-green.log` shows both formats passing the full differential. It covers invalid cross-conversation pins, exact bodies and SSE, an injected save failure, pin clear, storage comparison, Rust restart and Node reopen.
- `mutant-selection.diff` removes the inline selection mirror. The resulting default debug binary fails the format-2 disk assertion.
- Setup and exploratory observations are retained. The first run lacked local Node dependencies. The subsequent trials exposed the fixture-only format-3 roster implementation assertion and the incorrect assumption that an inline roster omits the active pin. The final test compares to actual pinned Node disk state without changing the contract test.

Reproduce after a default build:

```sh
OMB_RUST_MESSAGE_PIN_BIN="$PWD/backend/rust/target/release/omb-backend" \
  node verification/with-upstream.mjs node --test --test-name-pattern='default message pin' \
  backend/rust/tests/differential/task-writes.test.mjs
```
