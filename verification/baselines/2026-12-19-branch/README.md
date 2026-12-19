# Conversation version selection on the default binary

Base cacc4650. Route: POST /api/bots/:id/active-branch. The existing handler and
publisher move from TaskWrites to ConversationWrites, reusing History selection.
Other fixture-only write routes stay behind their feature. Dispatch stays opt-in.
Only isolated fixture directories, fake CLI, and fake owner tokens are used.

Run with Node26 and CARGO_BUILD_JOBS=4:

```sh
OMB_RUST_BRANCH_BIN=/absolute/path/to/default/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='choosing a conversation version on format' \
  backend/rust/tests/differential/task-writes.test.mjs
```

red.log: original default binary has no route (empty404; existing JSON assertion
fails). The initial debug-green logs are insufficient evidence: the fake runner
can be stopped before preparation fails. Default-release busy refusal stayed red
because preparation loaded the entire 50,000-message sibling branch and exhausted
the unchanged 1MiB transcript budget before filtering the selected ancestry.
preparation-diagnostic.log records the temporary fixture-only diagnostic; the
diagnostic source was restored and is absent from the final change.
launch-required-red.log strengthens the differential by requiring an actual fake
stream-json launch before checking the busy409 response; it catches that failure.

ancestry-red.log: focused default-build unit fails with the same budget error.
ancestry-green.log: SQL selects active ancestry before loading message JSON;
implicit parent links still replay correctly. Converting the oversized siblings
into the selected ancestry still refuses under the original1MiB budget.
ancestry-mutant.diff/log: restoring whole-thread loading is caught by that unit.
mutant.diff/log: clearing the publisher rewind flag is caught by the differential.

The inline format2 seed uses schema2, json layout, inline task records and no
generation marker, as Node does. Earlier invalid fixture attempts and startup
failure diagnostics are retained. No application assertion was weakened or removed.
The final differential requires fake engine startup and covers validation/auth,
50,000-descendant selection, failed-write atomicity, rewound snapshot/SSE state,
Rust restart, Node reopen/continuation, busy refusal, Stop, and selection after Stop.
The pre-existing1MiB selected-ancestry replay budget remains explicit and unchanged.

ancestry-release-build.log: default optimized build passes (jobs4).
ancestry-release-green.log: both formats2/3 pass all assertions with actual fake
stream-json launch (2tests,0fail). ancestry-clippy.log: all-targets default clippy
passes with warnings denied.
