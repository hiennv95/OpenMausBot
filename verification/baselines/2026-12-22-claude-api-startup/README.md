# A hidden Claude that needs an API key at startup, 22 December 2026

Pinned Node refreshes a stale Claude catalog at startup even when the instance is hidden or set to `requireApiKey`, as the built-in `claudeApi` instance is. Rust skipped both; it now refreshes them too. Default binary SHA-256 `d302bc3d08e7bd879094f2c00b4251b861f2712570f12b99e60923cfa5eb52ab`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [claude-api-red.log](claude-api-red.log) | Fails on the build before: Rust sends no frame |
| [claude-api-green.log](claude-api-green.log) | Passes |
| [startup-file.log](startup-file.log) | 45 tests, 44 pass. The full startup replay still fails: Node sends 9 `config` frames, Rust 6 |
| [unit.log](unit.log) | Rust tests |

Not covered: an instance that has no saved catalog yet, which the full replay's `claudeApi` is.

## The built-in instance, same day

`claudeApi` is not in `config.json`: Node adds it to a fleet that has a product engine. With no saved list and no `claude` on `PATH`, Node saves the bundled list as unconfirmed. Rust now adds the same instance, refreshes a Claude instance with no saved list, and saves it unconfirmed when the CLI is not found. Binary SHA-256 `bba64a9d7e499af3a040224c1555ba1b47219a8db364fe2a77715c37b6af4a8d`.

[startup-file-builtin.log](startup-file-builtin.log): 45 tests, 44 pass; the full replay now has 7 Rust frames against 9 from Node. In a one-off run with a temporary check, the saved `claudeApi` list matched Node's, unconfirmed flag included; that check is not in the test file.
