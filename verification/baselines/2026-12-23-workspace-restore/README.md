# Workspace restore, slice 1: apply a staged restore (2026-12-23)

Scope: F2 slice 1 only. A backup staged by `workspace_backup::stage` is now committed and installed as pinned Node
(v0.1.213, 7e949472) does it: `commit_pending` (Node `commitPendingWorkspaceRestore`: prepares the whole new workspace under
`.backups/<id>/apply/data` and writes `pending-restore.json`), `start_pending` (`startPendingWorkspaceRestore`: attempt count,
limit 2, set-aside notes) and `apply_pending` (`applyPendingWorkspaceRestore`: journal `.backups/restore-journal.json`, safety copy
`.backups/safety-<id>`, per-entry moves, `last-restore.json`, rollback). The server binary calls `start_pending` right after it holds the
workspace lease and before anything reads the data (Node does the same before it loads state). Routes (slice 2), what Node
invalidates after a restore through both servers (slice 3) and stored browser profiles (slice 4) are not done and are not claimed here.

Code: `backend/rust/src/workspace_backup/apply.rs` (apply, journal, rollback, prepare), `paths.rs` (`restoreWorkspacePaths`),
`js_json.rs` (`JSON.stringify` as V8 prints it, so rewritten files are byte-equal), `stage.rs`/`export.rs` (a few items made visible),
`src/main.rs` (the call), `fuzz/fuzz_targets/restore_input.rs` (written, not run).

Every file Rust writes is written to a temporary name, synced and renamed, then the folder is synced; the journal is written before
the first entry moves, so a kill at any step leaves a journal that either server can finish or roll back.

| Log | What |
| --- | --- |
| 01-red-first-full-run.log | the first complete run of the new tests: the damage case "apply folder a link out" failed (my expectation was wrong: Node and Rust both replace the link with a real folder and install; the test now says so). Earlier runs failed on fixture mistakes and are not kept |
| 02-defect-journal-not-written.log | deliberate defect: the journal is not written before the moves. The kill test fails (Node refuses to recover the half-moved folder: "A safety copy already exists for this restore"); reverted, `apply.rs` identical to the tested file |
| 03-green-restore-apply.log | `workspace_restore_apply`: 8 tests, 6 of them the proof below, 2 are the child processes the others start |
| 04-backup-tests.log | `workspace_backup_container` 3, `workspace_backup_export` 7, `workspace_backup_stage` 2 (3+7+2 = 12 pass, 0 fail) |
| 05-lib-unit.log | `cargo test --lib`: 286 pass, 0 fail, 4 ignored (fixture subprocess, z3) |
| 06-desktop-readiness.log | `desktop-readiness` differential on a release build of this tree: 11 pass, 0 fail, 0 skipped |
| 07-clippy.log | clippy `--all-targets -D warnings`, default, `--all-features`, `--no-default-features`: clean. `cargo fmt --check` clean. `oxlint --deny-warnings .`: no output (clean) |

## What the tests prove

