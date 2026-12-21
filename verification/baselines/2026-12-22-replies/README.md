# Replies and late answers, 22 December 2026

A message can answer one message (`replyToId`), and a question can be answered after its turn ended. Rust refused the first with 400 and answered `unavailable` to the second. A thread that already held a reply made by Node could not run a turn in Rust, because the replay refused it.

Default binary SHA-256 `4c1892c58b5bef4994ab13a1287188e31e0931d9655a8593eec1ede42789320f`, compared with pinned Node v0.1.213 (`7e949472`).

| Log | Result |
| --- | --- |
| [replies-red.log](replies-red.log) | The four tests fail on the build before |
| [differential.log](differential.log) | 332 tests: 302 passed, 5 failed, 23 skipped, 2 expected failures. The five are the standalone and startup catalog gaps that were red before |
| [unit.log](unit.log) | 611 passed, 0 failed, 12 ignored |
| [redaction-170000.log](redaction-170000.log) | The redaction comparison with 170,000 random transcripts instead of 3,000 |

A build without the replay quote and without the check on a changed answer fails the reply and question tests.

The redaction comparison failed once on `--token Bearer sk-….`. Rust masks the dot after the key, a recorded deviation (`value-whole-mask`); the test did not model it when the word before the value is masked too. The redaction code did not change.

Not covered: a reply to a widget, an app or a card the app posted, and an unchanged resend of a reaction.
