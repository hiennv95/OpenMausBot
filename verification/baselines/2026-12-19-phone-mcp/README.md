# Phone discovery and native tool dispatch

Reference: `verification/upstream.lock`, extracted unchanged to a disposable fixture. Tests use only the repository fake Claude CLI, temporary fixture data/HOME and executable fake ADB. No real phone, service, credentials or keychain was used.

Debug verification is complete; combined default release verification is pending. `OMB_CLAUDE_DISPATCH=1` remains required. This does not close #9726.

- `red-pinned.log`: pinned Node returns actual phone discovery while Rust reports not ported.
- `claim-red.log`: whole-turn claim expects 200 but Rust returns 501.
- `invocation-red.log`: captured default release omits the phone mount.
- `native-tools-red.log`: captured default release refuses configured nonempty native tools, so no reply is stored.
- `green-all.log`: existing harness MCP differential (3 tests) plus new phone tests (3) pass. Phone tests compare exact pinned Node discovery JSON and claim behavior. They also call Rust's real authenticated claim endpoint through the Rust stdio server and prove revocation prevents another ADB process.
- `invocation-debug.log/json`: both actual Node and Rust fake Claude turns call the mounted phone server; a fake ADB invocation counter proves each executed it once before completing. Phone and agents are mounted; data remains missing. Prompt bytes match exactly. Default tools/disallowedTools flags and values match.
- `native-tools-debug.log/json`: configured Bash/Read and WebFetch disallow lists match pinned Node's argv and dispatch completes.
- `clippy.log`: library and tests checked with warnings denied.

Caught behavior mutants, with diffs and raw logs:

1. `mutant-wireless-filter`: permits unpaired network ADB transports; exact Node device list comparison fails.
2. `mutant-claim-bypass`: skips the per-call claim; revoked token runs ADB again and the boundary assertion fails.
3. `mutant-contention`: ignores another live turn's claim; expected 409 becomes 200.
4. `mutant-mount-omission`: removes the product phone mount; actual fake Claude fixture fails the second ADB invocation assertion.
5. `mutant-native-tools-guard`: restores the original explicit-empty-tools restriction; actual fake Claude fixture fails because Rust never stores its reply.

All mutants are restored. Earlier setup/diagnostic failures are retained separately. In particular a fixture instance `environment` was rejected by the existing provider resolver; final phone fixtures export their fake ADB path from owned fake-CLI wrappers, so they exercise no unsupported custom-account environment path. The MCP entry point runs its blocking stdio session on a worker to allow asynchronous capability validation and bounded ADB subprocess cleanup.

Reproduce after integrating, with Node 24+ and the default release binary. `OMB_TEST_NODE` must be an absolute executable path because the phone oracle deliberately clears its environment and gives fake ADB a restricted PATH:

```sh
OMB_RUST_DEFAULT_BIN=/absolute/path/to/omb-backend OMB_PHONE_MCP_FIXTURES=1 node verification/with-upstream.mjs node verification/engine-invocation.mjs /tmp/phone-release.json
OMB_RUST_DEFAULT_BIN=/absolute/path/to/omb-backend OMB_NATIVE_TOOLS_FIXTURES=1 node verification/with-upstream.mjs node verification/engine-invocation.mjs /tmp/native-tools-release.json
OMB_TEST_NODE="$(node -p 'process.execPath')" CARGO_BUILD_JOBS=4 node verification/with-upstream.mjs cargo test --manifest-path backend/rust/Cargo.toml --test phone_discovery --test harness_mcp
```

Scope remains partial: `status` is functional, including the no-device response. Read-screen, screenshot, app operations, typing/tapping, batches and other phone actions remain explicit errors; no such mutation runs. USB takeover-enabled configuration refuses dispatch, rather than ignoring the person's hold: person hold/wait/hand-back and associated routes are not implemented. Hosted/cloud environments omit the USB phone; full cloud routing remains unqualified. Data remains unmounted until the DuckDB engine, access boundary, tool handlers and lifecycle are ported. Provider custom environment/account/endpoint configuration remains unsupported. No native-tool availability changes grant an outside-workspace filesystem read automatically; existing Ask approval handling remains in effect.
