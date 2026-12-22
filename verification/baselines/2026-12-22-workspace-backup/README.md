# Workspace backup, slice 0: the encrypted container (2026-12-22)

Scope: only the `.ombbackup` envelope of `server/workspace-backup.ts` (v0.1.213): `OMB-WORKSPACE-1\n`, salt 16, IV 12,
AES-256-GCM body (header as AAD), tag 16; key = scrypt N=2^17 r=8 p=1. No route, export or restore exists in Rust yet;
slices 1-3 of F2 (export, restore, safety) are not started.

Code: `backend/rust/src/workspace_backup.rs` (`seal`, `open`), `workspace_backup/gcm.rs` (streaming GCM on `aes`, `ctr`, `ghash`),
`workspace_backup/scrypt.rs` (the `scrypt` 0.11.0 crate behind a one-at-a-time lock).
`open` checks the tag over the whole body first and only then writes plaintext, so no unauthenticated byte reaches disk
(Node writes it first and deletes the job afterwards); a failure leaves no staging file.

| Log | What |
| --- | --- |
| 01-red-module-absent.log | new test file, module not compiled in: does not build |
| 02-green-container.log | `workspace_backup_container`: Rust opens a backup made by pinned Node's `createWorkspaceBackupSnapshot`; Node's decryption of Rust seals of 0, 1 MiB+17 and 2 MiB bytes; wrong password, flipped header/body/tag bytes, truncation, wrong magic, short file, short password, symlink: refused with Node's text, no plaintext left. 3 pass, 0 skipped |
| 03-green-unit-vectors.log | RFC 7914 scrypt vectors 1-3 (vector 4 needs 1 GiB, not run), McGrew-Viega GCM cases 13-16 incl. empty, partial block, AAD, six chunkings, tamper and length limit. 10 pass |
| 04-defect-tag-unchecked.log | deliberate defect (tag check disabled): the refusal test fails; reverted |
| 05-peak-rss.log | peak RSS of one test process doing scrypt N=2^17: about 139 MB. The backend's 30 MB budget does not hold while a backup key is derived (128 MiB table); one derivation at a time (mutex) |
| 06, 07 | clippy `-D warnings`, default and `--all-features`: clean. `cargo fmt --check` clean |
| 08, 09 | reruns on fresh release builds of this tree (default and contract-fixture): desktop-readiness + bot-move-size 51 pass 0 skip; standalone-network 9 pass 0 skip |

Not done: fuzz target `fuzz/fuzz_targets/backup_container.rs` is written but not compiled or run (cargo-fuzz not installed, and
`fuzz/Cargo.lock` could not be refreshed offline). `cargo deny` not installed; new crates are all `MIT OR Apache-2.0`.
Node/Rust comparison of scrypt at N=2^17 is covered by the container test (keys must agree to decrypt).

## The `scrypt` crate

Logs 01-09 were recorded with a hand-written scrypt. The user then approved downloading the `scrypt` crate, which replaced it; `scrypt` 0.11.0 and `salsa20` 0.10.2 were the only packages added, both MIT OR Apache-2.0, and no locked version moved. The tag is now also checked as the body is decrypted. After both changes the 3 container tests pass (`10-crate-container.log`); the 10 unit vectors passed with the crate, before the second tag check was added. Peak memory was not measured again.

## Slice 1a: the export engine (library only, no route)

`backend/rust/src/workspace_backup/export.rs` (`create`) and `tar.rs` (ustar + PAX path writer; the `tar` crate 0.4.47 is only a
build dependency of the optional duckdb feature and its source is not on disk, so it was not used). Follows
`createWorkspaceBackupSnapshot` (workspace-backup.ts:316-470): sorted walk (UTF-16 order), `omitted_from_workspace_backup` and
`valid_relative` from bot_move_files.rs, per-file sha256 with the changed-while-copying checks, `config.json` cut to the portable keys,
webhook secrets removed, `bots.json`/`groups.json` taken from `registry.db` rows when flipped (`registry::read_part`), messages/runtime/bursts
databases taken whole with `VACUUM INTO` and set to DELETE mode (rows held only in the WAL arrive), manifest, tar, then `seal`.

