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

## Z3

Z3 5.5.0 (`pip install z3-solver` in a temporary virtual environment). Each run is `z3 <spec>.smt2 + <spec>_theorems.smt2` from `verification/formal/smt/`; every theorem must answer `unsat` and the checks marked "expect sat" `sat`.

| Output | Result |
| --- | --- |
| [z3-lease_claim.out](z3-lease_claim.out) | a live owner is never retired, and an exited owner of this boot is retired: `unsat`; non-vacuity `sat` |
| [z3-lease_delegation.out](z3-lease_delegation.out) | only the recorded direct parent's capability is accepted, a dead predecessor's record is refused on Linux: `unsat`; on macOS `sat`, the known limit (finding 4) |
| [z3-settlement.out](z3-settlement.out) | four settlement theorems `unsat`; non-vacuity `sat` |
| [z3-lease_claim.mutant.out](z3-lease_claim.mutant.out) | Without the assumption that start ticks do not change, "a live owner is never retired" becomes `sat` |

The `dead` predicate of `lease_claim.smt2` matches `prove_dead` in `backend/rust/src/workspace_lease.rs:99-130` branch by branch: a different machine is busy; the same machine on an earlier boot is dead (Linux also needs the same host); otherwise the same boot, and on Linux the same namespace, are required; then `ESRCH` is dead, and a live or `EPERM` probe is dead only when Linux start ticks differ.
