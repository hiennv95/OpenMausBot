# B4 Markdown: bot-linked files, previews, fences after blocks, a link corpus (2026-12-25)

Branch `rust/team2-b4-markdown`, from `c5f99aca0` of `codex/rust-backend-replay-baseline`.
Code commit `b0bd79b4f`; merged with `49a1fc51d` of `codex/rust-backend-replay-baseline` in `845c24e7b`. The merge
touched no file of this item except `src/lib.rs` (module lines on both sides); on the merge, `cargo check --all-targets
--all-features` is clean, `cargo test --lib markdown_links` passes 11 and `cargo test --bin omb-backend history::`
passes 50. The other results below ran on `b0bd79b4f`.
Pinned Node: `7e949472` (`verification/upstream.lock`). Only temporary data folders, made-up Markdown and the fake
Claude CLI were used. Claude dispatch stays opt-in.

`run.sh <log> [name pattern] [test files...]` runs the differential tests against `backend/rust/target/release`.

## New crates

The owner allowed `markdown` (markdown-rs) pinned to `=1.0.0`. `cargo update -w` added exactly two packages to
`backend/rust/Cargo.lock`:

| Crate | Version | License | Why |
|---|---|---|---|
| `markdown` | 1.0.0 | MIT | CommonMark parser to mdast, in place of Node's `mdast-util-from-markdown` |
| `unicode-id` | 0.3.7 | MIT OR Apache-2.0 | required dependency of `markdown` |

`cargo deny check bans licenses sources` (after `cargo fetch --locked`): bans ok, licenses ok, sources ok.

## What was missing against pinned Node, and what happened to it

| # | Item | Before | Now |
|---|---|---|---|
| 1 | Link targets of a bot message (`renderedMarkdownTargets`: links, images, used definitions, Windows drive destinations, plain paths) | none | `omb_backend::markdown_links::rendered_targets`, markdown-rs plus a port of `windowsPathDestinations` and `linkPlainPaths` |
| 2 | A bot message grants only files it links (`messageReferencesFile`) | 501 | Ported; identity compared as Node does (`referencedPathIdentity`) |
| 3 | Roots of a linked file: the bot's working folder, `workspaces/<bot>`, attachments, and those of the routine run's conversation | 501 | Ported (`message_file/linked.rs`) |
| 4 | Room message: author from `from.botId`, 403 when it has none | 501 | Ported |
| 5 | Delivered copy when the linked file is gone or outside | 501 | Ported |
| 6 | Owner's open of a linked file outside the workspace (`canOpenOutside`, `allowOutsideWorkspace`, refused data folders) | 501 | Ported |
| 7 | `?preview=1&ref=` of a linked image (`messageImageTargetAt`, UTF-16 offsets, 25 MiB, inline headers) | 501 | Ported |
| 8 | Folder listing, folder entries and media links of a linked file | 501 | Ported, sharing the attachment paths |
| 9 | Standalone tags in a user message (`messageAttachmentName`) | heuristic, could refuse a tag Node grants | Read from the mdast like Node |
| 10 | Export: unfinished fence after a block quote, a list or an HTML block | 501 | Ported (`closeUnfinishedCodeFence` on the mdast) |
| 11 | Limits so large or deeply nested text cannot hold the server | none | `affordable`: 64 KiB per text, sum of squared sizes of runs of non-blank lines at most 2^28 (one 16 KiB run), at most 256 container characters before a line's text and 8192 container markers in all; parse on a 64 MiB stack, iterative walk and drop, plain-path step budget |

## Tests

- `markdown-links.test.mjs`: hand cases, cases broken on purpose (deep nesting, unclosed brackets, huge references,
  long paths) and 1500 seeded random documents through pinned Node's parser and `examples/markdown_links`. Any target
  Rust finds and Node does not fails the test; so does any difference in images, standalone tags or fences.
- `history.test.mjs`: bot links on formats 3 and 2 for the owner, an admin phone and a chat phone; the contained-fence
  export now compared with Node.
- Unit tests in `src/markdown_links/tests.rs`, `message_file/reference.rs`, `message_file/linked.rs`.
- Fuzz target `fuzz/fuzz_targets/markdown_links.rs`: link targets with plain paths contain those without, an image
  found by offset is a link target, a closed fence only appends.

## Parse time of markdown-rs 1.0.0 (release build, this machine)

The first limit, 256 KiB alone, was not enough: the unit test of the deepest input ran for minutes. Measured with
`examples/markdown_links`:

