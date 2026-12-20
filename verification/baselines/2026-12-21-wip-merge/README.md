# Merge of the saved Rust work

- The migration plan and readiness audit are historical snapshots. The startup profile regression log is preserved with the existing live-events evidence.
- The snooze/wake, Bash activity, Stop grace, prompt/time/Stop, memory/registry, banner and sandbox branches are recorded in merge ancestry. The baseline already covers the corresponding behavior or, for the sandbox, the fixture-only audit.
- The cache, announcement and performance diagnostics drafts are compiled for unit tests. The release routes still require runtime integration.

`draft-tests.log` records the 22 focused tests. `release.log` records the default build. `release-differential.log` compares the opt-in dispatch path with pinned Node using the fake CLI.
