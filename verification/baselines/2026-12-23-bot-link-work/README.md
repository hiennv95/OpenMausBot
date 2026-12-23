# Bot link work, wave four

## 1. `GET` and `PUT /api/bot-link/file`, the accepting side

Test: `backend/rust/tests/differential/bot-link-file.test.mjs` (14 tests, formats 2 and 3, pinned Node and Rust over copies of one seeded root).

Served (Node `routes/bot-link.ts:402-430`, `link.ts` `holds`, `incoming`, `outgoingFile`, `link-files.ts`):
- Params checked as Node checks them (400 "send id, way, index and name").
- `GET ?probe=1&bytes=N`: `{have}` is true when the hand-off is already known or the way is `returned`, otherwise whether the bytes are in the spool with exactly that size.
- `PUT`: the bytes go to `bot-link-files/<place key>-<hash>/sent/<index>-<clean name>` (mode 0700/0600, no symlink followed), streamed without holding the workspace, at most 100 MB (413, file removed), a body that breaks is 400 and removed. `returned`, an index outside 0..19, or a hand-off already known is 409 "that file is not wanted here any more".
- `GET` of a file: 404 "that file is no longer kept": Rust has no hand-off out and no result to return.
- The bytes of a hand-off that is refused go; unlinking a place (or all) removes its folders; a new session sweeps what is older than a day or over 2 GiB for a place.
- Not equal to Node by design: Node stores the files of a refused hand-off in the attachment store before refusing; Rust drops them.

Checked against Node with raw requests, not a real dialer: Node's dialer puts files only for a hand-off to a bot the acceptor listed, and Rust lists none until slice 2, so a real dialer cannot be made to send one. Slice 2 runs the dialer end to end including files.

Logs: [file-red.log](file-red.log) (against the previous binary: 4 of 14 pass), [file-green.log](file-green.log) 14/14, [file-defect.log](file-defect.log) (a known hand-off no longer refuses a put: 8 pass, 6 fail; reverted), [file-regression.log](file-regression.log) (13 files, 273 tests, 270 pass, 3 fail: `paired` and its parent, and one Node-fixture start that failed under parallel load; that file passes alone: [file-sync-rerun.log](file-sync-rerun.log) 21/21; companion-revoke-reconnect failed once under the same load and passed alone, 2/2), clippy default and all features, [file-unit.log](file-unit.log) (`spool` has a unit test of names).
The fuzz target also feeds `spool::file_name`; not compiled or run (cargo-fuzz is not installed).

## 1b. Corrections to the file route (review of 0f421ef9)

Test: the same file, now 20 tests (6 new: an empty file, a hang-up, and the sweep, each on formats 2 and 3).
- A partial file is removed by a drop guard that a complete body disarms, so it also goes when the handler is dropped mid-stream. A real client sends 10 bytes of a declared 1000 and resets; both servers end with the same spool tree and the probe says `have:false`. This test was **not red** against the previous binary: hyper delivered the hang-up as a body error and the old cleanup ran. The guard is kept for the case where it does not; the deliberate defect (the guard removes nothing) fails it and the 100 MB test.
- The sweep gives a folder with no file the folder's own mtime (Node `link-files.ts:117`), so a folder `plan` has just made is not removed. Driven end to end: old folder, new folder, an empty new and an empty old folder, one place over 2 GiB (two sparse 1.2 GiB files, the older goes) beside a place that is kept. Node sweeps at its start when the link is on (`host/bot-link-host.ts:197-203`), so the fixture seeds a link record and Node's result is compared; Rust sweeps at the first fresh session. Red against the previous binary: the empty new folder was removed.
- `probe` without `bytes` (or an empty one) is 0, as `Number(null)` in Node, so an empty spooled file answers true; a size that is not a number never equals.
- Not changed: Node's `fetched` on the accepting side takes any file that exists (link-files.ts:96) without comparing sizes; slice 2 will take the bytes only when their size equals the frame's `bytes`. A real dialer never leaves another size (it probes with the size and pushes again), so only a hand-made client differs.

Logs: [fix-red.log](fix-red.log) (previous binary, 14 of 20 pass: empty probe, sweep), [fix-green.log](fix-green.log) 20/20, [fix-defect.log](fix-defect.log) (14 pass, 6 fail, reverted), clippy [default](fix-clippy-default.log) and [all](fix-clippy-all.log) rc=0.
Regression set (13 files, run together): 282 tests, 280 pass, 2 fail, 0 skipped; the two are `paired` and its parent test: [fix-regression.log](fix-regression.log).
