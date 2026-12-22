# Workspace lease: TLA+ model and TLC results

Files:

- `WorkspaceLease.tla` is the spec.
- `WorkspaceLease.cfg` is the primary configuration. It is the same as `cfg/main.cfg`.
- `cfg/*.cfg` holds the other configurations.
- `runs/*.out` holds the raw TLC output. `runs/*.trace.txt` holds condensed counterexamples.
- `scripts/run.sh` runs TLC, and `scripts/trace.py` condenses a trace.

Sources modelled (read-only):

- Rust: `.worktrees/reads/backend/rust/src/workspace_lease.rs`, as it stands in the worktree on 2026-12-14.
- Node: `electron/data-dir-lease.mjs` at the pinned commit `0674580efe916bd6853dcaa52ec452f4b052f10b`. The file `server/data-dir-lease.ts` only re-exports it.

## Tooling

| jar | URL | SHA-256 |
|---|---|---|
| v1.7.4, the latest stable release, which I used as primary | https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar | `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88` |
| v1.8.0 prerelease (build 2026.12.13, rev 5b5eae3) | https://github.com/tlaplus/tlaplus/releases/download/v1.8.0/tla2tools.jar | `a44d1d017b5f3c3c3e55434793e4ab35e740d08f3da2327b4733a184f90ed8b6` |

The Java runtime is the JetBrains JBR 21 bundled with Android Studio.

There is a known problem with v1.7.4. After a full exploration (0 states left on the queue), it sometimes throws `ArithmeticException: Division by zero` instead of printing its verdict. This happened in the `main` run, in `linux_rust_child` with workers set to auto, and in every `live_linux` run. I re-ran those configurations with `-workers 1` or with v1.8.0. Each re-run explored exactly the same number of states and reported "No error has been found". The output files from the crashed runs are kept as `runs/*.v174.out`.

Commands:

```
cd /tmp/omb-agents/formal
scripts/run.sh main                                  # v1.7.4, workers auto
JAR=tools/v1.8.0/tla2tools.jar scripts/run.sh main   # v1.8.0
WORKERS=1 scripts/run.sh linux_rust_child
# equivalent raw call:
"/Applications/Android Studio.app/Contents/jbr/Contents/Home/bin/java" -cp tools/tla2tools.jar \
  tlc2.TLC -workers auto WorkspaceLease.tla -config WorkspaceLease.cfg
```

## What is modelled

### Processes

| id | code |
|---|---|
| `R` | Rust `WorkspaceLease::acquire` (`workspace_lease.rs:275-283`), `claim` (`:304-337`), `Drop`/`release_owned` (`:343-357`) |
| `N` | Node `acquireDataDirLease` (`data-dir-lease.mjs:678-757`) |
| `P` | The Electron desktop parent. It runs Node `acquireDataDirLease`, and its `release()` first calls `assertNoLiveDelegatedChild` (`:739`). It spawns `C` with `v1:<pid>:<token>`. |
| `C` | The delegated child. Rust version: `acquire_delegated` (`:286-302`) and `validate_parent` (`:383-411`). Node version: `validateChildDelegation` (`:647-676`). |
| `X` | A Rust acquirer that runs only in the liveness harness. |

### Steps

Each step is one syscall or one liveness probe. The pieces are:

- The child-slot guard (`check_delegated` / `assertNoLiveDelegatedChild`). It reads the record in one step and probes it in the next.
- Linking the candidate into the lease (`linkat` / `linkSync`).
- The stale-record path:
  - read the lease;
  - `prove_dead`;
  - link the reaper record at generation *g*;
  - read the reaper record and probe it (one step, because the record is immutable);
  - re-check;
  - compare the lease with the snapshot;
  - `prove_dead` again;
  - unconditional `unlink`.
- Release: compare, then unlink.

The differences between the two implementations follow the code:

- **Rust root** runs the guard before every link and after a successful link (`:313`, `:328`). It also runs it between winning the reaper election and the compare (`:529`).
- **Node root** runs the guard once, before preparing the candidate (`:680`). It has no guard inside the loop and none after linking (`:701-705`).
- **Rust child** runs `validate_parent` at every one of those points, including the second `getppid()` (`:406`). The start-ticks check exists only on Linux (`:403-405`).
- **Node child** runs `matchesLiveParent` before and after the child-slot claim (`:658`, `:667`). It has no `getppid` check. Liveness is `ownerIsAlive`, meaning a pid probe plus Linux start ticks.

### Environment

- Crash: SIGKILL at any step, leaving the process's files behind.
- PID reuse: a dead PID slot is restarted with a new incarnation.
  - `Detect=TRUE` means Linux start ticks are compared.
  - `Detect=FALSE` means macOS, where a reused pid looks alive.
