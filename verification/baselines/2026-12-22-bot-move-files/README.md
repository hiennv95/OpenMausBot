# Which files a bot move carries, 22 December 2026

The first piece of the bot move protocol: the rules pinned Node v0.1.213 (`7e949472`) uses to choose the files a moving bot carries and the paths a workspace backup leaves out, credentials and sign-ins among them. `backend/rust/tests/bot_move_files.rs` asks pinned Node about about 1,000 paths (each top-level name the rules name, with case and temp-file variants, under fourteen subpaths, and bot folders with reserved, dotted, traversing and non-ASCII names) and requires Rust to answer the same four questions alike for every one. It passes; the Rust suite has 616 passed, 0 failed.

[mutant.log](mutant.log): a build that drops the `github/` sign-in rule fails the test, which names the paths that would then move.

Not covered yet: the size route and the move states that use these rules.
