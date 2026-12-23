# Wave three, full check on macOS

Run on `4d7dd87f` (B3 sync, B4 history and forks, D3 agents tools, F2 staging) with a fresh default and contract-fixture build. Counts are in [summary.log](summary.log).

- Rust tests with every feature: 730 pass, 0 fail.
- Differential against pinned Node 0.1.213: 780 tests, 772 pass, 2 fail, 4 skipped, 2 todo. Both failures are `paired` and its parent: `botLink`, `botMove` and `move` are not advertised.
- Rollback to published Node 0.1.213: 7 of 7.
- Clippy: clean in four of five feature sets. `--no-default-features` did not compile, because attachments used the phone listener's types. The next commit fixes it; Clippy is clean there, by default and with every feature, and the Rust tests pass without default features. The differential was not run again after that fix, which leaves the default build's code unchanged.

Not run: Linux, real phones, real provider accounts, fuzz targets.
