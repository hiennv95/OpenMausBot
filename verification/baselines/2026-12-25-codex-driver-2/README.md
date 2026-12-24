# Codex driver, second piece (plan task A2)

Adds to `backend/rust/src/codex/` what a real conversation needs next. Wiring into conversations is not part of it. Node is pinned v0.1.213 (7e949472). The first piece and its inventory: `../2026-12-25-codex-driver/README.md` (updated where a line changed).

Everything below was run against the fake app-server in `server/testing/fake-codex-app-server.ts`, with an isolated temp `HOME` and `CODEX_HOME`, fake login files holding plain words, and no network. No real Codex, ChatGPT or Claude account, no Keychain, no `~/.codex`.

## 1. Pieces, one commit each

| Step | What | Rust |
| --- | --- | --- |
| 1 | Signed-in Codex home: the linked private home inside the data folder (`keepChatsOutOfCodexHistory`), keyring logins, Team Cloud exclusions, login file states and a file being rewritten, the login-race retry, plan-model hiding; the refusal of a home holding `auth.json` is lifted | `home.rs`, `login.rs`, `core/events.rs` |
| 2 | The person's own stdio MCP servers (`integrations.custom`) mounted through `thread/start` and `thread/resume` config, `features.shell_snapshot=false` and shell exclusions for private variables, startup wait, `mcpServer/startupStatus/updated` and the Team tools notice | `mcp.rs` |
| 3 | Images in turn input, native skill denials, `turn.progress` for patches, `unsupported call` rollout notices | `images.rs`, `skills.rs`, `progress.rs`, `rollout.rs` |
| 4 | Elicitation forms and app-access approvals opened as cards, answered only by the caller | `elicitation.rs` |
| 5 | Session rebuild from `recoveryText` (missing, archived, busy, other-provider and encrypted-content refusals, cold ephemeral), dropped sessions, instruction overflow and unsupported-update resets with the 85 000 / 800 000 limit | `recovery.rs`, `instructions.rs` |

## 2. Security: what is read and written

`auth.json` is never copied, hard-linked, opened, printed, logged or compared. It is only `stat`ed (device, inode, size, mtime, ctime become a stamp), `canonicalize`d to decide whether a link is expected, and symlinked (never copied) into the private home. The comparison `files()` in the differential records kind, mode, link target and whether the link resolves for it, and never its size or content. Codex's own account answer comes from a separate `app-server` child (3 s limit, 16 KiB cap, stderr discarded).

Paths written, all of them:

- the person's own Codex home (`$CODEX_HOME` or `~/.codex`): the folders `worktrees`, `skills`, `plugins`, `cache`, `logs`, `mcp-oauth-locks` are created mode 0700 when absent. Nothing else. Node does the same.
- the private home `<data>/providers/codex-own/<sha256 of the instance id>/codex/`: folders, symlinks into the person's home, removal of a link that no longer points where it should and of a folder Codex made there that is empty (`.system`, `.DS_Store` only, or a lock-free `mcp-oauth-locks`).
- `<data>/codex-instructions/<hash>.sha256`: the instruction receipts (first piece).

Read only: `config.toml` of the home (only for a turn with custom MCP servers, to refuse a server of the same name), `/etc/codex/{managed_config,requirements}.toml`, the rollout file Codex names (opened with `O_NOFOLLOW`, 16 MiB cap, from where it ended last time), images the caller names (read whole, mime from the caller).

Per-turn tokens: Node passes the values of a mounted server's variables in the app-server process environment. `argv` and the thread `config` carry names only (`env_vars`). The differential compares argv, environment and every JSON-RPC message, so a value in argv or config would fail it. Rust does the same. Verified: no value appears in argv in any scenario.

An approval is never granted by the driver. A card (permission, question, elicitation form, app access) is answered only by `respond`; at the end of a turn every open card is declined with source `system`. A form's `accept` content is built only from the caller's reply, and only when the reply came from the person (`source: user`) and fits the schema; a dismissal, a denial, an allow on a form, a late or malformed reply is `decline`.

## 3. What matches Node

145 scenarios (40 from the first piece, 105 new), each run on both drivers against the same fake app-server script, compared on argv, environment, every JSON-RPC message, the events in order, process end, the answers `respond`/`steer`/`interrupt` returned, and the files left on disk with kind, mode, link target and where it resolves (`home/.codex`, `data/providers/codex-own`, the names in `data`).

| Group | Scenarios |
| --- | --- |
| Login home and race retry | 20 |
| MCP mounts | 11 |
| Images, skill denials, patch progress, unsupported-call notices | 11 |
| Elicitation forms and app-access approvals | 42 |
| Session rebuild, dropped sessions, resets | 21 |

Commands (from the worktree root; `cargo build --example codex_driver` first, in `backend/rust`, with `CARGO_TARGET_DIR` under the worktree and `CARGO_INCREMENTAL=0` through `cargo-slot.sh`):