| Log | What |
| --- | --- |
| 20-red-export-first-run.log | first run: 3 fail (my fixture's config was not valid for Node's schema; a case-twin test that clobbered config.json on this case-insensitive disk; the Node-refused `Config.json` spelling was not refused) |
| 21, 22 | green: `workspace_backup_export` 3 pass. Pinned Node's own `stageWorkspaceBackup` (decrypt, tar checks, manifest, checksums, roster and database counts) accepts the Rust export, and its manifest entries, summary (minus id, time, bytes), file contents and message rows equal Node's own export of the same workspace, format 2 and format 3 (rows in registry.db); `.db` sizes and hashes are not compared (different SQLite writers). Refusals leave the workspace byte-identical and no job folder |
| 23-defect-webhook-secret-kept.log | deliberate defect (webhook `secretHash` kept): 2 tests fail; reverted |
| 24, 25 | clippy `-D warnings` default and `--all-features` clean; `cargo fmt --check` clean |
| 27 | container tests still 3 pass |

Refused by Rust (Node carries them): any symbolic link (Node follows or skips some), `OMB_CLOUD_ROLE=team` (private-thread filter), top-level followed links.
Not ported: `parseStoredConfig` normalisation of `config.json` (the portable keys are copied as stored; the fixtures use valid configs), the i18n
text of the too-large-Data error, `threads`/`messages` counts only from `messages.db`. `forbiddenArchivePath` exemptions (legacy mailbox, thread rows,
link state) are approximated. Not run against a live server, with a held lease, or on Linux. No route, restore, journal or kill-at-each-stage test exists yet.

## Slice 1b: config.json normal form, and the forbiddenArchivePath exemptions

`portable_config` (export.rs) does not copy `config.json` as stored. Rust has no copy of Node's zod `storedAppConfigSchema` (which drops unknown nested fields
and checks every value), so it carries a value only when it already is in the schema's own form, in the schema's own key order, for `profile`,
`language`, `features` (the 27 keys of `featureConfigSchema`) and `threadTitles.followUp`, and refuses everything else with a message: unknown or secret-looking
nested fields, wrong types, `threadTitles.model` set, and the sections `budgets`, `billing`, `rooms`, `threads`, `localVm`, `browserProfiles`
(not ported: a workspace that sets one cannot be exported by Rust yet). No existing Rust code parses these (settings_status.rs, compat.rs and provider_settings.rs read other fields).
`forbidden()` is now Node's `forbiddenArchivePath` with its three exemptions (legacy mailbox, thread rows, bot-link state); `bot_move_files.rs` only made
`excluded`, `excluded_auth` and `LINK_STATE_FILES` public and added `set_aside_registry_copy`.

| Log | What |
| --- | --- |
| 30, 32 | `workspace_backup_export` 6 pass: valid configs carried byte-for-byte as Node carries them; an unknown field in `profile` or `features` (Node drops it, Rust refuses), invalid types (both refuse), known unported sections (Rust refuses); 21 spellings (case variants of excluded names, thread rows, link state, mailbox files, hook tokens...) get the same outcome and the same entry list from Node and Rust |
| 31-defect-thread-rows-exemption.log | deliberate defect (thread-rows exemption removed): the spelling test fails; reverted. The legacy-mailbox exemption cannot be reached in Node either (`excludedWorkspaceAuthPath` skips those names first), so no test can tell it from absent |
| 33, 34, 35 | clippy default and `--all-features` clean, `cargo fmt --check` clean, bot_move_files test |

## Slice 1c: the six other config sections

