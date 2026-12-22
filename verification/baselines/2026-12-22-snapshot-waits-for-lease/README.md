# Snapshots that read history wait for the workspace lease, 22 December 2026

`GET /api/bots` and `GET /api/bots?messages=N` answered 503 with an empty body when they had to read history while another task held the workspace lease, such as the write of a message. Pinned Node (`7e949472`) has no such answer. In a full run on this Mac it failed `Claude Ask-mode auto verdicts match pinned Node`, which passed 6 of 6 when run alone.

Both now wait for the lease. The default page (`messages=200&tail=20`) still answers from memory at once when the lease is busy, and a page that needs no history takes no lease.

| Log | Result |
| --- | --- |
| [ask-mode-red.log](ask-mode-red.log) | The failure in the full run: the snapshot body is null |
| [unit-red.log](unit-red.log), [unit-green.log](unit-green.log) | `a_snapshot_that_reads_history_waits_for_the_lease`: fails on the old code, passes on the new. The red run stops at `/api/bots`, so `?messages=50` has no red of its own |
| [ask-mode-repeat.log](ask-mode-repeat.log) | The Ask-mode test alone, 10 of 10 on the new binary |
| [full-integrated.log](full-integrated.log) | Every Node-run test on the integrated code (startup frames, bot move size, companion revoke, admin routes, lease crash, this fix): 397 tests, 389 pass, 2 fail, 4 skipped, 2 todo. Both failures are `paired`, which needs `botLink`, `botMove` and `move` |
| [cargo-test.log](cargo-test.log) | Rust tests, all features: 656 pass, 0 fail |

`cargo fmt --check` and Clippy `-D warnings` on five feature sets are clean. macOS arm64 only, not run on Linux. A request waits as long as the writer holds the lease; that time was not measured.