- Parent death while the child lives: the child's `getppid()` stops matching the parent.
- Capabilities `P` can hand to `C`:
  - its current token;
  - a stale token from an earlier lease;
  - a forged well-formed UUID;
  - `ForeignCap`: the token of another live owner, which `P` did not issue.
  - `CrossIncCap`: a token of a dead predecessor at the same pid.

### Atomicity assumptions

All of these are stated in the spec header.

1. `link(2)` (`linkat`, `linkSync`) is an atomic exclusive create. It fails with `EEXIST` if the name exists. This is what makes the lease and the election records exclusive.
2. `unlink(2)` is atomic. Rust and Node remove whatever is at the name when the unlink runs (`:532`, `:574`), not the record they checked.
3. Every record is fully written and fsynced before it is linked. The candidate is written with `O_EXCL`, `write_all`, then `sync_all`, so readers never see partial records. Candidate files have unique names (pid plus UUID) and nobody else touches them, so they are not modelled.
4. Election records (`lease.reap-<t>[-<digest>]`) are never unlinked by the protocol. That makes the generation chain append-only. Successor names are derived from the predecessor's token, so a chain is fully identified by its length.
5. File-system operations on one local volume are sequentially consistent.
6. The kernel updates `getppid()` atomically when the parent exits.
7. `kill(pid, 0)` returns `ESRCH` only when no process holds the pid.

## Properties and results

The primary configuration (`WorkspaceLease.cfg`) uses:

- `RootProcs={"R"}`, `ChildImpl="rust"`, `Detect=FALSE` (macOS);
- `MaxTok=4`, `MaxGen=128`, `MaxCrashes=2`, `MaxRestarts=1`, `MaxSpawns=2`;
- `ForeignCap=TRUE`, `CrossIncCap=FALSE`.

The invariants are:

- **MutualExclusion**: two live processes believe they own the workspace only when one is the child and the other is the root owner whose current token the child was handed.
- **RootExclusion**: no two root owners at the same time.
- **NoTheft**: recovery never unlinks the record of a live incarnation.
- **NoBlindUnlink**: an unlink never removes a record other than the one its caller checked.
- **DelegatorIsSpawner**: an owning child's capability names the process that spawned it.
- **ChildAdmittedByLiveRecord**: a child owns only if its admitting check saw a record that was live, matched the capability, and was really issued. Forged tokens never pass.
- **NoGhostRecord**: a live record on disk belongs to a process that is in its lease critical section.
- **RescueSucceeds**: `phase="rescue" ~> Owner("X")`, under weak fairness on `X`. This is the liveness property.

| config | difference from main | result | states generated / distinct | depth |
|---|---|---|---|---|
| `main` (`WorkspaceLease.cfg`) | none | **pass** (v1.8.0; v1.7.4 crashed after completing) | 3,481,135 / 1,294,824 | 49 |
| `main_big` | `MaxTok=5`, `MaxCrashes=3` | **pass** | 53,608,136 / 18,265,517 | 67 |
| `linux_rust_child` | `Detect`, `CrossIncCap`, plus ChildAdmittedByLiveRecord | **pass** (`-workers 1`, and v1.8.0) | 4,330,819 / 1,636,117 | 56 |
| `node_child_linux_noforeign` | Node child, Linux, no foreign cap | **pass** | 4,349,764 / 1,653,454 | 56 |
| `node_root_rootexcl` | roots `{N,R}`, `MaxSpawns=1`, root-only invariants | **pass** | 37,897,312 / 12,622,239 | 56 |
| `live_mac` | rescue harness, `MaxTok=3` | **pass** (RescueSucceeds) | 448,135 / 223,215 | 47 |
| `live_linux` | as `live_mac`, Linux | **pass** (v1.8.0; v1.7.4 crashed in the liveness phase) | 476,869 / 241,845 | 52 |
| `rescue_*_safety` | safety approximation of liveness | **pass** | mac 448,135 / 223,215; linux 476,869 / 241,845 | 47 / 52 |
| `node_root` | roots `{N}` | **MutualExclusion violated** (finding 1) | 357,762 / 134,206 | 17 |
| `node_child_mac_noforeign` | Node child, macOS | **MutualExclusion violated** (finding 2) | 1,976,140 / 722,007 | 25 |
| `node_child_mac`, `node_child_linux` | Node child with `ForeignCap` | **DelegatorIsSpawner violated** (finding 3) | 12,266 / 22,057 | 10 / 11 |
| `mac_crossinc`, `mac_crossinc_me` | `CrossIncCap`, macOS | **ChildAdmittedByLiveRecord / MutualExclusion violated** (finding 4) | 105,214 / 2,324,221 | 14 / 26 |
| `live_gen1` | `MaxGen=1` | **RescueSucceeds violated** (finding 5) | 447,519 / 222,599 | — |

