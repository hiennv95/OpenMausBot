# Deviation registry: Rust port against pinned Node

**The dispatch switch (`OMB_CLAUDE_DISPATCH=1`) must not be enabled for users while a row under "Blocks enabling" is open.**

## Blocks enabling

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| Stop exit unknown: engine tree may survive a hard kill | Gate | | none yet, planned in the default-dispatch H1 rework | Guard kept; restart must kill the process group before settling. Node has no guard. | |
| Silent tool run over 20 minutes is cut | Gap | | existing test named by default-dispatch on its watchdog rework | Node extends the watchdog on any event and allows tools for 2 h. | |
| ask-grants: `trim()` lets `note.md\u0085` read as an own file (grants.rs:414) | Gate, Critical | | to add with the fix | Not merged. Fix and test first. | |
| ask-grants: `always` widens a sandbox card (asks.rs:200-213) | Gate, High | | to add with the fix | Not merged. Fix and test first. | |

| Bot reads another project's `.env` (#9726) | Gate | milind-soni/OpenMausBot#9726 | none yet | Required by the 34-bot isolation and credentials gate. Rust has no path boundary for bot files. |

| ps cannot run: group kill decided on a null start time (probe_process.rs `started`) | Gate | | to add with the fix in 535b2dbd follow-up | Blocks enabling the switch until fixed. | |
| Release dispatch mounts no agents, phone or data MCP server | Gap | | none (the Rust `mcp agents\|phone` servers list tools and refuse every call; no `mcp data` server exists) | The hook endpoint is wired (`Integrations.hook_url`, pinned by `Claude release dispatch registers the hook endpoint like pinned Node`). Mounting servers that always refuse would list tools Node answers. | |
| Release dispatch passes no settings deny list, user skills dir, tool-search setting or disabled native skills | Gap | | none | `TurnContext` fields stay at their defaults in `prepare.rs`; Node reads them from settings files. | |
| Engine identity unreadable: dispatch refused (Node spawns with a null start) | Deliberate | | `an_engine_is_not_recorded_without_both_identity_fields` | Stricter than Node, an availability cost. | |
| EPERM from a setuid child counts as gone | Risk | | `a_group_nobody_here_can_signal_counts_as_gone` | Node does the same (engine-records.ts:228). Parity, not a fix. | |
| Startup refusal after SIGKILL during a registry write (`pending registry recovery`) | Gate | | none; the hard-kill test waits past the window | Blocks enabling. | |
| Engine survives a crash when the switch is off on restart | Gap | | none | Rust does not look for leftover engines when the switch is off. | |
| Stop on a rollback path: pinned Node cannot resume a turn Rust cut at shutdown (state-models O4) | Gate | milind-soni/OpenMausBot#8459, #7631 | state-invariants O4 test (todo) | Blocks release: the Node↔Rust↔Node rollback gate. | |
| macOS pid reuse after reboot (z3 result sat) | Risk | milind-soni/OpenMausBot#1229 | `verification/state-invariants.md` | Known limitation. | |
| U+00A0 in a Bash command is stricter than Node | Deliberate | | `a_reading_command_keeps_every_character_the_shell_reads` | Node auto-allows `cat note.md<U+00A0>`; Rust asks. | |
| A `ya29.` saved rule makes command-allowlist.json read as corrupt | Gap | | none | Fails closed; Node keeps working. | |
| Leftover #9950 shapes: `Basic …ya29` and URL passwords containing `/` keep a prefix | Gap, High | milind-soni/OpenMausBot#9950 | none | Release blocker under zero critical or high. | |
| `rust/bearer-redaction` superseded by `bearer-whole-token` | Deliberate | milind-soni/OpenMausBot#9950 | `a_bearer_token_holding_a_key_is_one_mask` | Do not merge the old branch on its own. | |
| ask-grants alone carried the ya29 prefix leak (f94bf58d), fixed in the candidate | Gate, Critical | | `upstream_redaction_gaps` | Fixed by removing the early provider pattern. | |

| Stream hold-back also holds back `ya29.` (Rust `PROVIDER_PREFIXES`) | Deliberate | | `reply.rs` tests | Node `shared/redact.ts` has no `ya29` rule, so Node streams text Rust holds back. Holds more, never less. |

## Gaps to close

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| Redaction of nested credentials (#9950) | Gap, High | milind-soni/OpenMausBot#9950 | `backend/rust/tests/upstream_redaction_gaps.rs` | Release blocker under zero critical or high. | |
| Output buffered in memory without a cap | Risk | | none | An uncapped runaway turn could threaten the 30 MB RSS gate. | |
| `commandAllowlist` on Bash cards | Gap | | normalisation removed in the ask-grants differential | Confirm remaining normalisation of cwd only. | |
| Question cards (`AskUserQuestion`, `ask_user`) | Gap | | Rust denies with Node's fallback text | Node shows a question card; Rust does not. | |
| Stop `turn.completed` cost | Gap | | Stop differential | Node reports 0, Rust reports null. | |

## Deliberate deviations

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| `bearer-whole-token`: a Bearer token holding another shape | Deliberate | milind-soni/OpenMausBot#9950 | `backend/rust/tests/secret_properties.rs` (`bearer_whole_token` in the Node differential), `template_privacy::credentials::tests::removes_secrets_outside_the_publication_patterns` | Rust output is Node's output with one mask over a Bearer token that holds a mask, applied after every other pass. | |
| Ask-required approval vs Node `full` default | Undecided | | `prepare.rs` (hardcoded `ApprovalMode::Ask`) | Decide whether this stays. | |
| Stricter than Node: session rule destination (#9564) | Deliberate | milind-soni/OpenMausBot#9564 | `Claude Ask-mode stays stricter than pinned Node where Node is wrong` | Rust uses `session` where Node returns `localSettings`. | |
| Stricter than Node: `ya29.` token (#9706) | Deliberate | milind-soni/OpenMausBot#9706 | same test (`google-token`) | Rust masks and refuses to save the token; Node shows it. | |
| Stricter than Node: `..` through a symlink | Deliberate | none | same test (`own-files-dotdot`) | Rust shows the card; Node auto-allows. | |
| Stricter than Node: held values masked as one span | Deliberate | | `mask_held` property tests | Node's sequential replace can leave a tail exposed. | |
| Upstream 330bb2d4b not adopted | Deliberate | milind-soni/OpenMausBot commit 330bb2d4b | `ask-approval.md` ("Where Rust deliberately differs") | Post-pin change lets a non-shell tool be allowed whole for the session; Rust asks. Revisit on re-pin. | |
