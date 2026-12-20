# Native Companion read marks on both layouts

The existing merged release matches pinned Node on encrypted Companion conversation read marks with Claude dispatch off. The format 2 fixture is seeded by the same pinned Node code as format 3 with the inline layout enabled. The differential asserts the workspace format before starting either backend.

Both cases compare complete HTTP responses and the refreshed snapshot. The test reads the authority for each layout, `bots.json` for format 2 and SQLite for format 3. It verifies the saved read flag and cursor and checks that the held and selected records remain unchanged. The original red and caught guard mutant are in [the read mark evidence](../2026-12-20-companion-readmark/README.md). This follow-up changes only verification.