Every configuration that uses only Rust root acquirers passes every invariant. This covers both platforms, crashes, PID reuse, stale, forged and foreign capabilities, and parent death. Rust's post-link guard (`workspace_lease.rs:328`, through the closure at `:279-282`) is what closes the race in finding 1. Neither election variant ever unlinked a live record or a record it had not checked. That holds even though the unlink at `:532` is unconditional.

## Findings: counterexamples reproduced against the code

### 1. Real race in the pinned Node reference: a root acquirer and a delegated child both own

Trace: `runs/node_root.trace.txt`.

| step | who | what |
|---|---|---|
| 3 | `N` | `assertNoLiveDelegatedChild` finds no child (`mjs:680`) |
| 6 | `P` | owns the lease |
| 8 | `P` | `release()` → `assertNoLiveDelegatedChild` finds no child yet (`:739`) |
| 10–14 | `C` (the child `P` launched while owning) | validates, links `.openmausbot-server-child/…lease`, re-reads the root lease and sees `P`'s record |
| 15 | `P` | unlinks the root lease (`:745`) |
| 16 | `N` | `linkSync` succeeds and it returns as owner with no re-check (`:703-705`, `:732-736`) |
| 17 | `C` | probes and accepts. Both `N` and `C` now own the workspace. |

This is real in the Node reference. Node checks the child slot only before linking, so it can miss a child that linked in between. The Rust child's `validate_parent` (`:387` read, then `:397-406` compare) has the same read-then-compare window, and so does Node's `matchesLiveParent`. Neither child can detect `N`, because the safety obligation sits with the root acquirer. Rust's root acquirer re-checks after linking (`:328`): the model with `R` in place of `N` passes. So the Rust implementation is not at fault.

The race affects any mix with a standalone Node server. It needs a desktop that releases while its utility child is still starting, plus a standalone Node server starting in that window. The window is narrow, but no test covers it. The pinned reference cannot be changed, so the options are to record it as a known risk, or to fix it upstream by adding a post-link `assertNoLiveDelegatedChild` with release-on-failure.

### 2. Node child + macOS PID reuse: the child is admitted by a dead parent's record

Trace: `runs/node_child_mac_noforeign.trace.txt`.

1. `P#1` owns the lease and spawns `C`.
2. `P#1` is killed.
3. `R` proves `P#1` dead and starts its recovery.
4. A new Electron process `P#2` gets the same pid.
5. `C` reads `P#1`'s record, and `ownerIsAlive` sees the pid alive (`mjs:142`, `:470-478`, with no start ticks on macOS).
6. `R` unlinks the record. `P#2`, a Node root with no post-check, links.
7. `C` accepts, and both `C` and `P#2` own.

This is real for the Node child only if the child outlives its parent. The Node design relies on Chromium ending the utility process with its browser process, as its comment at `:146-151` says. With that assumption the trace is unreachable. The Rust child rejects this trace because `getppid()` stops matching (`:384`, `:406`). That is a strength of Rust, and it matters because Rust children do outlive a killed parent. The test `orphaned_rust_child_blocks_new_workspace_owners_until_it_releases` shows this.

### 3. The Node child accepts a capability from a live owner that is not its parent

This is a design difference, not a mutual-exclusion bug. `validateChildDelegation` has no `ppid` check (`mjs:653-657`), so knowing the token, which lives in the lease file with mode 0600, is enough. Rust enforces `getppid() == pid`, and the test `rust_rejects_valid_delegation_from_a_live_process_that_is_not_its_parent` covers that. With a foreign capability, mutual exclusion still holds in the model, because the child is grouped with the owner whose token it holds.

### 4. macOS, cross-incarnation stale token (`CrossIncCap`): Rust's `validate_parent` cannot tell the parent's pid apart from a dead predecessor's

The scenario: a new process `P#2` reuses the pid of `P#1`, which died holding the lease, and hands its child `P#1`'s token. On Linux, `owner.start != process_start(pid)` rejects this (`:403-405`). On macOS, `start` is `None`, so the child is admitted against a dead record (`mac_crossinc`). Mutual exclusion then fails only if the root that becomes co-owner is Node (`mac_crossinc_me`: `P#2` acquires through Node with no post-check).

