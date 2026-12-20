# Native Companion conversation read marks

The same isolated format 3 workspace is copied for pinned Node `0674580efe916bd6853dcaa52ec452f4b052f10b` and the default-feature Rust backend. Requests use ephemeral encrypted Companion pairing. Claude dispatch stays off.

- `red.log`: before the fix Rust refused native paired authorization with 403, while Node returned the expected 409 for an omitted conversation.
- `green-debug.log`: the backends now match the exact refusal, read responses, refreshed snapshot and stored unread task record. Seeing a held unread thread leaves the hold intact. Reading the explicit unread conversation changes only its flag and message cursor. The selected transcript and adjacent task records remain unchanged. Both encrypted metadata differentials also pass.
- `mutant-discard-hold.diff` and `mutant-discard-hold.log`: ignoring the held-unread guard when the conversation is merely seen is caught by the unread assertion.

Native format 2 and read marks while a fake engine is still running need separate verification on the default binary.
