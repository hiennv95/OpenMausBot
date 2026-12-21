# Droid not installed at startup, 22 December 2026

When Droid is not installed, pinned Node's startup read of its models fails, so it saves the list it had as unconfirmed (read again at the next start) and sends one `config` frame. Rust now does the same, and also refreshes a saved list when Droid's `settings.json` changed after it. Default binary SHA-256 `3c6e65c286c7239d9cbd0c4a3a186c0b83437bd5b4482a64143e5ffd622a05df`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [droid-red.log](droid-red.log) | Fails on the build before |
| [droid-green.log](droid-green.log) | Passes |
| [startup-file.log](startup-file.log) | 41 tests, 40 pass. The full startup replay still fails: Node sends 9 `config` frames, Rust 4 |

Not covered: an installed Droid, whose models Node reads from `droid exec --help`, and a Droid with no saved list. Rust sends no frame for either.
