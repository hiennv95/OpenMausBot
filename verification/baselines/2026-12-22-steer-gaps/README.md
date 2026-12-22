# Steer gaps, 22 December 2026

Differential tests in `backend/rust/tests/differential/steer-gaps.test.mjs` run pinned Node v0.1.213 (`7e949472`) and the Rust dispatch on the same sequence, on format 2 and format 3 directories, with the fake Claude CLI. They compare responses, `bot.queued` and user message frames in order, the `messages.db` rows, the follow-up table, the prompts and steers the engine received, and the queue and messages after a restart.

## 1. A refused direct steer

Two things were wrong, and only the first can be compared with Node.

| Case | Node | Rust before | Rust now |
| --- | --- | --- | --- |
| A send while Stop is still ending the turn (the engine ignores the interrupt for 10 s) | 202 `queued`, a `bot.queued` frame with the chip, runs after the stopped turn | 409 `this task already has an active turn`, nothing stored | same as Node |
| A write to the engine that the engine refuses | not reachable: Node reports a write into a pipe nobody reads as `steered` and the words never arrive | 202 `queued`, no `bot.queued` frame until the next snapshot | 202 `queued`, a `bot.queued` frame with the chip, runs once after the turn |

| Log | Result |
| --- | --- |
| [gap1-red.log](gap1-red.log) | The four tests fail on the build before |
| [gap1-green.log](gap1-green.log) | 4 passed |
| [gap1-defect-no-chip-frame.log](gap1-defect-no-chip-frame.log) | Without the chip frame the refused-write test fails on both formats |
| [gap1-defect-no-stop-window-queue.log](gap1-defect-no-stop-window-queue.log) | Without the queue in the Stop window the differential fails |
| [gap1-conversation-writes.log](gap1-conversation-writes.log) | The 34 steer, queue, Stop, reply and question tests of `conversation-writes.test.mjs`: 34 passed |

## 2. A queued chip with `replyToId`

Already matched Node on the build before this work: a chip that replies to a bot text, and the chip behind a reply to the person's own message, both steer into the running turn with the quote in the prompt, the same rows, frames and queue after a restart as Node. Nothing in Rust changed. The test stays; with reply chips treated as unsupported by the queue reader (`has_supported_prompt` false for a chip with `replyToId`) it fails.

| Log | Result |
| --- | --- |
| [gap2-baseline-already-green.log](gap2-baseline-already-green.log) | 4 passed on the build before gap 1 |
| [gap2-green.log](gap2-green.log) | 4 passed |
| [gap2-defect-reply-chip-unsupported.log](gap2-defect-reply-chip-unsupported.log) | Fails: the chip is never steered |

Not covered: chips written by Node with a prompt Rust cannot rebuild (app context, sender, Data context), the `blockedBy: "images"` and unattended cases, and the cloud-team refusals; those stay in the registry row.