I judge this outside the realistic threat model and excluded it from main (`CrossIncCap=FALSE`). Electron's `utilityServerLeaseEnvironment` only hands out its own live lease's token (`mjs:752-755`), and a fresh process at a reused pid never knew `P#1`'s token unless it read the lease file. I am recording it as a known macOS limitation, not as a modelling artifact.

### 5. Bounded election generations

With `MaxGen=1` (`live_gen1`), one reaper that died after winning the election blocks every future acquirer: "exceeded the generation limit" (`:566-568`, `mjs:561`). With the real limit of 128, the same thing takes 128 interrupted recoveries of the same stale record. After that the workspace needs manual cleanup. This is a design bound, not a bug. With `MaxGen=128`, liveness holds.

The liveness harness kills every process at once and then runs one Rust acquirer. Liveness also assumes no live process sits on a dead owner's pid. On macOS a reused pid blocks recovery for as long as that process lives (`prove_dead`, `:118-127`). That is conservative behaviour, not a deadlock.

## Scenarios mapped to existing tests

Rust tests are in `backend/rust/tests/workspace_lease.rs`, plus the unit tests in `src/workspace_lease.rs`. Node tests are in `electron/data-dir-lease.node-test.mjs` (`dl`) and `server/data-dir-lease.test.ts` (`sd`) at the pinned commit.

| modelled scenario | tests |
|---|---|
| A live root owner excludes a second root, both directions, Rust vs Node; release then reacquire | `rust_and_node_exclude_each_other_and_release_for_switchback`; unit `lease_roundtrip_and_live_owner_refusal`; dl "a standalone contender cannot enter…", sd "holds one directory…" |
| A crash leaves a stale record that is recovered | `node_reclaims_the_complete_lease_left_after_rust_crashes`, `rust_reclaims_a_node_crash_and_excludes_competing_writers`; unit `dead_owner_is_retired_and_live_owner_is_not`; sd "recovers the complete lease left by a crashed child" |
| Concurrent recovery elects exactly one winner | `rust_reclaims_a_node_crash_and_excludes_competing_writers` (two threads, **same pid**), `simultaneous_node_and_rust_recovery_admit_one_writer`; dl "boot identity does not weaken exclusion: only one of many live racers wins" |
| A live reaper blocks; a dead reaper is succeeded at the next generation | `rust_waits_for_a_node_reaper_and_recovers_its_interrupted_election`; dl "a crashed stale-lease reaper can be succeeded…" |
| Release compares then unlinks, and never removes a changed record | `release_preserves_a_changed_owner_record`; unit `release_only_unlinks_within_the_original_directory`; sd "will not release a lease whose owner token changed" |
| Delegation with a stale token, or a malformed one | `pinned_node_parent_and_rust_child_preserve_exclusion_and_recover_each_other` (`runRust('reject', stale)` and the malformed string); unit `delegation_requires_canonical_pid_and_token`; dl "an invalid child capability fails closed…" |
| A capability from a live owner that is not the parent | `rust_rejects_valid_delegation_from_a_live_process_that_is_not_its_parent` |
| Child-slot exclusion and recovery of a dead child; a parent's release is refused while its child lives | `pinned_node_parent_and_rust_child_…` (Node child crash, then Rust child recovers; `busy` for second children; `parent.release()` throws); dl "fallback children serialize and recover…", sd "allows only one live child…" |
| The parent dies while the child lives, and the orphan blocks new owners | `orphaned_rust_child_blocks_new_workspace_owners_until_it_releases`; dl "a new parent refuses to pass an orphaned live delegated child" |
| A root acquire with a live delegated-child record | `corrupt_and_delegated_leases_are_never_claimed_by_rust`; unit `delegated_and_invalid_records_are_refused` |
| PID reuse (Linux start ticks, a reused pid treated as stale) | Node only: dl "a pid this container reused…", "a stale lease whose pid was recycled by a root-owned daemon…". No Rust test. |

### Scenarios the model covers that no test exercises

