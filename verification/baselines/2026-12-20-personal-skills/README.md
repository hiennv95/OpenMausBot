# Personal Claude skill directories

The [pinned Node differential](../../engine-invocation.mjs) uses a fake Claude CLI and a fresh fixture home. It enables `features.claudeUserSkills` and compares the actual `--add-dir`, its link target, and the synthetic skill file. Rust dispatch stays opt-in.

- [Red](red.log) shows that the baseline supplied no personal skill directory.
- [Debug differential green](green.log) shows that the updated dispatch matches the pinned Node invocation. The [focused Rust test](unit-green.log) also covers project skill precedence and cleanup when disabled.
- The [mutant](mutant.diff) lets a same-named personal skill through. The [focused test rejects it](mutant.log).

Run the differential with `OMB_USER_SKILL_FIXTURES=1 OMB_RUST_DEFAULT_BIN=<binary> node verification/with-upstream.mjs node verification/engine-invocation.mjs /tmp/omb-personal-skills.json`.
