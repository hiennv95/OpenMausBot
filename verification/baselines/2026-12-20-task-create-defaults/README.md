# Implicit desktop task creation

The regular backend matches pinned Node on formats 2 and 3 when a task follows
its bot model. An omitted `select` activates the new task. An omitted
`approvalMode` inherits the bot's saved approval mode, auto-approval, and
always-allow list. Explicit Ask still starts with an empty list. The
differential uses a Custom bot with a fake Read grant and checks invalid
select values, exact creation and retry results, the bot SSE event, stored
rows, restart, and Node reopen with Claude dispatch off for creation.

When a different new-thread model is saved, Rust returns 409 without changing
the roster, generation, or snapshot for an implicit request. The fixture
confirms that pinned Node uses the saved Opus model. Rust's equivalent
provider availability and model fallback policy remains open.

- `red.log` records Rust rejecting requests with the omitted fields.
- `model-guard-red.log` records Rust creating a task on Sonnet when Node
  uses the stored Opus selection.
- `green.log` records the implicit and explicit creation cases.
- `admission-green.log` records the exact route list, malformed request,
  and unchanged workspace checks.
- `recovery-green.log` records both readers recovering the selected
  task and its roster at the two commit checkpoints.
- `mutant.diff` and `mutant.log` record both storage formats catching
  forced Ask and loss of the inherited Read grant.
- `model-guard-mutant.diff` and `model-guard-mutant.log` record the saved
  model fixture catching removal of the refusal.
