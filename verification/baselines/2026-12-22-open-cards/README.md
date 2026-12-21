# Approval cards beside the engine

Pinned Node v0.1.213 against the opt-in Claude dispatch, isolated fixtures and a scripted engine on macOS arm64. Default binary SHA-256 `82c14bf87f91df510f79305912a1be4382a14ab3845039b9e6d2a401ce0fc5ad`.

Rust read nothing from the engine while a card waited for the person. An engine that died or finished then left the turn running until the test gave up after three minutes, and a second request showed no card. Each card now runs beside the stream reader, and a turn may hold several.

| Log | Result |
| --- | --- |
| [differential.log](differential.log) | 326 tests: 296 passed, 5 failed, 23 skipped, 2 expected failures. The three card tests that were expected failures pass. |
| [sequences.log](sequences.log) | 20 random turn sequences, with any step allowed under an open card: 20 passed |
| [two-cards.log](two-cards.log), [two-cards-red.log](two-cards-red.log) | Two open cards answered out of order: passes, and fails on the build before |
| [mutant-cards-block.log](mutant-cards-block.log) | Reading only with no card open: the first card test fails |
| [unit.log](unit.log) | Rust, all features: 609 passed, 0 failed, 12 ignored |
| [clippy.log](clippy.log) | Clean on five feature sets, with `clippy::nonminimal_bool` allowed for existing code |

The 5 failures are the standalone session gate (four) and the Claude startup replay, as in the [previous run](../2026-12-21-v0.1.213-parity/README.md). That run's two Node-side failures did not recur.

## A request the engine withdraws

Claude Code sends `control_cancel_request` when it no longer waits for an answer. Node closes the card and the turn goes on. Rust ignored the frame. It now does the same for permission and question cards. Default binary SHA-256 `60668d41bb991faa22a535176cf6e15392d9baec96a4f42ea86a07e727d46f18`.

| Log | Result |
| --- | --- |
| [withdraw-red.log](withdraw-red.log) | Both tests fail on the build before |
| [mutant-withdraw.log](mutant-withdraw.log) | Treating a withdrawal as Stop fails both |
| [differential-withdrawal.log](differential-withdrawal.log) | 329 tests: 299 passed, the same 5 failed, 23 skipped, 2 expected failures |
| [unit-withdrawal.log](unit-withdrawal.log) | 609 passed, 0 failed, 12 ignored, with `OMB_TEST_NODE` supplied by `verification/with-upstream.mjs` |

The scripted engine cannot withdraw a request, so a small relay in front of it sends the frame. No real provider or phone was used.

## Who answered a card

Node stores `answeredBy` on an answered card and sends it in a second frame. Rust left it out and now does the same. Default binary SHA-256 `0ab47d6a1c6c0442f6ac5880c2ce075b62049a62eb13cd4e2a998f67f512412e`.

| Log | Result |
| --- | --- |
| [answered-by-red.log](answered-by-red.log) | Three card tests fail on the build before |
| [conversations-answered-by.log](conversations-answered-by.log) | Conversation and state sequence suites: 125 tests, 120 passed, 0 failed, 3 skipped, 2 expected failures |
| [unit-answered-by.log](unit-answered-by.log) | 609 passed, 0 failed, 12 ignored |

The full comparison was not repeated for this change. A late answer to a question still returns `unavailable`: Node delivers it as a reply to the card, and Rust sends cannot carry `replyToId` yet.
