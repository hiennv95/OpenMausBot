# Bot profile parity on the default backend

Route: PATCH /api/bots/:id/profile. Reuses the recoverable registry turn-record
writer for format2 inline JSON/shadow mirrors and format3 settled records. The
profile patch updates the live and stored projections, writes the SOUL.md mirror,
and appends the redacted profile history just as pinned Node does. Dispatch stays
opt-in. Tests use isolated directories, a fake CLI and fake tokens only.

The initial prototype and missing-route red logs are preserved in
../2026-12-19-profile/. The two erroneous array borrows in that prototype were
removed so it compiles; its duplicated mascot catalog is one shared constant.
The expanded differential exposed exact body errors: generic receivednull for
arrays/booleans/numbers/strings, and the wrong malformedJSON message. Those errors
are fixed after validation-red-2.log; validation-green.log passes both layouts.

Run with Node26 and a default release binary:

```sh
OMB_RUST_DISPATCH_BIN=/absolute/path/to/default/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='bot profile edits, validation' \
  backend/rust/tests/differential/conversation-writes.test.mjs
```

The fixture covers every profile field; successful stored-avatar selection and
clearing; UTF8 soul hash and drift; wrong types, numeric bounds, unknown keys,
nonobject and malformed JSON; forbidden owner and missingbot; bot frames and
snapshots; disk records and SOUL.md; redacted profile history and restore
eligibility; Rust restart and Node reopen on layouts2 and3.

wrong-json-type.diff/log: arrays misreported as null are caught.
wrong-soul-hash.diff/log: a behavior-changing hash is caught by wire equality.
history-without-redaction.diff/log: bypassing history redaction is caught by the
explicit absence-of-fake-secret assertion. restore-marker-red/green.log and
restore-marker-mutant.diff/log pin Node's exact numeric redaction marker; literal
redaction words remain restorable while actual redacted content is ineligible.
All mutants build successfully; source is restored after each run.

Two Node-control fixture failures are retained and identified: layouts-debug.log
incorrectly compared wire avatarUrl:null with omitted disk avatarUrl. Restart now
compares exactly to the previous live profile, while the original disk comparison
remains. validation-red.log used a ya29-shaped fake that pinned profilehistory
never redacts; the replacement is the exact fake sk-ant-api03 pattern in pinned
profile-versions.test.ts. The no-secret and canRestore assertions are retained.

release-build.log uses jobs4. release-green.log is the final default-release
format2/3 differential. clippy-final.log denies all warnings on all default targets.
Companion profile calls, NEL/BOM history whitespace and Unicode truncation at a
surrogate boundary are not claimed verified. No other creation/settings route is added by this change.
