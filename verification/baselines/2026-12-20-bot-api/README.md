The existing desktop key differential passes with the default release selected
via OMB_RUST_BOT_API_BIN. The other transcript test in default-release.log uses
its usual contract fixture and is not evidence of production execution.

The new differential checks both switch routes against pinned Node for invalid
boolean fields and nonobject JSON. red.log shows the former generic error.
debug-green.log shows both key management checks passing. mutant-string.diff
and mutant-string.log show that reporting a string input as a number fails the
same differential. The final combined release results are recorded in
../2026-12-20-round3/. All keys were generated in disposable test workspaces.
Setup logs retain the original fixture and compile failures.
