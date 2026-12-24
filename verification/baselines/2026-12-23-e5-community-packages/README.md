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
- A template that uses features Rust does not install yet is refused with 422 and writes nothing (pinned against Node, which installs it).
- `mutant-format-2-guard.log` is from before format 2 installs existed. `mutant-refusal-message.log`: with the old generic refusal the test fails.

## Gaps

- Not installed yet (422, nothing written): playbooks, presets, connections, examples, team brief, cron routines, `mascotExpression`/`mascotBody`/avatar pictures, rooms in a personal bot.
- Organization library: no Rust implementation.

## C1: installing on format 2

- `registry/write/bots/inline_batch.rs` adds the bots, rooms and department to `bots.json`, `groups.json` and `section-contexts.json`; `append` in `registry/write/bots.rs` only hands over to it. `bots.json` goes through `inline::write`, the same writer a bot that arrives by a move uses, so the shadow rows follow.
- What is stored equals pinned Node's files, key order included, with ids and times masked. One intended difference: `approvalMode: "ask"` and `autoApprove: false`, where Node stores no level and answers `full`.
- A Chief of Staff in charge of every department also gets the new one in `managedSections`, on disk and in the open window, as Node does.
- `rust-inline-append.json` holds the earlier text of the three files and of `routines.json` until all are written. An error, or a stop found at the next start, puts them back and removes the new bots' `workspaces/` and `skill-state/` folders. Files changed since by another backend are kept. The order is department, bots, rooms, so Node can open a stopped workspace.
- Each new bot gets `bots/<id>/SOUL.md`, as on Node, on both formats. The differential compares it.
- An install that fails while writing skills removes the new bots' `workspaces/` and `skill-state/` folders, on both formats.
- Evidence: `c1-differential.log` (formats 2 and 3 against pinned Node, plus the stopped install), `c1-gate.log` (summary of fmt, Clippy, Rust tests, oxlint).

Gaps:

- A process killed while it writes skills or `routines.json`, before the journal exists, leaves those files behind (both formats).
- The Chief's new department is written on format 2 only; format 3 does not add it yet.

## C2: BotMRR v1 Markdown

- `botmrr.md`, and a `bot.md` or `team.md` whose frontmatter says `botmrr: 1`, install through the same upgrade as v1 package JSON. The preview's checks run first, so a file the preview refuses is not installed.
- Fields a v1 package does not have are dropped, as Node drops them; that now covers v1 JSON too.
- For `botmrr.md`, missing frontmatter, a missing section and another BotMRR version are refused in Node's words.
- Evidence: `c2-differential.log`, `c2-gate.log`.

Gaps:

- A `bot.md` or `team.md` without frontmatter gets Rust's own sentence, which `template_preview_answers_and_refuses` in `protocol.rs` pins; Node says "This Markdown is missing YAML frontmatter".
- A v1 file with playbooks, such as pinned Node's own `legacy-botmrr.v1.md`, is refused with 422 and writes nothing until playbooks are installed (C4).

## C3: skill files and seed notes

- The files a skill lists beside `SKILL.md` are written under `workspaces/<bot>/skills/<skill>/`, private and never executable, with `files`, `filesSha256`, `source`, `warnings` and `skippedFiles` in `skill-state/<bot>/skills.json`. Notes go to `MEMORY.md` and `memory/<topic>.md`, with credentials masked.
- Checked before anything is written: plain relative paths inside the skill (no `..`, hidden, generated, device or key-file names, six levels at most), text only, no credential, 30 files, 128 KB a file, 512 KB a skill, 4 MB of skills in the package; notes only as `MEMORY.md` or `memory/<topic>.md`, 256 KB each, 100 files, 1 MB. The preview refuses the same.
- Writing follows no link: a bot's folders are created or must be real folders, and files are opened without following one.
- The differential compares every file, its mode and the skill state with pinned Node, and sends nine unsafe packages to both.
- Evidence: `c3-differential.log`, `c3-gate.log`, `c3-related.log`. The last one is this suite with `desktop-readiness`, `task-writes` and `bot-arrive`: 106 of 106, none skipped, with the default and the `contract-fixture` release builds both made from this code. macOS arm64 only.

Gaps:

- Website passwords the server holds are not looked for in skill files or notes, as Node does by value; Rust does not hold them.
- Names that differ only in Unicode composition count as two files; on macOS the second fails to write and the install is undone, where Node refuses the package.
- Notes are not added to the memory search index at install.
- `fuzz/smoke.sh` was not run: it needs a nightly toolchain, which this machine does not have.

## After the merge with the base branch

`merge-2026-12-24.log`: E5 with `codex/rust-backend-replay-baseline` at `1ecf7dc3b` passes 655 Rust tests (15 ignored) and 106 of 106 comparisons with pinned Node, macOS arm64.

## Decisions

Decided by the project owner in the E5 session. The project-wide decisions of 24 December 2026 are in `tasks/rust-migration-master-plan.md`.

- 23 December 2026: a bot installed from a package keeps `ask`: it may use tools, and asks the person first. Not chosen: `full` as on Node, and a bot that can only chat. It does not change bots made any other way.
- 24 December 2026: merge the base branch into E5 and test again before starting E9 (Data workspace). E9 has not been started.

## Rows for `verification/deviation-registry.md`, to add at the merge

| Item | Type | Issue or link | Pinning test | Note | Reviewed by |
| --- | --- | --- | --- | --- | --- |
| A bot installed from a package asks first | Intended | | `community packages on format 2` and `... on format 3` | Rust stores `approvalMode: "ask"`; pinned Node stores no level and answers `full`. Only for bots from a package. | user, 2026-12-23 |
| A new department from a package on format 3 is not given to a Chief in charge of every department | Gap | | | Format 2 matches Node (`server/department-grants.ts`). | |
