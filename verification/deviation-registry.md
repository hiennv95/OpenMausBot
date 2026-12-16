# Deviation registry: Rust port against pinned Node

Oracle: `milind-soni/OpenMausBot` at `0674580efe916bd6853dcaa52ec452f4b052f10b`. Each row names the test that pins the behaviour. The reviewed-by column stays empty until a person reviews the row. Types: Deliberate (Rust is correct and Node is not), Gap (Rust is missing behaviour Node has), Undecided, Gate (required by an acceptance gate).

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| Bearer token keeps pre/post text | Deliberate | milind-soni/OpenMausBot#9950 | `template_privacy::credentials::tests::removes_secrets_outside_the_publication_patterns` | Rust masks the whole Bearer token. Node pinned still leaks the text around a prefixed key. | |
| Ask-required approval vs Node `full` default | Undecided | | `backend/rust/src/workspace/claude_dispatch/prepare.rs` (hardcoded `ApprovalMode::Ask`) | Node defaults an unset bot to `full` on non-hosted workspaces. Rust requires Ask. Decide whether this stays. | |
| `commandAllowlist` on Bash cards | Gap | | `conversation-writes.test.mjs` "Ask-mode permission cards" (normalised, see comment) | The ask-grants session is closing it. Remove the normalisation when it lands. | |
| Question cards (`AskUserQuestion`, `ask_user`) | Gap | | Rust denies with Node's fallback text | Node shows a question card. Rust does not. | |
| Stop `turn.completed` cost | Gap | | "Ask-mode permission cards" (`cost: 0` vs `null`, normalised) | Node reports 0; Rust reports null. Make them match and drop the normalisation. | |
| Bot reads another project's `.env` | Gate | milind-soni/OpenMausBot#9726 | none yet | Required by the 34-bot isolation and credentials gate. Rust has no path boundary for bot files. | |
