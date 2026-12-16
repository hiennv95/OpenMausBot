# Claude, paired phone and predecessor integration

The candidate is the working tree on `582358324725d9d7c5ed8d90b241ea91cfb52f53`. The immutable Node source is `0674580efe916bd6853dcaa52ec452f4b052f10b`. Checks used Node 26.13.0, pnpm 10.33.0, macOS arm64 and loopback workspaces. Claude used an offline scripted CLI. Credential canaries were generated for the fixture.

| Final binary | SHA-256 |
| --- | --- |
| Default release | `675071dac12f301d45fe495f6afd1ace9dcb24d56c2a4a98f7ca9e25edd341cc` |
| Contract fixture release | `f6051396afa8d56ab1086377b2f31420dea64f9c548299d1ac89a796085a0ffd` |

The published predecessor is [OpenMausBot OSS 0.1.204](https://github.com/milind-soni/OpenMausBot/releases/tag/v0.1.204). Its archive matched `21c491931bab2b7862e05c7b9fbb22056eadc925799c264ac4d7e1b6da37b0c2` and its Node server entry matched `2b3a75951e8b51ba1edf30f57d14c64b93342079099af5794966b3d7d6c3979d`. An offline rebuild from the independent pinned source also passed the format-3 fixture switchback. The earlier non-interactive install stopped at pnpm’s module-directory prompt. The rerun used `CI=true` on the disposable archive. The evidence report inventories files and dependencies for the pinned bundle and the available default Rust release.

```sh
export npm_config_offline=true
export npm_config_store_dir=/Users/hiennv/Library/pnpm/store
export OMB_PUBLISHED_NODE_ARCHIVE=/private/tmp/omb-published-openmausbot-0.1.204.tgz
node verification/with-upstream.mjs node --test verification/packaged-switchback.mjs
env -u OMB_PUBLISHED_NODE_ARCHIVE CI=true node verification/with-upstream.mjs bash -e -c '
  node --test verification/packaged-switchback.mjs
  node verification/oss-artifact-evidence.mjs backend/rust/target/release/omb-backend
'
node verification/with-upstream.mjs node --test --test-concurrency=2 \
  backend/rust/tests/differential/conversation-writes.test.mjs \
  verification/mobile-topologies.test.mjs verification/mobile-direct-baseline.test.mjs \
  verification/packaged-switchback.mjs
node verification/with-upstream.mjs cargo test --locked --offline \
  --manifest-path backend/rust/Cargo.toml --features contract-fixture \
  --bin omb-backend --test claude_invocation
```

The pre-change contract binary failed both session checks and the credential-output check. The first combined run passed 30/32. One fixture timed out starting pinned Node and another timed out seeding SQLite, each before its Claude assertions. The final run used two test files at a time after the builds stopped and passed 32/32 in 85.70 s. The Rust fixture and invocation runs passed 279 and 12 cases respectively, with one fixture subprocess ignored. The final-source Claude dispatch tests passed 8/8, and strict Clippy took 4.40 s. [Pre-change failures](integration-claude-before.log.gz) · [Initial integrated run](integration-first-run.log.gz) · [Final integrated run](integration-final.log.gz) · [Rust suites](integration-rust.log.gz) · [Final dispatch tests](integration-dispatch.log)

The default Companion case checks missing-thread, paused bot and new-turn denial responses, and verifies that the three requests leave the parsed transcript unchanged. The separate standalone comparison still found different move/link capability ads and startup config SSE. Its workspace cursor differed because the nine pinned catalog-refresh completion frames were absent. The published binary and immutable rebuild evidence cover the task write and receipt fixture. Production-entry rollback, physical mobile, full startup projection, live redaction of unknown credential shapes, and provider and performance qualifications remain open. [Published switchback](integration-published.log) · [Pinned build and artifact inventory](integration-pinned-bundle.log.gz)

## Live credential streaming and TTS follow-up

The previous envelope-only release exposed a synthetic provider key across 7-character CLI chunks. The final contract release masked the shaped key, the configured credential and the private envelope, preserved surrounding text, and replayed the same sanitized SSE frames on reconnect. The isolated Rust redaction suite passed 13/13 and the combined HTTP suite passed 34/34 in 60.30 s, including both encrypted Companion topologies, hosted-independence and the published Node 0.1.204 switchback through the contract fixture. Strict Clippy also passed. [Red HTTP regression](/private/tmp/omb-swarm.KCWbj9/claude-shapes-http-red.log) · [Rust tests](/private/tmp/omb-swarm.KCWbj9/claude-shapes-final-unit.log) · [Combined HTTP](/private/tmp/omb-swarm.KCWbj9/integrated-final-http.log) · [Binary hashes](/private/tmp/omb-swarm.KCWbj9/integrated-binaries.sha256)

The integrated owner settings tests passed 2/2 against 28 pinned Node workspaces, including 11 new TTS cases. Standalone pairing parity returned 11 pass and 4 fail, including the parent failure. Its three differences were move/link capability advertisements, cursor sequence 0 versus 9, and the nine missing startup config frames. Contextual live credentials and exact-value overlaps in settled text remain open. [Settings](/private/tmp/omb-swarm.KCWbj9/integrated-settings.log) · [Standalone parity](/private/tmp/omb-swarm.KCWbj9/integrated-standalone.log)
