# Native Companion task metadata on both layouts

The default merged release already matches pinned Node on the format 2 inline workspace. The differential uses Node's `seed-history-inline` fixture for that layout and retains the format 3 fixture and assertions. It checks the on-disk format before either backend starts. Rust runs with Claude dispatch off in both cases.

Both release cases pass the cross-conversation pin refusal, accepted rename and pin, provider cursor exclusion, refreshed task state and preservation of the selected transcript. The original red and caught pin mutant are recorded in [the paired metadata evidence](../2026-12-20-companion-metadata/README.md). This follow-up changes only verification.
