# Wave four, full check on macOS

Run on `7222d85d` (B3: link files, dialing, bot moves, assignment records, cloud-send reads, running a hand-off) with default and contract-fixture release builds. Counts are in [summary.log](summary.log).

- Clippy: clean in five feature sets.
- Rust tests with every feature: 764 pass, 0 fail. The server binary's tests with default features: 291 pass, 0 fail, 1 ignored.
- Differential against pinned Node 0.1.213: 1,013 tests, 1,005 pass, 2 fail, 4 skipped, 2 todo. Both failures are `paired` and its parent: `botLink`, `botMove` and `move` are not advertised.
- Rollback to published Node 0.1.213: 7 of 7.

Not run: Linux, CI, real phones, real provider accounts, a real SSH tunnel, a whole sync over TLS, fuzz targets, cargo-deny.
