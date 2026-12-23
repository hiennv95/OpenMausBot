# Community packages on the default Rust build, 23 December 2026

Task E5, branch `rust/team2-e5-community`, from `7ac4766f7`. macOS arm64 only. Publishing (ADR 0002) and the organization library are out of scope here.

## What changed

- `/api/share/import`, `/api/share/export`, `/api/share/{id}`, `/api/share/{id}/download` and `/api/share/{id}/save` were only in the `contract-fixture` build. They now live in `workspace/share` and are mounted by the default build when it owns a workspace with a writer; without one (an empty folder) the default build keeps answering only `?preview=1`, as before. A bot installed from a template is added to the stored-bot mirror and to the inbox and search roster, so later writes on it (a new task) work.
- Refusals carry Node's words: `invalid JSON body`, `This folder has no bot.md or team.md.`, `A template folder holds bot.md or team.md, not both.`, `This Markdown has invalid YAML frontmatter`, `<file> is not valid JSON.`, and Node's newer-package sentence with status 400.
- `openmaus.package` v1 JSON installs as Node's `upgradeV1` does it: `chiefOfStaff` becomes `team.leader`, the team takes the package name (60 UTF-16 units, trimmed), the release is normalized, routines stay paused, inline skills become `skills/<name>/SKILL.md`.
- Export refuses only a bot that owns a routine, not every workspace that has `routines.json`.
- The ZIP checksum is computed in place (CRC-32/IEEE, checked against `123456789` → `CBF43926`), so the default build needs no `crc32fast`.

## Evidence

`backend/rust/tests/differential/community-packages.test.mjs`, default release binary against pinned Node `7e949472`:

- Format 3: v2 bot folder, v2 team folder (rooms, skills, weekly routine), `openmaus.package` v1 JSON and legacy `openmaus.team` JSON install with the same answer as Node (ids and install ids normalized); seven malformed uploads, each as install and as preview, get Node's status and body and leave the workspace byte-identical; the installed bot and a team member take a new task; export and download give the same parsed document as Node; the download reinstalls on both; Rust restarts with the same roster; pinned Node reopens the folder, shows the same roster and writes a task.
- Format 2: every package is refused with 501 before anything is written; Node installs them; Node reopens the folder afterwards.
- A template that uses features Rust does not install yet is refused with 422 and writes nothing (pinned against Node, which installs it).
- `mutant-format-2-guard.log`: without the format 2 refusal the test fails. `mutant-refusal-message.log`: with the old generic refusal the test fails.

## Gaps

- Format 2 workspaces: `registry/write/bots.rs` adds bots in batches only to format 3 (`task writes require workspace format 3`), and `registry/` is outside this task. Rust answers 501 where Node installs.
- Not installed yet (422, nothing written): playbooks, presets, connections, examples, team brief, cron routines, skill sidecar files, agent `seed` memory, `mascotExpression`/`mascotBody`/avatar pictures, rooms in a personal bot, legacy BotMRR v1 Markdown (`botmrr.md`).
- Organization library: no Rust implementation.
