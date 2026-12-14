**Review result**

I did not edit any files or send any messages. The Rust port is close to the pinned TypeScript state machine. I found two material lifetime and contract differences, and several smaller divergences.

**High: process-group ID can be signalled after the child has been reaped**

[codex_catalog.rs](/Volumes/CORSAIR/projects/openmuse/backend/rust/src/engine/codex_catalog.rs:47) waits for the child, and the `Probe` value is then dropped at the end of `read`. [`Probe::drop`](/Volumes/CORSAIR/projects/openmuse/backend/rust/src/engine/codex_catalog.rs:24) unconditionally calls `kill_process_group` again. So a successful discovery can end with a second `SIGKILL` to the old process-group ID after reaping. If the operating system has reused that ID for a new process group in another thread, the Rust code can kill an unrelated group.

The pinned TypeScript `killCliTree` guards this case. It tracks whether the tree has already been stopped, and it checks that the root process identity still matches before signalling the group. The Rust code has no exited check, no root-identity check, and no “already stopped” state.

This is low probability because the window is short, but the effect is severe. A fix would be to suppress the group kill after a successful `wait`, or to track that cleanup has already happened.

**Medium: cleanup failure replaces the discovery result**

In [codex_catalog.rs](/Volumes/CORSAIR/projects/openmuse/backend/rust/src/engine/codex_catalog.rs:43), discovery is wrapped in the main deadline. Cleanup then waits up to one more second, and line 47 uses `await??`. If that cleanup wait times out or returns an error, the function returns that cleanup error and discards the discovered catalog.

The TypeScript code resolves as soon as it has a catalog. It starts `killCliTree` in `finish`, but it does not wait for the kill before resolving. So a slow or stuck cleanup path cannot turn a successful catalog into a failure there.

The same Rust structure also makes the total runtime exceed the caller's deadline by up to the one-second cleanup wait. That matters if the caller treats the deadline as a hard startup budget.

**Medium: failure shape differs from the TypeScript contract**

The TypeScript `readCodexAppServerModelCatalog` resolves to `null` for a timeout, a JSON-RPC error, an early close, and a child error. Its caller can then retry once and fall back to the static catalog.

The Rust `read` returns `Ok(None)` for a JSON-RPC error, but it returns `Err` for `UnexpectedEof`, `TimedOut`, and `FileTooLarge`. That distinction matters because an EOF before a reply is a normal failure mode for a broken or missing CLI. A future caller that maps only `Ok(None)` to the fallback path would not fall back on the most common broken-CLI failures. The current Rust tests codify the error kinds, so this looks intentional today, but it is not the same contract as the pinned TypeScript function.

**Low: escaped descendants are not cleaned up**

Rust kills only the child's process group. A descendant that creates its own session or process group escapes the kill and can survive the probe. The TypeScript cleanup captures the descendant tree and signals tracked descendants as well as the group. This is a resource leak for badly behaved app-server children that spawn detached helpers.

**Low: a few projection edges differ**

The main projection matches: model ID validation, hidden rows, duplicate rows, effort ordering, fast-tier suffix detection, and last-default wins all line up with the pinned TypeScript.

Two small edges differ. Rust treats any non-`null` `error` value, including `false` or `0`, as a failed reply. TypeScript checks truthiness, so it would accept the result in those cases. And Rust applies a cumulative 4 MiB cap to the whole stdout stream, while TypeScript buffers without a cap. The cap looks deliberate and is covered by the Rust tests, but a catalog larger than 4 MiB across all pages will fail in Rust and succeed in TypeScript.

**State machine conclusion**

Pagination is correct. Both implementations request one page at a time, remember seen cursors, and stop when the next cursor is empty or repeats. The Rust sequential `reply(id)` loop is equivalent to the TypeScript pending-map loop for this protocol because only one request is outstanding at a time.
