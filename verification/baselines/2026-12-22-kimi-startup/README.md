# Kimi model list at startup, 22 December 2026

At startup pinned Node lists Kimi's models without starting Kimi: the models of the manifest it ships, those `config.toml` names under `[model.<id>]` or `[models.<id>]`, and those of the model servers on this computer. It saves the list and sends one `config` frame. Rust now does the same.

Default binary SHA-256 `c413d315f02c719c7a03ca3f54aa871d9a2b8a4c180824f1d9ac0b3124f82c4f`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [kimi-red.log](kimi-red.log) | Both Kimi cases fail on the build before |
| [kimi-green.log](kimi-green.log) | Both pass: no `config.toml`, and one with own, duplicate, local-server and malformed entries |
| [mutant.log](mutant.log) | A build that keeps `ollama/…` entries fails the second case |
| [startup-file.log](startup-file.log) | 36 tests, 35 pass. The full startup replay still fails: Node sends 9 `config` frames, Rust 2 |
| [unit.log](unit.log) | 615 passed, 0 failed, 12 ignored |

Not covered: a downloaded model manifest (Rust then leaves the saved list alone), a Kimi instance with its own `environment`, and Kimi under a Bot Box or a Cloud role.
