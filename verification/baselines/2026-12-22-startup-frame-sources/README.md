# Where the startup `config` frames come from, 22 December 2026

A one-off probe (not in the test file) counted the frames each side replays after startup with `claude` and the built-in engines, turning groups of five built-in engines off. Node sent 9 every time. Rust sent 7, and 5 with `qwen`, `hermes`, `pi`, `omp` and `mistralVibe` off: Rust sent two frames for engines whose read failed with no saved list, where Node sends none. Node's other frames come from sources that are not engine catalogs.

Rust now sends a frame only when it saved a list. Binary SHA-256 `d07521421ad8cd122b898143e10164d1e7cb5547bf9296acf324e78c985c5e47`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [probe-disabled-groups.log](probe-disabled-groups.log) | The probe, on the build before this change |
| [startup-file.log](startup-file.log) | 45 tests, 44 pass. The full replay fails: Node 9 frames, Rust 5. The gap is now only frames Rust lacks |
| [unit.log](unit.log) | Rust tests |
