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

# Slice 2: the `/api/workspace-backup/*` routes (2026-12-24)

Code: `backend/rust/src/workspace/backup_routes.rs` (merged in `main.rs` after the workspace routes), `export.rs` (`create_cancellable`: a
flag ends the walk and the sealing, so a client that hangs up stops an export), `protocol.rs` (`NoSniffExempt`), `main.rs` (the
lease-guard layer now sits inside `private_json`, so its refusals carry `cache-control: no-store` and `nosniff` as Node's gate
refusals do), `standalone_sessions.rs` (`SessionRead::id` no longer test-only), `first_bot.rs` (`WRITTEN_BY` visible: the app version).
Test: `backend/rust/tests/differential/workspace-backup-routes.test.mjs`, pinned Node and Rust side by side, formats 2 and 3.

Served: `GET status`, `POST client-state`, `POST export`, `GET download/<id>` (with `Range`, `If-Range`, `ETag`), `POST upload`, `POST preview`,
`POST restore`, and Node's 404 `Unknown backup operation.` for anything else. Rights: the desktop owner or a session with the admin scope; the same
session is required again after the body is read and inside the exclusive section (403 "Your session changed..."); an artifact belongs
to the session (or `local-owner`) that made it; one operation at a time (409); four artifacts at most; one hour of life; 50 GB + 256 MiB upload cap;
free disk of three times an upload; export ended after 6 hours or by a hang-up. No route logs anything (no `println`/`eprintln`/log call in the module);
errors carry only fixed texts, and the disk's own words are replaced by Node's (`The server could not read or write the backup's files...`, the no-room text).

**501, decided before anything was written** (after the same rights check): `export-jobs/<id>`, `preview-jobs/<id>`, `uploads/<id>` (GET, PUT, DELETE). The answer says:
"This server runs a backup in one request: use POST /api/workspace-backup/export, and POST /api/workspace-backup/upload for a file. Background jobs and uploads in parts are not available here."
The desktop app's backup page uses those routes for large backups, so it cannot yet back up or restore through this server.

| Log | What |
| --- | --- |
| 10-red-routes-first-run.log | first run of the route test: Node refuses every export because the fixture's HOME is inside the workspace (the rig had to be given a home outside it, see below) |
| 11-defect-owner-not-checked.log | deliberate defect (an artifact is served to any session): the flow test fails (another session could restore); reverted |
| 12-green-routes.log | 10 tests pass, 0 fail: 6 gates (formats 2, 3 x one owner, two admins, a member) x every caller the rig has (owner, owner without origin, admin phone, chat phone, revoked phone, companion, browser page, bot-link sign-in, no sign-in...) x 23 requests, status, headers and body equal; 2 flows (formats 2, 3); concurrency and hang-up; limits and 501 |
| 13-desktop-readiness-after-routes.log | `desktop-readiness`: 11 pass; its list of accepted write routes gained `DELETE`, `PATCH`, `POST`, `PUT /api/workspace-backup/{*rest}` |

