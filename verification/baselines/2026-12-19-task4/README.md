# Invocation, time, configured paths and Stop cost

Reused bbc1256f (token file), fecc31d7 (time/path/interrupt cost),
5b854566 (engine environment), d71d0560 (new differential fixtures).
Fake Claude only, isolated temporary directories; dispatch remains opt-in.

- token-red.log: token path assertion fails before source changes.
- token-green.log: invocation 13 and prompt 2 golden tests pass.
- round2-red.log: default binary lacks time line and prints canonical data paths.
- round2-debug.log/json: exact system prompt and time line match in debug build.
- stop-red.log: Node reports 0, original Rust reports null.
- stop-debug.log: fake CLI cooperative Stop reports 0 in both backends.
- clock-green.log: six timezone tests pass, including ICU alias and offset.
- token/clock/stop-mutant.diff and .log: changed folder, zero offset and
  zero cost changed to 1 are each caught by an assertion.

Commands use PATH=/opt/homebrew/bin:/tmp/omb-parity-build-tools:$PATH,
CARGO_BUILD_JOBS=4. Node is 26.13.0; the system /usr/local/bin/node is too old.
The first fixture launch with that old Node failed and was rerun with Node 26.
The added configured-path fixture checks the File locations prompt section:
canonical cwd in the raw CLI dump is legitimate and is also supplied by Node.

Phone and data MCP servers remain absent in Rust dispatch. The differential
reports that gap; this task does not claim those drivers are implemented.
Pinned Node hashes bot + NUL + thread for its 24-hex hook-token directory;
Rust now uses precisely that location and atomic token replacement.

Default release validation: `release-build.log` builds with no fixture feature;
`round2-release.log/json` confirms exact full system prompt, configured prompt
paths and timezone lead; `stop-release.log` confirms Node0 equals Rust0.
The final clock assertion preserves the numeric UTC offset, masking only the
wall-clock date/minute (stronger than the imported d71 fixture).

The token/clock/path/cost behaviour mutants supersede the older forced-failure
mutation evidence: no assertion is injected to cause a failure.
`env-unit-green.log` pins the per-run tag and removal of the dispatch switch;
`env-mutant.diff/log` changes that filter's key and is caught. The initial
round2-debug failure on missing OMB_ENGINE_TAG led to reusing 5b854566's host
preparation; all final release environment key/value assertions pass.
