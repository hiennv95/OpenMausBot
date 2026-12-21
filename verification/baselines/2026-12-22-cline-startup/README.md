# Cline model list at startup, 22 December 2026

For a Cline nobody set up (no `CLINE_API_KEY`, no saved providers), pinned Node lists only "Cline default (configured)" at startup, saves it and sends one `config` frame. Rust now does the same. Default binary SHA-256 `9539daa77aebe186ad5ef625d5384c3f995846c0c8b401c13a20565a9399750f`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [cline-red.log](cline-red.log) | Fails on the build before |
| [cline-green.log](cline-green.log) | Passes |
| [startup-file.log](startup-file.log) | 40 tests, 39 pass. The full startup replay still fails: Node sends 9 `config` frames, Rust 4 |

Not covered: a Cline someone set up. Node then also reads Cline's recommended models from cline.bot; Rust leaves the saved list alone and sends no frame.
