# Qwen model list at startup, 22 December 2026

At startup pinned Node lists Qwen's models from `~/.qwen/settings.json` without starting Qwen. Each route is named as Qwen's ACP names it, and a route that two providers share gets a hashed id that leaves out credentials, query and fragment of its endpoint. The models of local model servers stand in for Qwen's own route to them. A setting Qwen cannot read keeps the saved list for the next start. Rust now does the same.

Default binary SHA-256 `1a93d0cad80d08daf2eac4470f295da70b8c1a04fbe3faa91466ffe6ab0eb083`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [qwen-red.log](qwen-red.log) | The three Qwen cases fail on the build before |
| [qwen-green.log](qwen-green.log) | The three pass: no settings, named models with shared routes, an unreachable endpoint |
| [mutant.log](mutant.log) | A build that keeps an endpoint's password in the route identity fails the second case |
| [startup-file.log](startup-file.log) | 39 tests, 38 pass. The full startup replay still fails: Node sends 9 `config` frames, Rust 3 |
| [unit.log](unit.log) | 615 passed, 0 failed, 12 ignored |

Not covered: provider names that are array indices, which JavaScript lists first; a Qwen instance with its own `environment`; Qwen under a Bot Box or a Cloud role.
