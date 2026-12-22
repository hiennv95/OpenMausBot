# Default thread limit on Linux, 22 December 2026

Rust computed the default `threads.maxConcurrentPerBot` only on macOS. On Linux it left `threads` out, the standalone status was incomplete, and no `config` frame was published at startup. Rust now computes it as pinned Node v0.1.213 (`7e949472`) does on Linux: `defaultBotThreads` over `boxMemory()`, where the memory is libuv 1.52.1's `uv_get_constrained_memory` (cgroup v1 or v2, then `RLIMIT_AS` and `RLIMIT_DATA`) when it is below `uv_get_total_memory` (`/proc/meminfo`, then `sysinfo`). Where Node's memory gate is on (`gateHost`: a Cloud role, `OMB_TURNS_MAX_RUNNING` auto or a number, a container limit), Rust still leaves `threads` out, as on macOS. macOS is unchanged.

Run on Linux (x86_64, Node 26.13.0, cgroup v1). Node reads 14,338,392,064 bytes here, so 7 threads; Rust reads the same.

| Log | Result |
| --- | --- |
| [settings-status-red.log](settings-status-red.log) | Before the fix: Rust has no `threads`, Node has `{"maxConcurrentPerBot": 7}` |
| [settings-status-green.log](settings-status-green.log) | After: 13 gate cases match `gateHost(env, "linux")` and Node's default |
| [startup-before.log](startup-before.log) | `startup-catalog-replay.test.mjs`, default binary before: 45 tests, 28 pass, 17 fail |
| [startup-after.log](startup-after.log) | After (binary SHA-256 `aaa3c1279660a18b827dec44525d26c33fa0f695c493e06fd1fd8776ba29e9c5`): 45 tests, 44 pass. The one failure is the known gap: the full Claude startup replay, Node 9 frames, Rust 5, as on macOS |
| [full-before.log](full-before.log) | Every Node-run test with every `OMB_RUST_*_BIN` set, before: 347 tests, 310 pass, 24 fail |
| [full-after.log](full-after.log) | After: 323 pass, 11 fail. 16 startup failures are gone. Three new failures, below |
| [killed-save-rerun.log](killed-save-rerun.log) | `a format-3 save pinned Node was killed in (task-before-rename)` failed in the full run on a port already in use; alone it passes |
| [links-pin-after-1.log](links-pin-after-1.log), [links-pin-after-2.log](links-pin-after-2.log), [links-pin-before.log](links-pin-before.log) | The conversation link and message pin tests on formats 2 and 3: 1 and 3 of 4 fail after, 0 of 4 before |
| [mutants-unit.txt](mutants-unit.txt), [mutants-unit2.txt](mutants-unit2.txt) | `linux_threads.rs` against its unit tests: 103 mutants; two missed ones got tests in the second run; 3 missed remain, all equivalent: `<` to `<=` where both sides then give the same value (`box_bytes`, `constrained_memory`), and `||` to `&&` in `high == 0 || max == 0`, where `min` gives 0 anyway |
| [mutants-wiring.txt](mutants-wiring.txt) | The Linux host reads in `default_thread_limit` against the Node comparison: 7 of 7 caught |
| [local-ci.txt](local-ci.txt) | `cargo fmt --check`, clippy on the five feature sets, `cargo deny --locked check`, `test-without-node.sh` (427 pass default, 534 all features) and the Rust tests through pinned Node (625 pass, 0 fail, 12 ignored, all features, release) |

The conversation link and message pin tests take a snapshot as soon as Rust listens and later expect the same cursor. Rust now saves a startup model list and publishes its `config` frame on Linux too, and when that frame lands after the first snapshot the cursor moves; the bodies are otherwise equal. The same frame is published on macOS, where these tests were skipped in the last full run.