`budgets`, `billing`, `rooms`, `threads`, `localVm`, `browserProfiles` and `threadTitles.model` now go through the same normal-form gate
(`in_form` over a per-section spec with the schema's types, limits (limits taken from config.ts, local-vm-settings.ts, container-limits.ts, shared/bot-threads.ts)
and key order). `browserProfiles` is carried only as `[]` (a stored profile is migrated by Node, so a non-empty list is refused). Numbers are carried only when
JavaScript and serde_json print them the same way (integers, plain fractions), so `1e3` and `10.0` are refused. A price key that JavaScript would reorder (an array index such as `123`) is refused.

| Log | What |
| --- | --- |
| 40, 42 | `every_config_section_is_carried_as_node_carries_it_or_refused`: 17 valid configs equal Node's archived config byte for byte; 38 invalid ones (every limit on both sides, missing required keys, strict extra keys, wrong types) are rejected by Node and refused by Rust itself (not merely by Node's later staging); 8 not-in-form ones (unknown nested secret, reordering key, migrated profile, number spelling) are refused. 7 pass in the file |
| 41-defect-rooms-limit.log | deliberate defect (rooms limit 1441): fails; reverted. A first version of the test counted a refusal by Node's staging as Rust's refusal and missed this defect: the test now requires Rust's own refusal |
| 43, 44 | clippy default and `--all-features` clean |

## Slice 2: restore staging (`stage`)

`workspace_backup/stage.rs` and the reader half of `tar.rs` follow `stageWorkspaceBackup` (workspace-backup.ts:574-690) in its order: decrypt (tag first, `open`),
`inspectTar` (compression signature, every entry: name rules, root, type, duplicates and case twins, directory sizes, size limits, parents), extract into
`.backups/<id>/staged` only, `validateManifest`, entry-count and file-set checks, per-entry type/size/checksum, rosters, config normal form, webhook secrets,
message-database counts, then the newer-version refusal, `ready.json`, and the plaintext archive removed. Any failure removes the job folder. Nothing is written outside `.backups/<id>`.

| Log | What |
| --- | --- |
| 50-red-stub-accepts-everything.log | RED: the tests against a stub `stage` that accepts everything: 2 fail, listing 30+ refusal cases Node refuses and the stub staged |
| 51, 52, 60 | GREEN: `workspace_backup_stage` 2 pass. 38 hand-built archives (path escape, absolute, backslash, colon, device name, other root, symlink, hardlink, char device, FIFO, duplicate, case twin, no manifest, no data, missing parent, missing and extra files, changed contents, wrong checksum, size, mode, version, format, unknown keys, relative source, bytes and roster mismatches, non-portable config, duplicate manifest path, bad client state, wrong password, newer version, truncated, cut in half, bit flip, not a backup, 50 GiB sparse file, bad tar checksum, tar cut short, gzip payload) get Node's own refusal and, except where Node's words come from the tar library or the duplicate/case-twin ordering, Node's own words; each refused one leaves no job folder and the workspace untouched. A backup made by pinned Node and one made by Rust are both staged, with their config, a long path and the message database intact, and no plaintext archive left |
| 53-defect-checksum-unchecked.log | deliberate defect (checksum comparison disabled): the refusal test fails; reverted |
| 54, 62 | unit tests (12): scrypt and GCM vectors, 200 noise or damaged tars never panic and are refused, wrong-shaped manifests refused |
| 55, 56 | clippy `-D warnings` default and `--all-features` clean; fmt clean |
| 61, 63, 64 | container (3), bot_move_files (1), export (7) rerun after the last change: all pass |

Fuzz targets `backup_tar` and `backup_manifest` (fuzz/fuzz_targets) are written and registered but NOT compiled or run: cargo-fuzz is not installed and
`fuzz/Cargo.lock` cannot be refreshed offline. The unit test above is a deterministic stand-in, not a replacement.
Different from Node: a tar that ends inside an entry's data, or whose header checksum is wrong, gets our own words ("The archive is damaged...") where Node's come from the tar library; Rust refuses a config Node would accept if it holds a value outside the normal form.
