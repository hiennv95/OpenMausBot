#!/bin/sh
B=$(cd "$(dirname "$0")" && pwd)
$B/run-files.sh $B/history-full.log backend/rust/tests/differential/history.test.mjs
$B/run-files.sh $B/related.log backend/rust/tests/differential/conversation-writes.test.mjs backend/rust/tests/differential/search-reads.test.mjs backend/rust/tests/differential/snapshot-resume.test.mjs backend/rust/tests/differential/task-writes.test.mjs backend/rust/tests/differential/task-select.test.mjs backend/rust/tests/differential/bot-link.test.mjs backend/rust/tests/differential/bot-link-local.test.mjs backend/rust/tests/differential/bot-link-pair.test.mjs
$B/run-files.sh $B/readiness.log backend/rust/tests/differential/desktop-readiness.test.mjs
