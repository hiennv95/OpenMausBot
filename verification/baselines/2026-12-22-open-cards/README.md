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

Not covered: Claude Code withdrawing its own request with `control_cancel_request`, which closes the card in Node. Rust ignores that frame, so the card stays open until the turn ends. No real provider or phone was used.
