# Droid and Hermes startup model lists, 22 December 2026

Compared with pinned Node v0.1.213 (`7e949472`) by `verification/startup-catalog-replay.test.mjs`. Every case starts Node and the Rust backend on the same stale saved list with a fake `droid` written into the fixture, then compares the `config` frames, the saved list, whether it was confirmed, and what the fake saw (argv, telemetry opt-outs, credentials). No real engine runs.

## Droid, installed

An installed Droid is read in the background after the port is announced, as Node does: `droid exec --help` (15 s deadline, 1 MiB for each of stdout and stderr, the process group ended at the end), parsed by `engine/droid_catalog.rs`, merged with `~/.factory/settings.json` (custom models, favorites, default) and with the local model servers.

| Log | Result |
| --- | --- |
| [droid-red.log](droid-red.log) | Build before: 17 cases and the frame-side case fail, no frame for an installed Droid |
| [droid-green.log](droid-green.log) | 21 pass: 17 cases, the frame-side case, the earlier not-installed case and the two frame-side cases that were already there. Binary SHA-256 `514c98e3a09bc1337aab6fbb92dbc69ec106f9a4821e966212629c6013559a43` |
| [droid-defect-exit-status.log](droid-defect-exit-status.log) | A non-zero exit accepted as an answer: "fails after printing its models" fails |
| [droid-defect-before-listening.log](droid-defect-before-listening.log) | The Droid read classified as running no process: the frame-side case fails (Rust 1 frame before the announcement, Node 0) |

Cases: a help with models, reasoning efforts, a repeated id, a default mark, CRLF; a settings.json with custom models, favorites and a default; a default not listed; a help with no list (the curated list is saved as confirmed); the list on stderr only; no output; exit 3 after printing the list; a settings.json that is not JSON, is `null`, has custom models that are not a list, has a numeric `id`, has favorites that are not a list; a custom model whose name is not text (Node announces and saves nothing); 3 MiB of output; a CLI that never answers (the CLI and its child are gone when the list is saved); no saved list with a failing CLI and with no CLI (the curated list is saved unconfirmed).

Where the read fails Node keeps the saved list and saves it unconfirmed, and so does Rust.

## Hermes

Rust read nothing for Hermes. It now reads what Node reads where Node starts no process: Hermes' `config.yaml` (default model and provider), the local model servers, and Hermes' own default entry (`hermes-default`) when nothing else is listed and the `hermes` file runs. This runs before the port is announced, as the other reads that start no process do. `engine/hermes_catalog.rs`.

| Log | Result |
| --- | --- |
| [hermes-red.log](hermes-red.log) | Build before (Droid only, SHA-256 `514c98e3…`): 9 of 13 fail, 4 pass because a saved list kept unconfirmed is what Node also saves there |
| [hermes-green.log](hermes-green.log) | 13 pass |
| [hermes-defect-probed-provider.log](hermes-defect-probed-provider.log) | A Hermes set up for Ollama treated as not probed: the two Ollama cases fail |
| [startup-file.log](startup-file.log) | The whole `startup-catalog-replay.test.mjs`: 78 tests, 78 pass. Binary SHA-256 `8043cde17c9f2dfe24a5125dc1d7fa7470677f35dc228eade9c36dc226eb8917` |
| [hermes-commented-key-red.log](hermes-commented-key-red.log) | Found in review: a hosted key that is commented out or empty in `.env` was taken as set, so the list was not read. Red on the `8043cde1…` build |
| [startup-file-integrated.log](startup-file-integrated.log) | After the fix, on the integrated branch: 79 tests, 79 pass |

Cases: hosted keys commented out or empty; no `~/.hermes`; `hermes` not installed; a custom provider; a local provider with an OpenRouter key beside it (the key is ignored, as Node ignores it); Ollama with no address, with another address and with its own address under `providers`; LM Studio in a nested `model`; an automatic provider filled by a nested one; an empty config, a config that is a list, a numeric model, a blank model. In none does Node run `hermes acp` (the fake records a call).

### Not ported

Where Hermes has a hosted default (an OpenRouter or Z.AI key in `.env`, or a default model whose provider is not local) Node runs `hermes acp` and lists the models its provider account offers. That needs an account and the network, so Rust keeps the saved list unconfirmed and announces, as before. A `config.yaml` that this reader cannot tell from Hermes' YAML parser (an anchor, alias or tag, a repeated key, several documents, a byte order mark, a syntax error) is treated the same way, where Node would read it as having no default. The Windows and `wsl hermes` ways of finding the file are not ported; the file is looked for on the server's `PATH`.

## Not covered

- Droid read with `FACTORY_API_KEY` in the server's environment: the key is kept for Droid as Node keeps it, but the fixture's Node cannot be given one, so only a unit test (`droid_catalog::tests`) covers it.
- An instance with its own `environment` (not refreshed, as before). Node's `augmentedPath()` adds folders to `PATH`; this backend uses the server's `PATH`.
- The output cap counts bytes, Node counts characters; a lone surrogate escape in settings.json is refused by serde_json and read by `JSON.parse`; a number used as a model name is printed by the rule in `js_string`, which a unit test checks and Node was not asked about.
- The fuzz targets `droid_models` and `hermes_config` are written but were not built or run here: this Mac has no nightly toolchain or `cargo-fuzz`, and the fuzz crate's dependencies are not cached. The same invariants run as proptests (`droid_catalog::tests::generated`, `hermes_catalog::tests`).