* `a_restore_is_installed_as_pinned_node_installs_it_on_formats_2_and_3`: Node and Rust each stage, commit and start the same backup
  (made by Node's own export) in a copy of the same destination. 4 pairs: (source, destination) format (2,2), (3,3), (2,3), (3,2).
  Compared: the result of the start, every file and folder with its mode and text, `.backups` (journal, `last-restore.json`, safety
  tree), and databases (messages, runtime, registry) as logical dumps with journal mode. Masked, because they cannot be shared: the
  moment of the restore (ms and ISO times in JSON), a webhook `secretHash` that is random (a destination hash that was kept is not
  masked), the destination path and the job id. Covered: path rewrite in config/bots/rooms/routines/calendar/messages-*.json/
  messages.db (json, text, search_text with CJK), instruction files, attachment tags, routines disabled and live runs failed,
  webhooks disabled with the destination's secret kept, calendar `nextRunAt` cleared, app triggers disabled, delegations emptied,
  chat follow-ups interrupted with `prompt` dropped, runtime assignments settled, destination browser profiles carried over
  (links kept as links).
* `a_kill_at_every_step_...`: a SIGKILL before each step. Rust is stopped at each of its 50 steps, Node before each of its 59 renames
  (Node has no named steps; its kill point is `fs.renameSync`). After each kill the folder is started by Node and, in a separate run,
  by Rust (all four crasher/recoverer pairs). The result must equal exactly the untouched old workspace or exactly the finished new one
  (compared as above, `.backups` excluded), and a second start must find nothing to do. Rust kill, Node recovers: 45 old, 5 new.
  Rust kill, Rust recovers: 45 old, 5 new. Node kill, Rust recovers: 43 old, 16 new. Node kill, Node recovers: 43 old, 16 new.
* `damage_after_a_restore_is_committed_...`: 14 damages made after commit (flipped, truncated, deleted and added staged file, staged file
  turned into a link out of the folder, manifest checksum changed, request naming no or a malformed id, apply folder and safety copy
  turned into links out, journal not JSON, journal naming `../outside`, a nested path or the identity file). Node and Rust end alike
  (restored or not, set-aside reason and start count); the workspace is byte for byte the old one; a sentinel file outside is
  untouched and nothing appears beside it. The apply-folder link is the one case where both install, replacing the link.
* `a_restore_that_cannot_be_prepared_...`: a full disk (a 2 MiB file, a child limited by `ulimit -f` with SIGXFSZ ignored), a job
  folder the server may not write (mode 0500), a staged file changed after staging, a request made twice, a restore already attempted,
  a wrong password, a backup cut in half and a backup with one flipped byte: each refuses, leaves the workspace and `.backups` as they
  were (no request, journal or safety copy, no job folder for a refused backup), and the full-disk restore still commits afterwards.
* `links_in_the_workspace_are_moved_never_followed`: the old `attachments` folder, a stray file and a profile folder are links to a
  folder outside; after the restore the outside files are unchanged and nothing was added, the links sit in the safety copy as links.
* `the_server_installs_a_waiting_restore_once_it_holds_the_lease_...`: the real binary on a folder whose lease another process holds
  exits with an error and touches nothing; started again after the lease is released it installs the waiting restore
  (`last-restore.json`, no pending request, restored config). The binary then stops on "no MausBot" / roster layout, which the
  Rust server does not yet accept for a workspace in this shape (not part of this work).

The 6 new tests that need Node are in `backend/rust/tests/needs-node.txt`.

## Differences from Node (all of them known to me)

1. A backup made on Windows (source path with a drive or UNC root) is refused before anything is written; Node rewrites it.
2. A message whose attachment tag line needing a rewrite sits beside other non-blank text is refused; Node decides with a markdown
   parser (mdast), Rust has no parser and refuses rather than guess. Standalone tag lines, tags in code fences and attachment fields are rewritten as Node does.
3. A roster with `threadsIn` is refused; numbers JSON.stringify would print differently from serde (integers above 2^53) are refused.
4. Error words: after a missing staged file Node says "The server could not read or write the backup's files. Try again." and Rust
   "No such file or directory (os error 2)" (no path in either); an unreadable journal says "EOF while parsing a value at line 1
   column 6" where Node says "Unexpected end of JSON input". Node's `diskErrorText` mapping belongs to the route layer and is slice 2.
5. Webhook random hashes use `getrandom`, not Node's `randomBytes`; both are 64 hex.
6. Node's kill points are renames, Rust's are named steps; both are exhaustive for their own sequence, not the same sequence.
7. The Rust server does not yet end a restore by restarting the app (routes are slice 2).

## Not done or not run

* The fuzz target `restore_input` is written and registered, not compiled by cargo-fuzz and not run (instructed).
* Linux, a held lease taken mid-apply (the lease is taken before apply; a second process cannot start), a real full disk (a size limit is used), power loss (kill -9 does not lose synced data).
* Slices 2, 3 and 4.