| Input | Time |
|---|---|
| 8 000 / 16 000 / 32 000 `>` on one line | 0.87 s / 3.7 s / 26 s |
| 250 KB of `*a* x ` in one paragraph | 17 s |
| 250 KB of `**b** x ` in one paragraph | 8.7 s |
| 250 KB of `> a` / `b` lazy lines | 5.4 s |
| 250 KB of plain lines with inline marks, no blank line | 1.6 s |
| 250 KB of the same split into paragraphs of 64 marks | 0.14 s |
| 999 `>` per line, 60 lines | 0.44 s |
| `- ` nested 32 deep per line, 64 KB in short paragraphs (30 000 list items) | 0.70 s |
| Within the limits: 8192 list markers nested 127 deep | 0.12 s |
| Within the limits: one 16 KB run of lazy quote lines, emphasis or lazy list lines, plus twelve 1 KB runs | 0.08 s |
| Within the limits: 64 KB loose list with links | 0.06 s |

Time grows with the square of one run of non-blank lines and with every container a line opens, hence the limits
above; within them the worst measured case is 0.12 s. The first run of a freshly built binary is slower and was not
counted.

## Results

Run plan set by the owner on 2026-12-25: one pass per item before the push (fmt check, Clippy with all features,
`test-without-node.sh --features data`, a default `cargo check`, a release build and the differential tests of the
routes touched); the other Clippy configurations, the default `test-without-node.sh`, large random corpora and fuzz
wait for the final full pass. Comparisons with Node about permissions, file paths, data written to disk and secrets
are never skipped.

| Check | Result | Log |
|---|---|---|
| `cargo fmt --check` | clean | `fmt.log` |
| Clippy `--all-targets --all-features -D warnings` | clean | `clippy-all-features.log` |
| `cargo check` (default features) | clean | `check-default.log` |
| Release build, binaries and examples | built | `release-build.log` |
| `./test-without-node.sh` (default) | exit 0 | `without-node.log` |
| `./test-without-node.sh --features data` | exit 0 | `without-node-data.log` |
| `node --test verification/standalone-dependencies.test.mjs` | 7 passed | `standalone-dependencies.log` |
| `node --test verification/upstream.test.mjs` | 12 passed, 1 skipped (pinned MCP stdio, runs only under `with-upstream.mjs`, unrelated) | `upstream.log` |
| `cargo test --lib markdown_links` | 11 passed | |
| `cargo test --bin omb-backend history::` | 50 passed | |
| `markdown-links.test.mjs` (hand, broken and 1500 random documents) | 2 passed | `markdown-links.log` |
| `history.test.mjs`, whole file | every test passed except bot links, which a fixture fault failed (below) | `history.log` |
| `history.test.mjs`, bot links on formats 3 and 2, rerun after the fixes | 2 passed | `history-bot-links.log` |
| Clippy default, `data`, `contract-fixture` | not run; final full pass | |
| Larger random corpora, fuzz | not run; final full pass (fuzz needs nightly, see Gaps) | |

The two `test-without-node.sh` runs and the whole `history.test.mjs` ran before the last two fixes below; those fixes
touch only plain-path reading and the corpus example, and the tests they affect were rerun (unit tests, the corpus and
the bot-link comparison).

What the comparisons found and what changed:

1. **Permission bug, fixed.** A text node opening with a character escape (`\/tmp/a/b.md` at the start of a document)
   gave Rust the link `/tmp/a/b.md`; Node does not link it. markdown-rs starts such a text node after the backslash,
   mdast-util-from-markdown at it, and Node's lookbehind reads the backslash. Rust now starts the node where Node does
   (`plain_paths::node_start`, pinned by `an_escape_opening_a_text_node_stays_in_front_of_a_plain_path`).
2. The delivered-copy case failed because the test's 300 KB message made the whole conversation exceed the existing
   256 KiB row limit of Rust's history reader; the message is now 100 KB, still over the Markdown limit.
3. Node's readline ends a line at U+2028 and U+2029; the corpus example escapes them.
4. Pinned Node itself overflows its stack in `markdown-plain-paths.ts` on the deepest broken cases; the comparison
   counts that as Node granting nothing and fails if Rust finds any link there.
5. Rust links no plain path longer than 4096 characters (deviation registry); the comparison accepts only those as
   missing.

## Gaps

1. `fuzz/smoke.sh` needs nightly and cargo-fuzz, which this machine lacks, and the owner decided (2026-12-25) not to
   install them here; the target is written, not run.
   `fuzz/Cargo.lock` gains `markdown` and `unicode-id` on the first fuzz build.
2. The deliberate deviations (text over 256 KiB, the plain-path budget, drive destinations markdown-rs's decoded URL
   cannot be matched to, Companion not owner-or-admin) are in `verification/deviation-registry.md`.
3. Switching the conversation mid-turn and replies into a widget stay with their own items.
