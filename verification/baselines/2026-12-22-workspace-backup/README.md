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
