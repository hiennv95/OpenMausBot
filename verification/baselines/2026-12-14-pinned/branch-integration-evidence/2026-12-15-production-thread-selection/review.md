# Desktop conversation selection

The previous default release returned 405 even with the desktop owner credential. The default release now reads and writes selection under the workspace lease on a settled format-3 workspace. Pinned Node sees the same selected conversation and history after Rust exits. The HTTP differential inspects the private resume cursor in SQLite and checks that the response omits it. It also verifies that a subsequent metadata write keeps the selection and that a changed lease owner leaves the registry generation unchanged.

Muse CLI identified a potential panic if cache state diverged after the database committed. The implementation now validates the bot and task in the locked cache before saving and applies the same selection fields after a successful commit. Removing the in-memory update makes the subsequent metadata write restore the stale selection, which fails the differential.

Inbox and notification writes occur in sequence after selection. They can still fail after selection commits. The lease fault covers ownership loss before the write. A failure between commit and generation finalization remains covered only by the existing recovery protocol.
