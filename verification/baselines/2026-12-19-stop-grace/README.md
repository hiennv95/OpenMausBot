# Stop-cost collection and watchdog cancellation

The merged runner exceeded the original watchdog Stop assertion:4seconds until
Stop plus10seconds waiting for a noncooperative CLI's result, against the existing
8second upper bound. red.log records that failure; green.log retains the exact
assertion and passes at7seconds.

Optional cost collection now waits at most the configured watchdog exit grace,
and at most pinned Node's10seconds. Production's120second watchdog grace keeps
Node's10second result limit. The test's3second exit grace remains meaningful.
The cooperative zero-cost assertion and differential remain unchanged.

mutant.diff changes min to max; mutant.log records the unchanged watchdog
assertion catching14seconds. Final merged default Cargo tests and the release
Stop-cost differential are in ../2026-12-19-parity/final-*.
