# Native Companion task metadata

The default-feature Rust candidate and pinned Node `0674580efe916bd6853dcaa52ec452f4b052f10b` use isolated format 3 workspaces and encrypted native Companion connections. Claude dispatch is off in the metadata fixture.

- `red.log`: Rust returned an authorization 403 before it could validate the target message, where Node returned a 400 because the requested message was in another conversation.
- `green-debug.log`: the candidate matches Node's 400 and leaves the roster untouched. A valid rename and pin return 200 and appear in the refreshed phone snapshot. The selected conversation and its transcript survive the write, and the response contains no saved provider cursor. The encrypted edit/retry and Stop label differentials also pass.
- `mutant-drop-pin.diff` and `mutant-drop-pin.log`: discarding the requested pin while saving the title fails the positive response assertion.

Format 2 and additional paired metadata operations need separate verification.
