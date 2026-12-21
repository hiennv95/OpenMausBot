# A hidden Claude that needs an API key at startup, 22 December 2026

Pinned Node refreshes a stale Claude catalog at startup even when the instance is hidden or set to `requireApiKey`, as the built-in `claudeApi` instance is. Rust skipped both; it now refreshes them too. Default binary SHA-256 `d302bc3d08e7bd879094f2c00b4251b861f2712570f12b99e60923cfa5eb52ab`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [claude-api-red.log](claude-api-red.log) | Fails on the build before: Rust sends no frame |
| [claude-api-green.log](claude-api-green.log) | Passes |
| [startup-file.log](startup-file.log) | 45 tests, 44 pass. The full startup replay still fails: Node sends 9 `config` frames, Rust 6 |
| [unit.log](unit.log) | Rust tests |

Not covered: an instance that has no saved catalog yet, which the full replay's `claudeApi` is.
