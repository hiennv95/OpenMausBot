# Claude ToolSearch settings

The fake CLI captures the settings file and agents MCP configuration on the default Rust build with dispatch enabled and on pinned Node. Both fixtures use a temporary home that sets `ENABLE_TOOL_SEARCH` to `off`.

- `red.log` records Rust passing `true` while Node passes `off`.
- `green.log` records the release differential with ToolSearch, native skill switches, native tools, phone MCP and the prompt fixtures enabled.
- `settings.log` records the project and home precedence tests.
- `mutant.log` records the test catching an inverted repository-root check. The mutant uses the launch folder's `off` instead of the linked main checkout's `false`.
- `combined-release.log` records the release differential after merging personal skill mounts, with both fixtures enabled.
- `combined-rust-tests.log` records the invocation, prompt and turn suites against the final integrated source. The turn suite uses the pinned Node wrapper for its restart fixture.
