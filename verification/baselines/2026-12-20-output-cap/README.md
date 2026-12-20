# Engine output memory bound

Base: `65aac597`. Linux x86_64, rustc 1.97.0, `CARGO_BUILD_JOBS=4`, debug test build, fake shell engine only.

The bounded reader from `wip/output-cap` is already on the base branch. The existing skip test derives its body and its heap bound from `HELD_USER_FRAME`, so raising that constant still passed. The new test uses a fixed 12 MiB tool-result echo and a fixed 9 MiB heap bound.

| Log | Result |
| --- | --- |
| [red-mutant-held-user-frame-16mib.log](red-mutant-held-user-frame-16mib.log) | `HELD_USER_FRAME` raised to 16 MiB: fails, peak 29,591,312 bytes |
| [green.log](green.log) | Base code: passes |
| [mutant-skip-unbounded.log](mutant-skip-unbounded.log) | Skip reads without the 64 KiB allowance: fails, peak 25,177,186 bytes |
| [claude-turn-suite.log](claude-turn-suite.log) | 20 of 21 `claude_turn` tests pass. `claude_runner_persists_session_before_reply_and_node_reopens_it` needs `verification/with-upstream.mjs`, which could not install the pinned upstream here: the network proxy refuses `cdn.sheetjs.com`, a host in the upstream lockfile. |

Not changed: frames the runner must parse still fail the turn past 16 MiB, and their existing heap bound is 33 MiB, above the 30 MB RSS gate. Pinned Node has no output cap on chat turns.

## Buffer growth on a capped line (second commit)

Under CPU load the two skip tests failed now and then (2 of 40 runs alone; peak about 12.5 MB). Whole 64 KiB pipe reads double the line buffer to exactly 4 MiB, so the byte over the cap reallocates it to 8 MiB while the old 4 MiB is still held. `read_line_capped` now grows the buffer by doubling but never past the allowance, and moves bytes out of the reader only together with their append, so it stays cancel safe inside `tokio::select!`.

| Log | Result |
| --- | --- |
| [capped-red.log](capped-red.log) | `a_capped_line_never_grows_past_its_allowance` on the extracted, unchanged read: capacity 8,388,608 |
| [capped-green.log](capped-green.log) | 21 of 22 `claude_turn` tests pass; the other needs the pinned Node install |
| [capped-stress.log](capped-stress.log) | Both skip tests, 60 runs each with six busy CPU loops: 0 failures |
| [capped-mutant-uncapped.log](capped-mutant-uncapped.log) | Growth not capped: caught; the must-read 16 MiB frame then peaks at 50.2 MB |
| [capped-mutant-no-newline-stop.log](capped-mutant-no-newline-stop.log) | Reading past a newline: caught by six tests |
| [capped-mutant-no-allowance.log](capped-mutant-no-allowance.log) | Ignoring the allowance: caught by four tests |

`cargo mutants` on `read_line_capped`, round one ([cargo-mutants-round1.log](cargo-mutants-round1.log)): 14 caught, 1 timeout (an endless loop) and 4 missed. The test then gained three cases: a buffer whose doubling would pass the allowance, frames that fit the spare room exactly or with room left, and a short frame after existing bytes. All four missed mutants are now caught ([capped-mutants-round2.log](capped-mutants-round2.log)).

Round two of `cargo mutants` on `read_line_capped` ([cargo-mutants-round2.log](cargo-mutants-round2.log)): no mutant missed; the one timeout is the endless loop from `<` to `<=` in the read loop.
