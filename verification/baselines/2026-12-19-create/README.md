# Desktop bot creation with explicit defaults

The default Rust binary serves POST /api/bots on a writable workspace. The
tested path has a desktop owner, an explicit name/look/model (either supplied
or saved), ordinary profile settings and smart setup suggestions disabled.
Format 2 in this isolated branch uses the existing opt-in dispatch writer
mount. Creation itself starts no engine. Claude dispatch stays opt-in.

The existing profile rules are reused for names, titles, descriptions,
instructions and other ordinary fields. Input validation, applying saved
defaults and explicit overrides, the 201 bot, greeting and setup offer, live
bot/message frames, SOUL.md, newest-first disk order, restart and pinned Node
reopen are compared on formats 2 and 3. The scoped test asserts increasing
sequence numbers and compares the complete frame payloads. The separate
smart-setup fixture retains its original absolute sequence and pending-card
assertions. Startup and auxiliary frame counters are still a separate gap.

All fixtures use isolated paths and the fake Claude CLI. No service or real
credentials are used. The smart setup job is unported. Creation that would
need suggestions refuses before writing a bot, instead of leaving a silent
or permanently pending card. The refusal fixture pins 501 and unchanged
roster bytes. Unsupported preset/move requests, arbitrary tool grants,
advanced creation settings and department/defaults templates with memory,
skills or routines refuse before creation. Automatic name/look selection,
model availability/fallback, full department catalog changes, localized
greetings, paired clients, hosted policies and crash checkpoints during
creation are unverified. This is a partial bot-registry slice.

- baseline-red.log: the route returned 405 on both formats. The normalized
  complete Node controls are retained as node-baseline-format2/3.json.
- debug-first-differential.log: retained Node 22 setup failure.
- debug-node26-differential.log: the Node 26 control completed on both
  layouts. The strict comparison exposed startup sequence, pending
  suggestions and validation wording differences.
- scoped-red.log and scoped-green.log: the same scoped differential catches
  and then verifies the supported-settings error message. Both layouts pass.
- setup-refusal-red.log and setup-refusal-green.log: refuse the unported
  pending-card path before writing, with four combined debug tests passing.
- mutant-setup-refusal.diff/log: invert the suggestions guard. The fixture
  catches a persisted 201 when it requires a 501.
- mutant-settings-error.diff/log: return the profile validator’s unsupported
  field diagnostic. The pinned status/body comparison catches the wrong message.
- release-build.log and release-green.log: default feature release
  verification with jobs capped at 4.

Reproduce with Node 24+ and the default release binary:

```sh
OMB_RUST_DISPATCH_BIN=/absolute/path/to/omb-backend node verification/with-upstream.mjs node --test --test-name-pattern='bot creation (without smart setup|refuses unported smart setup)' backend/rust/tests/differential/conversation-writes.test.mjs
```

For the open full smart-setup case, set OMB_RUN_CREATION_SMART_SETUP_GAP=1
and select the test beginning with "bot creation defaults". It remains red.
