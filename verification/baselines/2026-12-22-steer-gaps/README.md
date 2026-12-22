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

## 3. An answer to a question card given after Stop

Already matched Node on the build before this work. A question that outlives Stop, answered later, becomes a user message that replies to the card (`sendId` `late-question-<digest>`): with nothing running it starts a turn; while another turn runs it joins the queue as a chip and runs after it. The response (`late: true`), the `bot.queued` and message frames, rows, the prompt the engine received (once), the card patch and the follow-up table match Node on formats 2 and 3; a repeat of the same answer and a different one match too. `Claude question cards match pinned Node` already covered the idle case after Stop; the new test adds the busy case and the engine prompt. Nothing in Rust changed. With the answer sent as a steer instead of through the queue the busy tests fail.

| Log | Result |
| --- | --- |
| [gap3-baseline-already-green.log](gap3-baseline-already-green.log) | 4 passed on the build before gap 1 |
| [gap3-green.log](gap3-green.log) | 4 passed |
| [gap3-defect-answer-steered-not-queued.log](gap3-defect-answer-steered-not-queued.log) | The two busy tests fail |

## 4. A busy steer of a queued chip that the engine does not take

Two cases, again only the first with a Node twin.

| Case | Node | Rust before | Rust now |
| --- | --- | --- | --- |
| `POST /queue/:id/steer` while Stop is still ending the turn | 200 `queued`; `bot.queued` shows the queue empty and then whole again (Node takes the queue and puts it back), the chips run together after the stopped turn | 200 `queued`, but no frames for the take and the put back | same frames as Node |
| The engine's input refuses the write | not reachable (see gap 1) | already correct: 200 `queued`, the chips go back first in order, run once after the turn | unchanged |

The second case had no test; it passes on the build before and fails when the put back is removed.

| Log | Result |
| --- | --- |
| [gap4-red.log](gap4-red.log) | On the build before: the two Stop-window tests fail on the frames, the two refused-write tests pass |
| [all-green.log](all-green.log) | All 16 tests of `steer-gaps.test.mjs`: 16 passed |
| [gap4-defect-no-hold-frames.log](gap4-defect-no-hold-frames.log) | Without the take and put back the Stop-window tests fail |
| [gap4-defect-no-restored-chip.log](gap4-defect-no-restored-chip.log) | Without the put back after a refused write the refused-write tests fail |
| [final-conversation-writes.log](final-conversation-writes.log) | The 34 steer, queue, Stop, reply and question tests of `conversation-writes.test.mjs`: 34 passed |
| [final-unit-workspace.log](final-unit-workspace.log) | `workspace::` unit tests through `with-upstream.mjs`: 143 passed, 1 ignored |

## Wait conditions

The tests wait for a bot reply row with `turnTerminal`, not for the reply text alone, so the server is not stopped before the turn settles.