```
export PATH=/Volumes/CORSAIR/projects/omb-rust-build/tool-shims:$PATH
OMB_RUST_BIN=$PWD/backend/rust/target/debug/omb-backend \
  node verification/with-upstream.mjs node --test backend/rust/tests/differential/codex-driver.test.mjs
```

Result, five runs in a row: 145 tests, 145 pass, 0 fail each time (`differential-run.txt` is the fifth). `scenarios/` holds what both drivers produced for each new scenario (scrubbed: home as `~`/`<root>`, no user, machine or absolute paths, no token-shaped strings). `red-first.txt` has one planted defect per step, each seen failing and then reverted.

Also: `cargo test --locked --lib codex::` 43 passed; `cargo fmt --check`; `cargo clippy --locked --all-targets -D warnings` clean for default, `--all-features` and `--no-default-features`; `oxlint --deny-warnings .` clean; fuzz target `codex_messages` builds (`cargo check` in `backend/rust/fuzz`) and now also asserts that nothing the app-server prints makes the driver answer `{action:"accept"}`. `Turn::parse` is the only new outside input beyond the app-server's lines (images, `deniedNativeSkills`, `recoveryText`, `integrations`), and that function is already fuzzed.

## 4. Deviations from Node

1. **Elicitation `pattern`.** Node runs the schema's regular expression with JavaScript's engine. Rust keeps only what the `regex` crate reads the same way (ASCII literals, `\d`, `\w`, escaped punctuation, classes without negation, no `.`, groups or alternation, at most one unbounded quantifier, 200 units) and declines the form, with the usual notice, for any other pattern; Node would open the card for some of those (`a.b`, `\s`, `[^x]`).
2. **Numbers.** An integral answer below 9e15 is sent as an integer, any other as a double; Node prints JavaScript's text. Both parse to the same JSON number.
3. **Stopping a settled turn.** Node captures the process tree (a synchronous `ps` on macOS) before signalling the app-server, so the app-server has read the declines written while settling. Rust waits 15 ms after settling before it signals (`SETTLE_POLL`). Without it the scenarios "form interrupted while open" and "app access interrupted while open" fail on the decision the fake recorded.
4. **Skill denials.** Node reads the bot's `native-skills.json` and the imported-skills index itself from `botId`. The Rust driver takes the result from the caller as `deniedNativeSkills: {names, origins}` (the differential gives Node the `botId` and a file, Rust the list). The Codex `-c skills.config=[…]` argument is compared and equal.
5. **Images.** The caller names `{path, mime}`; Node's `codexImageInputs` is matched for the three error words (missing, no access, a folder) and for the data URL. Mimes: png, jpeg, gif, webp.
6. **Own MCP servers only.** `integrations` must be `custom` stdio servers (no URL servers, no tool scope); anything else is still refused whole by `Turn::parse`.
7. **Plan route.** `unsupported-input` (plan route refuses audio) is unreachable while the plan route is refused.
8. **Notices on `eprintln!`.** The home linking notes (a link replaced, an entry skipped) go to stderr once per process instead of Node's `console.warn`.

## 5. Left

- Compaction (`codex-compact.ts`, `compactSession`) and warm process reuse (`codex-warm.ts`): not started. Both change the `Driver` surface (a second entry point, a process kept between turns) and need their own review.
- The harness's own MCP mounts and tool scope (`harness_mcp`, `agents`, `computer-use`, the directory mount's auto-accepted search tools): the driver mounts the person's stdio servers only.
- Split prompts (`systemStable`, `systemVolatile`, roster, layout; a receipt that carries them is refused), `mentionTurn` effects, guest and shell-off turns (`environments: []`), `codex exec` background text, launch slots, catalog/identity/rate-limit reads, MCP images in tool results, plan, managed and endpoint sign-in modes, the Custom approval level, a CLI setting that carries arguments.

## 6. Proposed registry rows

| Area | Row |
| --- | --- |
| Codex driver | Elicitation forms with a `pattern` the `regex` crate cannot read as JavaScript does are declined with the "can't show yet" notice, not opened as a card. |
| Codex driver | A settled turn's app-server is signalled 15 ms after the last write, standing in for Node's synchronous process-tree capture. |
| Codex driver | Native skill denials come from the caller (`deniedNativeSkills`), not from the bot's skill state read inside the driver. |
| Codex driver | Compaction, warm reuse, the harness's own MCP mounts and split prompts are not ported. |

Progress text: "Codex driver, second piece: signed-in homes and the login race, the person's own MCP servers, images, skill denials, patch progress, unsupported-call notices, elicitation and app-access cards, and session rebuild now match Node on 145 differential scenarios (5 runs). Compaction, warm reuse and the harness mounts remain."
