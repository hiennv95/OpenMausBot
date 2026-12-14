Top finding: the Rust file does not exist at commit `0674580e`. It is an untracked worktree file, so this review compares that worktree file against the committed TypeScript file.

**Cache format defects**

1. The Rust write can omit `checkedAt` and `build`. Those fields are skipped when they are `None` in [startup_catalog.rs](/Volumes/CORSAIR/projects/openmuse/backend/rust/src/engine/startup_catalog.rs:87), but the TypeScript write always stores both fields. The TypeScript read treats missing fields as `null`, so such a file is never fresh. It will cause a new engine read at each start.

2. The Rust module has no stamp logic. The TypeScript write sets `checkedAt` from the refresh start time, sets `0` for an unconfirmed list, and sets `build` from the current build. The Rust `write` function stores the caller's entry as given. A caller that reuses an old entry can therefore store a new list with an old time or an old build, and the next start will read the engine again.

3. There is no Rust caller yet. A search finds only the module declaration, so the reopened-engine rule and the refresh timing are not wired in. The `fresh` function takes `reopened` from a caller, but no code in this file tracks which engines opened in this run. The TypeScript code tracks that set itself.

**Freshness defects**

4. The core freshness test matches the TypeScript rule: same build, age from zero to six hours, and model config time not newer than `checkedAt`. I found no defect in that test itself.

5. The Rust read accepts any JSON number for `checkedAt`, including values written as a large exponent that become non-finite in `f64`. The TypeScript read rejects a non-finite time and stores `null`. In Rust, a non-finite time will fail the freshness test, so this is safe, but it loses the clean “unknown time” state and can re-save as `null` through `f64` serialization.

**File safety defects**

6. Reads and writes can fail on a linked data path. Each path part is opened with `O_NOFOLLOW`, including the data directory and the cache file. A data directory whose last part is a link fails at once, where the TypeScript code follows it. Only “not found” is turned into a cache miss. Other errors, such as a loop, a non-directory, or no permission, are returned as hard errors. The TypeScript read turns every read error into a cache miss.

7. An invalid instance id also differs. The TypeScript path helper returns `null`, and the read returns `null`. The Rust `filename` function returns an `InvalidInput` error from both `read` and `write`. A caller that expects a quiet cache miss must now handle an error.

8. The Rust write narrows permissions. New folders get mode `0700`, and the cache file gets `0600`. The TypeScript code uses the normal process mask. If the desktop app and the server run as different users on one data folder, the Rust file can block the TypeScript server. The TypeScript read then treats it as no cache and reads the engine again.

9. The Rust write has a size cap of 4 MiB and returns `FileTooLarge`. The TypeScript code has no cap. A large but valid catalog that the TypeScript code would save will fail to save in Rust.

10. The Rust write does not sync the file or the folder before or after the rename. This matches the TypeScript startup write, which also sets `durable: false`, so it is not a regression against that file. A power loss can still lose the newest cache file.

No files were edited, and git was not changed.
