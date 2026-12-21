# S01 · macOS build and tests without Node, sandbox audit rerun

Base: `b30e2263`, after the v0.1.213 merge. macOS 27.2.1 arm64, Homebrew rustc and cargo 1.99.1, system SQLite 3.54.0. A fresh worktree with no `node_modules`, a new Cargo target directory per run, a cleared environment and a `PATH` holding no `node`, `npm`, `npx`, `pnpm` or `bun`. The Cargo registry cache was reused. No user data or running app was touched.

| Log | Result |
| --- | --- |
| [release-missing-objcopy.log](release-missing-objcopy.log) | First `cargo build --locked --release`: fails, `rust-objcopy` cannot be run |
| [release.log](release.log) | Same command with `rust-objcopy` on `PATH`: builds in 49 s |
| [test-without-node.log](test-without-node.log) | `backend/rust/test-without-node.sh`, default features: 414 passed, 0 failed, 11 ignored, 36 test targets |
| [sandbox-audit.jsonl](sandbox-audit.jsonl) | `verification/sandbox-audit.py` with synthetic files, run with Node for the fake CLI: exit 0 |

The two builds ran at the same time through separate target directories, so the 49 s is not a benchmark. The tests used `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0` and `CARGO_INCREMENTAL=0`.

Homebrew ships `rust-objcopy` as a relative symlink to `opt/llvm/bin/llvm-objcopy`. On this machine the Cellar is on another volume, so the link dangles. The passing runs used a symlink to `/opt/homebrew/opt/llvm/bin/llvm-objcopy` in a temporary `PATH` directory; the installation was left alone.

The sandbox audit is log-only. Cross-bot, outside-workspace and Git history reads were allowed, as in the 2026-12-19 run, so #9726 stays open. The credential broker and the Rust dispatch sandbox remain blocked.

`backend-without-node` in `.github/workflows/backend-rust.yml` repeats the build and the tests on Linux after removing Node from the runner. Its YAML was parsed and its removal loop run against stub tools; the job has not run on GitHub. The `--all-features` tests were not rerun here.
