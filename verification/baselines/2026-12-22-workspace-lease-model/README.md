# Workspace lease model re-checked, 22 December 2026

Base: `codex/rust-backend-replay-baseline` at 042276da. Upstream: `7e949472` (v0.1.213). macOS arm64. The spec, configurations and the full write-up are in [`verification/formal/RESULTS.md`](../../formal/RESULTS.md), section "Re-check against upstream 7e949472 and Rust at 042276da".

| Log | Result |
| --- | --- |
| [main.2026-12-22.out](main.2026-12-22.out) | TLC v1.7.4, Rust root, macOS: every invariant holds, 1,294,824 distinct states, depth 49 |
| [linux_rust_child.2026-12-22.out](linux_rust_child.2026-12-22.out) | Linux start ticks, cross-incarnation tokens: holds, 1,636,117 distinct states, depth 56 |
| [node_root.2026-12-22.out](node_root.2026-12-22.out) | Pinned Node root: `MutualExclusion` violated at depth 17, finding 1 |
| [rust-mutant-no-post-link-check.2026-12-22.log](rust-mutant-no-post-link-check.2026-12-22.log) | `claim` without its check after `linkat`: `a_claim_that_fails_its_post_link_check_removes_its_own_record` fails, 13 of 14 |
| [rust-lease-unit.2026-12-22.log](rust-lease-unit.2026-12-22.log) | Restored: 14 of 14 |

Command for the unit runs: `cargo test --locked --lib workspace_lease` in `backend/rust`. TLC: `java -cp tla2tools.jar tlc2.TLC -workers 1 -config cfg/<name>.cfg WorkspaceLease.tla` in `verification/formal`.

Not done here: the Z3 specifications in `verification/formal/smt/` (no `z3` on this machine).
