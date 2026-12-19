# Memory topic-header parity

Pinned Node0674580efe916bd6853dcaa52ec452f4b052f10b supplies all expected
metadata through `verification/memory-topic-headers.mjs`. No expected values
are derived from the Rust implementation. The original memory startup
comparison is strengthened by seeding the same topic corpus before the Node
memory-capture turn; its exact memory-section comparison remains intact.

Initial14-case capture/red/release-red expose over-stripping of inline alias
brackets and ECMAScript-versus-Rust whitespace handling (BOM and NEL). Adding
six line-terminator controls exposes dot/newline and repeated-CR differences.
All20 captured cases remain in the final fixture and unit comparison.

- capture.log and capture-line-terminators.log: reference fixture generation.
- red.log and release-red.log: original Rust header/prompt failures.
- line-terminators-red.log: expanded fixture fails before the line parsing fix.
- green.log: first14-case candidate passes; green-complete.log retains a failed
 20-case candidate that incorrectly accepted a trailing line separator.
- green-final.log: all20 cases and existing memory unit tests pass.
- mutant-{whitespace,brackets,line-dot,crlf}.diff/log: each behavior-changing
  mutation is caught by the unchanged fixture assertion, rather than a compiler
  failure or an injected failing assertion.
- release-build.log/release-green.log: default release and exact prompt
  comparison after Node capture, fake CLI only, jobs4, no fixture feature.
- clippy.log/lint.log: denied-warning checks on the changed Rust/JS.

Only parser behavior changes here. Unicode filename collation and the complete
memory write/search/upkeep lifecycle remain open.
