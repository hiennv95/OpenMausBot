# Workspace lease: handoff, reaper crash and PID reuse (B2)

Platform: macOS arm64. Pinned Node `7e949472` is not involved: these tests run Rust only.
The Linux half of case 3 is **not run**.

## Tests

- `backend/rust/src/lease_crash.rs` (unit, `cargo test --lib workspace_lease::crash`, 15 tests + 1 worker).
  - `killed_claimant` is a worker run as a child of the test. It stalls inside its N-th lease check and the
    test SIGKILLs it there. The checks fall between the protocol steps: before the candidate is written (1), with the
    candidate written (2), after winning the reaper election (3), after the stale record was removed (4), right after
    the new owner linked (5). Then the test starts a new owner in the same directory and requires: it acquires, a
    second acquirer is refused, the record names the live owner, release leaves the directory reusable.
  - Parent handoff: a hook (`cfg(test)` only, one call in `acquire_delegated`) lets the test release the parent's
    lease, or replace it with a live other owner, before the 1st, 2nd or 3rd check of the child's claim. The child
    must be refused and leave nothing in `.openmausbot-server-child`.
  - PID reuse: `Record::pid_verdict` is the decision after the `kill(pid, 0)` probe, split out of `prove_dead` with
    the platform and the process-start lookup as inputs. The tests inject Linux and the start ticks.
- `backend/rust/tests/lease_crash.rs` (4 tests + 3 workers, no Node):
  - a child started after its parent released is refused;
  - a child that finished starting before the release holds and leaves cleanly;
  - a sweep of 20 delays (0 to 38 ms) x 2 modes (parent releases / parent exits) x 2 runs, with a third process
    taking the root lease in a loop; both outcomes ("held" and "PermissionDenied") occur in every mode;
  - three contender processes recovering a dead owner's record, one SIGKILLed at 24 delays x each of 3 positions.
  Overlap is detected with marker files: each holder writes `holder.<role>.<pid>`, then looks for a live marker of a
  different role.

## Results (all in this directory)

- `green-lib-crash.log`: 15 passed, 1 ignored (worker).
- `green-lib-workspace_lease.log`: `--include-ignored` run of every `workspace_lease` unit test, including the two z3
  checks of `prove_dead` and `validate_parent`: 31 passed, 0 failed.
- `green-integration.log`: `workspace_lease` (needs Node, under `with-upstream.mjs`), `lease_model`, `lease_crash`: all ok.
- `green-integration-repeat30.log`: 30 consecutive runs of `tests/lease_crash.rs`: 30 pass.
- `red-test-harness-flake-2-in-26.log`: the first version of `tests/lease_crash.rs` failed 2 of 26 runs (the log keeps one of them)
  ("timed out waiting for the parent to hold the lease"). Cause: the test, not the lease. It waited for a record that a
  parent releasing at once had already removed. Fixed by waiting for a `parent-ready` file; 30/30 afterwards.
- `clippy-default.log`, `clippy-all-features.log`: clean with `-D warnings -A clippy::nonminimal_bool`. Without the
  allow, `--all-targets` stops at `announcements.rs:608` and `:897`, which are on the base commit and not touched here.

## Mutants (each applied alone to `workspace_lease.rs`, then restored)

| mutant | change | failed |
|---|---|---|
| M1 | `claim_reaper` no longer proves the existing reaper dead | `a_reaper_that_is_still_running_keeps_the_stale_record_in_place` |
| M2 | reaper unlinks without comparing with its snapshot | `a_reaper_never_removes_a_lease_that_a_live_owner_linked_after_its_election` |
| M3 | any existing reaper record blocks recovery | `a_reaper_killed_after_winning_the_election_does_not_block_the_next_starter` |
| M4 | child's in-claim check drops `validate_parent` | both parent-handoff tests |
| M5 | no check after linking | 4 tests: both parent-handoff tests and both killed-owner tests |
| M6 | PID reuse never detected | `a_reused_pid_is_a_dead_owner_on_linux_only_when_the_start_ticks_differ` |
| M7 | start-tick comparison inverted | same test |
| M8 | an absent PID counts as alive | 8 tests |
| I1 | root acquire ignores a live child slot | integration sweep (violation marker) |

M2 to M5 pass the integration stress (`mutant-integration-*.log`): the random kills do not hit those windows. The unit tests
are what catch them.

## Not checked

- Linux: `/proc` start ticks, PID namespace and boot checks of `prove_dead` and `validate_parent` never ran on Linux.
  The decision after the probe is tested with injected inputs only. The namespace, boot and machine gates cannot be
  injected and ran on macOS only.
- On macOS a live unrelated process at the recorded PID keeps the lease busy until it exits (no start ticks exist
  there). The test pins that behavior; it is the documented `Detect=FALSE` case in `verification/formal/RESULTS.md`.
- Kills between the read of the stale record, `prove_dead`, and the reaper candidate's `linkat` are not hookable. They
  leave the disk in one of the states above, except that a candidate file stays behind; `a_candidate_orphaned_by_a_crash...`
  covers that state.
- Crash files are never cleaned: a killed owner leaves `openmausbot-server.lease.candidate-<pid>-<token>`, and election records stay by
  design. They do not block recovery, they accumulate per crash.
- Node as the killed reaper, and an Electron parent, are covered only by the existing tests.
- The TLA+ model was not extended (TLC is not installed here).
