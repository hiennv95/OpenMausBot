# Mutation coverage of credential redaction without the Node oracle

Base: `033014cc`. Linux x86_64, rustc 1.97.0, cargo-mutants 27.1.0, `CARGO_BUILD_JOBS=4`. The Node oracle tests (`upstream_redaction_gaps`, the oracle case in `secret_properties`) cannot run in this environment, so they were skipped; everything here uses Rust tests only.

| Log | Result |
| --- | --- |
| [cargo-mutants-lib-tests.log](cargo-mutants-lib-tests.log) | 152 mutants of `template_privacy/credentials.rs` against the library, `template_privacy` and `secret_properties` tests: 85 caught, 39 missed, 5 timeouts, 23 unviable |
| [cargo-mutants-missed-with-bin-tests.log](cargo-mutants-missed-with-bin-tests.log) | The 39 again with the binary's tests added: 12 more caught, 26 missed |
| [cargo-mutants-after-golden-tests.log](cargo-mutants-after-golden-tests.log) | The 26 against two new tests: 18 caught, 8 missed |

New tests in `credentials.rs`: `pins_the_jwt_glued_google_and_key_lead_boundaries` (JWT segment lengths and trailing dashes, Google tokens glued to or touching another shape, the eight-unit floor, the `-key=` lead) and `a_credential_shape_or_secret_name_is_recognised_on_its_own` (`holds_credential`, `secret_name`). Expected strings are this build's outputs, checked by hand against each function's stated rule. Of the 8 left after them, the two eight-unit mutants (`< 8` to `<= 8` and `== 8`) are caught by an assertion added afterwards (`a-key=x`, `a-key=xy`). The other six are equivalent:

- `mask_values_whole` without `!` on the Bearer check: every non-Bearer value that reaches it is already one whole mask, so replacing it with itself changes nothing.
- Three mutants of `end > second + 1` in `jwt_spans`: `bytes[second]` is always the dot, so the dash-trimming loop stops there under each variant.
- `<` to `<=` on both sides of the glued test in `mask_glued_google`: a Google token's greedy body absorbs any following letter or digit, and `\b` before `ya29` needs a non-word character, so a shape cannot end exactly where a token starts or start exactly where it ends.

Found, not changed: in `sk-proj-abcdefghijklmnopya29.a0…`, the `sk-` shape takes `ya29` and stops at the dot, and the Google pattern needs a word boundary before `ya29`, so the token's body after the dot stays visible. Pinned Node keeps the whole Google token, so Rust still shows less than Node.

## Ask decisions (`claude_dispatch/asks.rs`)

[cargo-mutants-asks.log](cargo-mutants-asks.log): 131 mutants against the binary's `workspace::claude_dispatch` tests: 43 caught, 67 missed, 21 unviable. The misses are spread through `Asks::permission`, `Asks::judge`, `Asks::mcp`, the ordered card writer and the card helpers. These paths need a running turn with a held workspace lease, and their behaviour is checked by the ask-grants differential against pinned Node, which this environment cannot run. Nothing was changed here. Running the same command beside the differential on the Mac would show which of the 67 that suite catches; a Rust harness for a running turn would be needed to pin the rest without Node.