The flow test compares, for both servers: the export answer, who may download, the download headers, six ranges, the file itself (pinned Node's
`stageWorkspaceBackup` opens both and the summaries agree), upload, a wrong-password preview, preview, a second preview of the same upload, restore by another session (404), restore,
status after it (`pendingRestore`, `busy`), a second restore, and `.backups/pending-restore.json` plus the prepared `apply/data` folder on both.
The concurrency test sends two exports at once to each server (one 200, one 409 with Node's words) and, on each, drops the connection once the export's job folder exists:
the job folder goes, `busy` falls, the next export is made.

Rig changes: `scripts/control-omb.ts` takes the fixture's home from `OMB_TEST_HOME` in the environment its caller passes, and only a folder inside the system's temporary
folder (else it throws); `verification/upstream-source.mjs` hands that variable from the test process to it. Nothing sets it except this test.

## Differences from Node (slice 2)

1. Background jobs and uploads in parts: 501 (above).
2. Rust has no workspace-wide gate: while an export runs, writers that take the lease wait, but a request that does not is not refused (Node answers 503 to all requests during maintenance), and after a restore is committed other requests are not refused until restart (Node keeps its gate locked). `status.busy` is true while an operation runs or a restore waits, as Node's.
3. `status.reasons` is always `[]` (Rust keeps no ledger of active turns, automations or computers), and an export is never refused for a busy workspace.
4. No `restarts` or `restarting` (Node adds them only in My Cloud) and no refusal of a restore while team computers are assigned (Rust has none).
5. File and folder counts in a summary are masked in the comparison: Node's copy of the fixture also holds the folders its launch makes.
6. The `Err` words of a body Node's zod rejects are written by hand from zod's output for the shapes this route takes; a body outside those shapes (for instance unknown extra keys) is accepted as zod accepts it, but I did not list zod's wording for every type.
7. The expiry sweep runs every 60 s and at each request; abandoned job folders and upload files are reclaimed at start, as Node does.
8. A second `operate` check: Rust takes it for `upload` and `preview` as Node's `operate` does; `restore` takes the lease for the whole commit.

## Not done in slice 2

* A fuzz target for the request bodies: their checks live in the binary crate, which the fuzz crate cannot reach; the JSON goes through `json_input` and the archive/manifest/tar targets cover the rest.
* No Linux run; no real full disk on a route (the library case is proved in slice 1).

# Slice 3: what a restore keeps, drops and invalidates (2026-12-24)

Test: `what_a_restore_keeps_drops_and_invalidates_is_what_pinned_node_does_on_formats_2_and_3` in `backend/rust/tests/workspace_restore_apply.rs`
(registered in `tests/needs-node.txt`). For source and destination formats 2->2, 3->3, 2->3 and 3->2 it builds a source and two equal destinations
holding transcripts (`messages-*.json`), receipts (`delegation-receipts.json`), configuration, a paired device in `sessions.json`, queued and waiting
automations and delegations, link state (`bot-link*.json`, `bot-link-files/`), hook tokens, `sessions.json.open`, `platform-v1/`, secret folders,
the command allow-list and the automation queue key, each marked with the side it came from. Pinned Node's restore (its own functions, run in a child) and Rust's
(`stage`, `commit_pending`, `start_pending`) run on the two destinations from one backup; the results, every path, mode and byte of both folders, are equal, and no file named
above carries a byte of the source: the destination's devices, sessions, tokens, links and keys stand as they were and the backup's are not imported.
What Node does with them, Rust does: the sessions stay (a restore signs nobody out) and nothing in the backup can sign anyone in.

* Red: the first run failed on my own wrong assertion (I had invented two file names Node does carry over); there was no run where Rust differed. The defect run is the evidence that the test can fail.
* 14-defect-session-file-not-kept.log: `sessions.json` no longer treated as kept in place: the tree comparison fails; reverted. (A first defect, hook tokens not treated as ephemeral, was NOT caught: the export already leaves them out, so nothing of them reaches the apply step. Not kept.)
* 15-restore-apply-after-slice-3.log: the whole file, 9 tests pass (slice 1's 8 plus this one), 398 s.

## Not done in slice 3

* The comparison is of the installed folders from the restore functions of both servers, not of both running servers after a restart: the rig's pinned-Node copy of a fixture carries no `.backups` folder and its prepared data holds the original folder's paths, so a Node server cannot be restarted on a copy with a waiting restore without changing that rig, which belongs to other work. The route flow of slice 2 does compare both servers up to the committed restore (`.backups/pending-restore.json` and the prepared data).
* Neither server's HTTP views (the bot list, a thread's messages) were compared after a restore; a Rust server on a restored workspace was started only as far as slice 1's server test reaches.

# Slice 4: browser profiles

This workspace keeps no browser profile that a backup should carry: Node leaves out the `.browser-profiles` folders (`excluded`), a Chromium profile folder
inside a bot's folder (one holding `Local State`) and notes it as a warning ("... left out with their sign-ins, cookies and caches"), and the config key `browserProfiles`
is carried as `[]` (the list of names, no data). On restore the destination's own profile folders stay (slice 1's links test, and the restore fixture's `vm-home/.browser-profiles`).
So the answer is: not carried, on purpose, as in Node. What was missing was a proof for the folder case in bot folders: `workspace_backup_export` now seeds one
(`workspaces/bot-1/chrome/Local State` and `Default/Cookies`), the Rust export must equal Node's export, entry for entry and warning for warning, and the folder must not be in the archive.
17-defect-profile-folder-carried.log: the profile check disabled, the test fails ("workspaces/bot-1/chrome was carried"); reverted. 18-export-with-profile-folder.log: passes.
Not rerun: the other 6 tests of that file (the fixture change touches only the first).

# Review follow-ups (2026-12-24)

* The layer order in `backend/rust/src/main.rs` changed for **every route**, not only the backup ones: `link_guard` now sits inside `private_json`, so a bot-link session's refusal carries `cache-control: no-store` and `nosniff` as pinned Node's gate refusal does. The test that shows it is `workspace-backup-routes.test.mjs` (the gate tests, "bot-link sign-in" caller, which compare headers); the older cloud-send gate test does not compare headers, so nothing there would have shown the difference.
* The doc comment of `create` is back on `create`; the draft attachments of a backup are parsed with `json_input`; `rewrite_messages` reads and updates the messages in batches of 500 by `rowid` instead of loading them all. After these, `a_restore_is_installed_as_pinned_node_installs_it_on_formats_2_and_3` and the slice-3 test pass again (2 passed, 89 s); the other seven tests of that file were not rerun.
* **Not done** (asked for, not reached; the quota ended): holding other work during and after a restore as Node does (`workspace-backup-maintenance.ts`: 409 and `reasons`, the write gate, the send racing a commit); the job and part routes (`export-jobs`, `preview-jobs`, `uploads`), which still answer 501; and the comparison of both servers after a restart. Until the hold exists, a message sent after a committed restore goes into the workspace the restart sets aside. This is the main reason the branch should not be merged yet.

## The workspace is held, and a restored one starts (macOS, 2026-12-24)

- `maintenance.rs` ports `workspace-backup-maintenance.ts`: 409 with `reasons` while a bot or room works or a request is being
  answered; 503 for the rest while a backup runs; after a prepared restore the server keeps the workspace lease until it stops,
  so no writer gets in. Compared with pinned Node: every caller after a restore, and a bot at work, formats 2 and 3.
- Starting Rust on a folder it had restored had never been tried, and failed three ways. A folder marked format 3 whose
  records the backup had put inline asked for a `registry.db` that no backup carries: Rust now marks such a folder format 2
  (Node keeps the marker and reads the records). `messages.db` arrives in rollback mode: it is turned to WAL, as Node does.
  The next backup could not open a cleanly closed WAL database read-only. The test now restores, starts, writes and backs up again.
- Not as Node: a sign-in without the scope for a path hears 503 before its 403; `/api/bot-link/sync` is refused after a
  prepared restore; only turns of bots and rooms and open requests count as work, which is all this server runs.
- `export-jobs/<id>`, `preview-jobs/<id>` and `uploads/<id>` are served (`backup_routes/jobs.rs`) and compared with pinned Node:
  states, repeats, other callers, malformed and out-of-turn parts, a client that hangs up mid-part, cancelling.
- 19-defects-hold-and-parts.log: the hold let go after a restore, and a part accepted before its turn: 3 of 13 tests fail; reverted.
  20-green-hold-jobs-parts.log: 13 of 13.
- Not compared: the timers (15 minutes, one hour, six hours), a full disk, and a request held open while an export runs.
