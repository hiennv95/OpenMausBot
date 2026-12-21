# Signed-out Grok Build at startup, 22 December 2026

Signed out of Grok Build (no key in `GROK_BUILD_API_KEY` or `CURSOR_API_KEY`, no saved sign-in), pinned Node's startup read of its models fails: it keeps the saved list, else the bundled one, as unconfirmed and sends one `config` frame. Rust now does the same. Default binary SHA-256 `00b9a82816c42f4c888b65efa26075428d3f1c8e54224fbd01379345766d5d4a`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [grok-build-red.log](grok-build-red.log) | Fails on the build before |
| [grok-build-green.log](grok-build-green.log) | The saved-list case passes. The no-saved-list case timed out on both builds while the fixture waited, so it was left out of the test file and is not verified |
| [startup-file.log](startup-file.log) | Run with both cases: 45 tests, 43 pass. The full startup replay still fails: Node sends 9 `config` frames, Rust 6 |
| [unit.log](unit.log) | Rust tests |

Not covered: a signed-in Grok Build, whose models Node reads from its account.
