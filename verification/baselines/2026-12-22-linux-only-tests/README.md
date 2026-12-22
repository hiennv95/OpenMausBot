# Three tests that failed only on Linux

Measured on Linux at `eb55db16` by another session: two lease crash tests failed 3 of 3 runs, and the startup frame test with an installed Claude failed 9 of 10 runs when run alone. In all three the test was wrong and the Rust behaviour was not changed. The corrected tests ran on macOS only; **they have not run on Linux yet**.

## Lease records of a live process

`a_reaper_that_is_still_running_keeps_the_stale_record_in_place` and `a_live_unrelated_process_at_the_recorded_pid_keeps_the_lease_busy_where_ticks_are_absent` wrote a record with the PID of a `sleep` process and the start ticks of the test process (or a fixed 1). On Linux, a PID whose start ticks differ from the record belongs to a new process, so taking the lease was correct.

`owned_by` now records the start ticks of the process it names, and the second test leaves them out, as its name says. `a_live_process_with_other_start_ticks_loses_the_lease_only_on_linux` is new: with a real process and different ticks, Linux takes the lease and other systems refuse. `lease-macos.log`: 31 passed, 0 failed, 3 ignored.

## Which side of the announcement a CLI's frame falls on

Node's Claude read runs the CLI in the background, so whether its frame came before or after the port opened depended on the speed of the machine. The fake Claude and Droid CLIs now wait on a named pipe that the test opens after the server has announced its port and answered `/api/bots`. The comparison is unchanged, and one assertion was added: with an engine installed, at least one frame comes after.

`frame-timing.log`, all on macOS:

| Build | No engine | Claude | Droid |
| --- | --- | --- | --- |
| Current (`fin5`), 3 runs | 3 pass | 3 pass | 3 pass |
| `mutearly`: waits for the CLI before opening the port | pass | fail | fail |
| `mutlate`: sends quick frames after opening the port | fail | fail | fail |
| `base`: before the startup frame fix | fail | fail | fail |

The three older builds predate Droid models and send no Droid frame at all, so their Droid failures do not show that the Droid timing is checked.
