# Phone status error-path qualification

Pinned reference is unchanged `verification/upstream.lock`. Every executable phone call sets `OMB_ADB_PATH` to an owned executable fixture. The missing-interpreter case selects an executable fake script with a nonexistent fixture-only shebang; it never falls through to a host ADB. The timeout case executes only `/bin/sleep`, not a phone command. The empty-device case also uses executable fake ADB.

- `red.log`: Node returns `spawn <fixture-adb> ENOENT`; Rust previously returned a generic startup error.
- `green-after-mutant.log`: all five phone tests pass, including exact Node comparisons for nonzero exit with stderr, empty stderr, missing interpreter, 12-second command timeout and success with exactly one of URL/token absent. Node's standalone claim deliberately requires both URL and token before it attempts authorization; the partial-setting cases return discovery using fake ADB. The existing both-present capability-revocation test still prevents another ADB process.
- `mutant-spawn-message.diff/log`: restoring the generic spawn-error message is caught by the missing-interpreter fixture.
- `clippy.log`: library, tests and examples checked with warnings denied.
- The initial oracle syntax setup error is retained separately.

This does not qualify other OS spawn errors, executable lookup when all candidates are absent, oversized stdout/stderr, claim-network failures or takeover hold/wait/hand-back messages. Those paths remain explicit follow-up work. The default release binary still requires a combined rebuild/rerun after this follow-up; no release build was started in this worktree.

Reproduce with an absolute Node 24+ executable: `OMB_TEST_NODE="$(node -p 'process.execPath')" CARGO_BUILD_JOBS=4 node verification/with-upstream.mjs cargo test --manifest-path backend/rust/Cargo.toml --test phone_discovery`. Omitting that setting can cause a fixture launch ENOENT on Homebrew installations because the oracle clears PATH; it is not a backend parity failure.
