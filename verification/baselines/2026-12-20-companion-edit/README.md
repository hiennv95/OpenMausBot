# Native Companion conversation edit and retry

Pinned Node `0674580efe916bd6853dcaa52ec452f4b052f10b` is the oracle. The fixture uses isolated data, a fake Claude CLI, and ephemeral pairing credentials. The default-feature Rust binary uses the encrypted native Companion connection with Claude dispatch enabled for this fixture.

- `red.log`: the pre-fix release rejected a paired edit with HTTP 403. Node returned the expected HTTP 409 for an omitted thread when the bot had two conversations.
- `green-debug.log`: the fixed default-feature debug binary matched Node on the 409, an explicit edit of the unselected conversation, its sibling parent, exact in-flight retry receipt, conflicting send ID response, and the selected conversation's unchanged history. One fake turn ran. The existing Companion Stop label differential passed in the same run.
- `mutant-companion-as-local.diff`, `mutant-companion-as-local.log`: treating an authenticated Companion edit as a local desktop edit bypassed the missing-thread check. The test caught its HTTP 404 instead of 409.
- `red-first.log`, `red-seed.log`, `red-node-pending.log`: preliminary runs exposed the wrapper's command syntax, the fixture page's selected source, and the exact pending receipt returned by Node.

The fixture covers format 3. Format 2 Companion edits, Bot API retry, and Android rendering need separate evidence.
