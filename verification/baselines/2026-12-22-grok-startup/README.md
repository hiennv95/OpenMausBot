# Grok model list at startup, 22 December 2026

At startup pinned Node lists Grok's models without starting Grok: the bundled manifest's, those `config.toml` names under `[model.<id>]`, its `[models] default`, and those of the model servers on this computer. Rust now does the same. Default binary SHA-256 `9778828bea2b73165ee86aa97dc1f2859b0058639856afece244858bc449d944`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [grok-red.log](grok-red.log) | Both cases fail on the build before |
| [grok-green.log](grok-green.log) | Both pass |
| [startup-file.log](startup-file.log) | 43 tests, 42 pass. The full startup replay still fails: Node sends 9 `config` frames, Rust 5 |
| [unit.log](unit.log) | Rust tests |

Not covered: a downloaded model manifest, a Grok instance with its own `environment`, Bot Box and Cloud roles.
