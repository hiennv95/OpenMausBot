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
