# A turn started by something other than a person's message

Entry: `Automation` (`backend/rust/src/workspace/automation.rs`) queues a run and `Dispatch::start_automated` starts
its turn. It works only with `OMB_CLAUDE_DISPATCH=1`; without it every route answers as before (501).

Trạng thái: **đã viết; phần thông báo và các sửa sau đó chưa so với Node.** Không mục nào được đánh dấu xong.

## What did run, on a debug build, before the notification code was written

`backend/rust/tests/differential/turn-entry-webhook.test.mjs`, against pinned Node 7e949472 with the fake engine:
the test button; a delivery, its retry and the unfinished limit; run now twice; a `once` routine; a `daily` routine;
kill -9 (Rust only). Each passed when last run alone or together, but the code has changed since (notifications, quiet
and question replies, cancelling on switch-off), so all of it must run again.

## What ran on the committed code

`cargo fmt`, `cargo check --all-features --all-targets`, and unit tests: `routines::` 8, `webhooks::` 6,
`automation::` 2. No clippy, release build, `test-without-node` or comparison with Node since the notification code.

## For the final run

- `backend/rust/tests/differential/turn-entry-webhook.test.mjs` (release build)
- `backend/rust/tests/differential/webhooks.test.mjs`, `routines-crud.test.mjs` (routes changed)
- clippy, `test-without-node.sh --features data`, the default-feature check

The turn-entry test compares no notification, no `notify` frame, no switch-off and no refusal. Those comparisons are
not written.

## Kept differences

- A conversation is made when the run starts, not when a delivery is accepted.
- `workedMs` is never written: Node adds it up in scheduler passes, so whether a run has it depends on timing.
- A notification's body keeps Markdown marks; only fenced code is removed. Titles are English.
- A run that restarting cut short writes no report line.
- A bot that is not at the literal Ask level does not run; the run fails with a sentence that says why.
- A frozen server answers a delivery 501 where Node answers 409.
- No time-of-day line, webhook or routine system-prompt section, or usage cap.

## Not ported

Run limits (3 h and `timeoutMinutes`), failure spacing and retries, `missed` rows (an occurrence more than 12 h late is
passed over with no row), the occurrence ledger rows, `interval`, `limit_reset` and event schedules, startup
runs, `routine` and `routine.run` frames, phone push, continuity, attachments, rooms, app triggers, cron, hosted
computers, webhook `post` delivery.