1. **The Rust root's post-link guard firing.** In this scenario a child links between the root's pre-check and its `linkat`, and the root must drop its fresh lease (`:328` and the `Drop` path). Finding 1 shows this guard is what separates Rust from Node, yet no test reaches it.
2. **A parent's `release()` racing a starting child.** This is finding 1, for both Rust and Node children.
3. **A Rust child's post-link `validate_parent` failing**, so it drops the child lease. This happens when the parent dies or releases between the child's pre- and post-validation, through the `ret = owner` failure branch.
4. **A crash inside Rust's own recovery windows.** The windows are after winning `reap-<t>` and before the compare or unlink. The existing test fabricates a Node reaper record instead of killing a Rust reaper mid-protocol.
5. **The TOCTOU between compare and unlink in `retire_dead_owner`** (`:530-532`), which NoBlindUnlink checks. No test exercises it, and it is probably untestable without fault injection.
6. **Rust's Linux PID-reuse path.** In this path, `start` ticks differ, so the owner is proven dead (`:121-124`) and the parent is rejected (`:403-405`). Unit tests use only pid 999999.
7. **A well-formed but never-issued (forged) UUID token.** Tests use a stale token and a malformed string. Both hit the same `owner.token != token` branch, so the risk is low.
8. **Exhausting the 128-generation limit** (finding 5).
9. **Concurrent recovery inside the child slot.** This means two children, or a child and a reaper, racing on `.openmausbot-server-child/…reap-*`. The tests cover only sequential recovery.
10. **Liveness after every process dies mid-protocol.** Only single, quiescent crashes are tested.

## Scope and limitations

- **One machine, one boot, one directory inode.** These paths are not modelled: `machine`/`boot`/`ns`/`host` mismatch (fail-closed `busy`), the earlier-boot shortcut (`:106-111`), Windows, and `check_directory` rename detection. The tests covering them are listed in the mapping table where relevant, for example `rust_preserves_foreign_and_unverifiable_lease_records`. Invalid or corrupt records are not modelled either. The code refuses them, which only threatens liveness.
- **Node `clearRecords*` helpers are not modelled.** These are Cloud and container start-up helpers that unlink other machines' records.
- **Bounded checking only.** The bounds are 2–3 crashes, 1 PID reuse, 2 spawns, 4–5 tokens, and at most 3 processes acting at a time. This is not a proof for unbounded runs.
- **The liveness harness is narrow.** It kills everything at once and then runs one solo acquirer with weak fairness. It does not show that contending live acquirers always eventually make progress, and they can starve each other with `busy` errors by design.
- **One step per syscall.** Reading an immutable election record and probing its pid are merged into one step. Every other read and probe is a separate step.

## Re-check against upstream 7e949472 and Rust at 042276da, 22 December 2026

- Node: `git diff 0674580e 7e949472 -- electron/data-dir-lease.mjs server/data-dir-lease.ts` is empty, so findings 1–4 still describe the pinned reference.
- Rust: the lease protocol is unchanged since the model was written. The changes add the configured path, the delegated root handle and `ensure_current`, a read-only check of the held record. The line numbers above are from 2026-12-14. Current ones: `acquire` `:277`, `acquire_delegated` `:289`, `claim` `:310` (checks `:317` and `:320`, `linkat` `:321`, post-link check `:337`), `release_owned` `:378` (unlink `:382`), `validate_parent` `:418` (`getppid` `:419`, start ticks `:440`), `check_delegated` `:470`, `retire_dead_owner` `:554` (unconditional unlink `:567`), generation limit `:602`, `prove_dead` start check `:122`.
- TLC v1.7.4 (jar SHA-256 `936a2620…`, as above; it prints `TLC2 Version 2.19 of 08 August 2024`), one worker. The v1.8.0 prerelease jar now has SHA-256 `b6cd3c35…`, not the one recorded above, so it was not used.

| config | result | states generated / distinct | depth | output |
|---|---|---|---|---|
| `main` | **pass** | 3,481,135 / 1,294,824 | 49 | `runs/main.2026-12-22.out` |
| `linux_rust_child` | **pass** | 4,330,819 / 1,636,117 | 56 | `runs/linux_rust_child.2026-12-22.out` |
| `node_root` | **MutualExclusion violated** (finding 1) | 460,992 / 171,765 | 17 | `runs/node_root.2026-12-22.out` |

Scenarios listed above as untested that now have tests:

- 1 and 3: `a_claim_that_fails_its_post_link_check_removes_its_own_record` fails the third check, the one after `linkat`, in `claim`, which root and child acquisition share. Removing that check (`:337`) fails it: `runs/rust-mutant-no-post-link-check.2026-12-22.log`, 13 of 14 lease unit tests; restored, 14 of 14 (`runs/rust-lease-unit.2026-12-22.log`).
- 8: `recovery_stops_at_the_generation_limit_without_touching_the_stale_record`.
- 9: `concurrent_child_slot_recovery_uses_claim_because_acquire_delegated_requires_a_live_parent_and_leaves_a_single_replacement_owner`.
- 4 is covered only by written reaper records (`recovery_continues_past_a_reaper_that_crashed`), not by killing a Rust reaper mid-protocol.

Still untested: 2 (a parent's release racing a starting child, for which only the Node reference is unsafe), 5, 6 (needs Linux), 7 and 10.
