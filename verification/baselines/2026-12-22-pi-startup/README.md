# Pi model list at startup, 22 December 2026

At startup pinned Node asks each configured Pi for its models (`pi --mode rpc --no-session`, `get_available_models`), adds the models of the model servers on this computer (oMLX, Ollama, EXO, LM Studio, Unsloth, Rapid-MLX), saves the list and sends one `config` frame. Pi runs with an agent folder of MausBot's own, seeded from the person's sign-in, providers and model settings. Rust now does the same.

Default binary SHA-256 `a594f4dd532af20749f39ae3e8732c80ff69fe6cfec3c2714f7f28da212e5c4c`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [pi-red.log](pi-red.log) | The four Pi startup cases fail on the build before |
| [pi-green.log](pi-green.log) | The four cases pass: a list, a list in omp pieces, no models, Pi not installed |
| [mutants.log](mutants.log) | Caught: omp pieces read as plain frames, server rows not replacing the engine's own, the whole `settings.json` copied |
| [differential.log](differential.log) | 336 tests: 305 passed, 6 failed, 23 skipped, 2 expected failures |

Five of the six failures are the startup and standalone gaps that were red before. The sixth, `a BotMRR team installs its rooms atomically and Node can resume them`, failed because the pinned Node verification server did not start in time. Run alone, it passed twice on this build and once on the build before.

Rust unit and integration tests: 615 passed, 0 failed, 12 ignored. They include two comparisons of the local server merge and two of the Pi agent folder, both against pinned Node.

Not covered: a Pi instance with its own `environment`, Pi under a Bot Box or a Cloud role, and `pi update --models`, which Node runs only when a person asks for a refresh.
