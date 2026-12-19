# Profile history whitespace

Pinned Node `server/profile-versions.ts` uses JavaScript `\s` for its one-line
history summaries. Rust split_whitespace retained BOM and removed NEL instead.
The existing full format2/3 differential now also edits a description containing
both characters and retains every original assertion. No real service or token
is used. Dispatch stays opt-in.

- red.log: both layouts disagree with Node's persisted history row.
- unit-red.log: the exact BOM/NEL summary differs before the fix.
- unit-green.log and unit-restored.log: all whitespace assertions pass.
- release-build.log and release-green.log: default release, jobs4, both formats
  pass the complete profile differential, including restart and Node reopen.
- mutant-nel.diff/log: treating NEL as whitespace changes observable history and
  is caught by the unit test. The mutant builds and is restored.
- setup-stale-frame.log: the first fixture placement allowed a later repeated
  soul patch to match an older SSE frame. The added description edit now runs
  last, preserving the original assertions and their sequence.
- fmt.log records the initial new-test formatting check; fmt-green.log passes.

Reproduce the differential with OMB_RUST_DISPATCH_BIN pointing to the default
release binary using verification/with-upstream.mjs and test-name-pattern
`bot profile edits, validation`. Companion calls and splitting UTF16 surrogate
pairs at the history truncation boundary remain unverified.
