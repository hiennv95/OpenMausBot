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

## Not covered

- Droid read with `FACTORY_API_KEY` in the server's environment: the key is kept for Droid as Node keeps it, but the fixture's Node cannot be given one, so only a unit test (`droid_catalog::tests`) covers it.
- An instance with its own `environment` (not refreshed, as before). Node's `augmentedPath()` adds folders to `PATH`; this backend uses the server's `PATH`.
- The output cap counts bytes, Node counts characters; a lone surrogate escape in settings.json is refused by serde_json and read by `JSON.parse`; a number in a model name above 1e21 is printed as Node prints it only by the rule in `js_string`.
- The fuzz target `droid_models` is written but was not built or run here: this Mac has no nightly toolchain or `cargo-fuzz`, and the fuzz crate's dependencies are not cached. The same invariants run as a proptest (`droid_catalog::tests::generated`).
