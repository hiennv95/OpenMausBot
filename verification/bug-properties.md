# Fixed defects and the properties that hold them fixed

Scope: defects fixed in `backend/rust` since pinned Node `0674580efe916bd6853dcaa52ec452f4b052f10b`,
taken from the branch history and from the reproduced defects in [`tasks/todo.md`](../tasks/todo.md).
The history squashes many fixes into slice commits, so a commit is the one that introduced the
guarding code. "Kill" means the defect was put back into the source, the property failed, and the
source was restored.

[`bug-properties/run.sh`](bug-properties/run.sh) re-runs everything and writes the raw logs beside
it; [`summary.log`](bug-properties/summary.log) holds one line per command with its exit status.
[`bug-properties/kill.py`](bug-properties/kill.py) holds every injected defect by name, and
`bug-properties/kills/<name>.log` the failing run for each. The live reply matcher and saved reply
scrubber are compiled only with `contract-fixture`.

## Findings on the code as it was

Each was found by a new property on unmodified code and is fixed here.

| # | Defect | Minimal counterexample | Effect | Fix |
|---|---|---|---|---|
| 1 | One alternation for every provider shape let a GitLab token's dotted tail consume the next key's prefix | `glpat-aaaaaaaaaaaaaaaaaaaa.LLM\|123456\|bbbbbbbbbbbbbbbb` | the Meta key `\|123456\|bbbb…` stayed in redacted text | one pass per shape in Node's order |
| 2 | Past the 160-byte candidate cap the live matcher jumped to the end of a confirmed match | `glpat-` + 125 × `g` + `.LLM\|000000000\|aaa0a00aaaaA0aAa` | the key was published in live deltas, without any chunking | scan on from the next byte |
| 3 | Held credentials were replaced one at a time | two held values sharing one character | up to the whole second secret stayed in the saved reply and in permission card text | mask the union of all matches |
| 4 | A `Cookie` field with a byte outside ASCII was skipped whole | `é;omb=omb` | with repeated fields an earlier session won where Node uses the last | split header bytes |
| 5 | `_keys=` was written back with its `s`; pinned Node drops it | `Aapi_keyS=0` | output differed from Node, no leak | match Node |

Findings 6 and 7 are defects of this branch's own `ya29` port. My first property missed 7 because
it discarded every input pinned Node changed, and the leak probes look for 12 bytes:

| # | Defect | Counterexample | Effect | Fix |
|---|---|---|---|---|
| 6 | Another shape could take the `ya29` lead or sit inside the token, saved and live | `glpat-abcdefghijklmnopqrstuvwx.ya29./…` | part of the Google token stayed | where a shape touches a token, one mask takes both and the value in front; a live run holding `ya29.` also takes `+ = /` |
| 7 | Found in review of this branch: the `ya29` pass ran before the passes that mask a whole value | `token=abc.ya29.…`, `Bearer abcd.ya29.…`, `https://user:pw.ya29.…@host` | the 3–7 bytes (any length) in front of the token stayed, where pinned Node masks the whole value | the pass runs last |
| 8 | The last two #9950 shapes in Rust | `Authorization: Basic abc.ya29.…`, `https://user:pw.ya29.a/b@host`, `token=pre-sk-proj-….suffix` | the prefix or suffix of the value stayed beside a mask | a last pass (`mask_values_whole`) replaces a Bearer, Basic, `key=value`, flag or URL-password value that holds a mask with one mask of the summed length |

## Upstream issues and later commits

Searched `milind-soni/OpenMausBot` (read only) on 2026-12-16 for redaction, secret leaks, cookies,
logout and session expiry, WAL checkpoints, transcript 503s, per-person events, held secrets, live
replies, hook JSON order and `ya29`, plus commits after the pinned revision to the ported files.

| Upstream | State here | Test |
|---|---|---|
| [40ce3988](https://github.com/milind-soni/OpenMausBot/commit/40ce3988) masks Google `ya29.` tokens, after the pin | was missing in Rust; **ported (deviation from pinned Node)** | `a_google_access_token_is_masked_where_pinned_node_keeps_it`, `…_inside_a_value_takes_its_prefix_with_it`, `…_holding_another_key_is_masked_whole`, `…_behind_another_key_is_masked`, `…_split_across_deltas_is_never_published` |
| Same commit, pattern order | upstream lists `ya29` among the provider passes, after GitLab, so by reading it findings 6 and 7 apply there too; not run against upstream `main` | — |
| [#9950](https://github.com/milind-soni/OpenMausBot/issues/9950) (open): nested credentials leave fragments, and a second pass can mask more | **closed in Rust, deviation from pinned Node** (`value-whole-mask`). Upstream PR 9985 (open) takes another design and leaves the Basic and slashed-password shapes | the `GAPS` rows of `a_secret_pinned_node_leaves_in_fragments_is_masked_whole`, `a_prefix_in_a_basic_value_or_a_slashed_password_goes_with_its_token`, and the differential `rust == values_whole(node)` |
| [#9949](https://github.com/milind-soni/OpenMausBot/issues/9949) (open): CJK live text stalls | frontend `src/`, not ported | — |
| [#9168](https://github.com/milind-soni/OpenMausBot/commit/4e5840d0) trace titles, [#8718](https://github.com/milind-soni/OpenMausBot/commit/6a5d8a13) per-bot vault masks | features not ported to Rust | — |

Rust now masks what #9950 describes. Pinned Node still leaves the fragments, so each `Gap` row
asserts Node's known value exactly (`token=pre-sk-proj-abc123def456ghij789.suffix` →
`token=pre-«redacted 27 chars».suffix`) and Rust's exact output (`token=«redacted 38 chars»`). The
differential asserts `rust == values_whole(node)`, a copy of the production pass applied to Node's
output, so Rust may differ from Node only where a value holds a mask, and by that one rewrite.

## Normalised, narrowed or left open

No test or assertion that existed before this branch was changed, weakened, skipped or deleted. Of
this branch's own tests, review replaced three that required Rust to keep Node's leaking output, and
removed the `prop_assume!` that hid finding 7.

The first recorded kill of `logout-ends-installation` was wrong: the fixture installations were not
valid `mbx_` ids, so reopening failed before the property saw the defect. The ids are valid now, and
`kill.py` requires a clean run first and then a failure of the named test's own assertion.

- **Cookie comparison** treats an empty value and a non-ASCII value as absent on both sides; neither
  can be a token.
- **JSON comparison** generates distinct keys that are not array indices, and only `i32` numbers, so
  JavaScript's key reordering, duplicate keys and float formatting are not covered.
- **Leak detection** looks for any 12 consecutive bytes of a secret (the last 12 for dot-joined
  keys), so a shorter fragment would pass. Held secrets are 40–64 ASCII letters and digits.
- **The redaction differential** builds its inputs from the fragment list in
  `secret_properties.rs`; it does not generate `ya29`, the one deliberate difference.
- **The differential's expected value reuses the production rule** (`values_whole` mirrors
  `mask_values_whole`), so it proves Rust equals Node plus that one rewrite, not that the rewrite is
  right; `GAPS` and `no_key_survives_…` pin it with fixed strings and a leak probe.
- **An idempotence property was dropped** after it failed on Node's own behaviour; the case is a
  `GAPS` row.
- **Generated `ya29` tokens** have `=` only at the end. A `key=` inside a token reads as an
  assignment to the contextual passes, which then split it.
- **WAL property** covers the registry; `messages.db` keeps its one example test.
- **Random seeds** differ per run and failures are not persisted.

## Test runs that did not pass

Not re-run on the `value-whole-mask` commit (the full suite was paused): the `*.log` files in
`bug-properties/` other than `write-route-probe.log` are from `fb1622f2`. Run on this commit:
`secret_properties` and `upstream_redaction_gaps` (11 passed; the Node differential took 552 s at
load 55), and under `OMB_VITEST_WORKERS=2` the format-3 snapshot and allowlisted-write differential
tests (pass). The `url-password-whole-mask-removed` kill and the changed `bearer-whole-mask-removed`
kill have not been run.

- `differential`: 105 of 107. `the default backend matches Node's snapshot of a settled format-3
  workspace without writing it` and `the default backend accepts only its allowlisted write routes`
  fail the same way on a binary built from `e85d99c3`, before this work
  (`differential-desktop-readiness-base.log`).
- `fmt`: `src/workspace/claude_dispatch/prepare.rs` and `src/workspace_lease.rs` were already
  unformatted at `e85d99c3` and are left so.
- Seen once, not reproduced: `workspace_settings_fields_match_the_pinned_owner_endpoint` failed with
  `voice status openai/marin: live` (Rust `configured: true`, Node `false`) during a
  `contract-fixture` run of an intermediate tree. It passed in the next full run and six more runs
  of its file. The cause is unknown, and that run's log was overwritten.

## Defects with a property

| Commit | Defect | Existing example test | Property | New test | Kill |
|---|---|---|---|---|---|
| `f2369af9` | A shaped key split across CLI chunks reached live deltas | `provider_keys_and_jwts_are_redacted_across_every_split` | No 12-byte run of any key appears, for any keys and chunking | `a_shaped_key_split_across_deltas_is_never_published` | provider matcher bypassed |
| new (finding 2) | Key behind a long GitLab token published | `oversized_gitlab_key_with_a_dot_at_the_cap_stays_masked` | Same, at any distance behind the token | `a_key_at_any_distance_behind_a_gitlab_token_is_never_published` | original `reply.rs` |
| `f2369af9` | Held credential split or overlapping in live deltas | `fragments_and_overlaps_do_not_reach_live_replies` | Neither of two overlapping held values appears | `a_held_credential_split_across_deltas_is_never_published` | no retained prefix |
| `f2369af9` | Private goal envelope in live deltas | `live_replies_skip_split_envelopes_and_keep_surrounding_text` | Envelope content never appears; text before it survives | `a_private_goal_envelope_split_across_deltas_is_never_published` | envelope scrub bypassed |
| `f2369af9` | Output depended on where chunks were cut | `ambiguous_suffix_is_released_on_mismatch_…` | Chunked output equals whole-text output | `chunking_never_changes_what_is_published` | no retained prefix |
| new (finding 3) | Overlapping held values in saved text | `finished_replies_hide_private_envelopes_and_credentials` | No part of either value survives | `a_saved_reply_shows_no_part_of_overlapping_held_credentials` | sequential `replace` |
| `812df7de`, `05ffab3c` | Redaction missed a shape or diverged from Node | `removes_secrets_outside_the_publication_patterns`, `upstream_publication_vectors_are_idempotent` | Equal to pinned `redactSecretsInText` on generated transcripts | `redaction_matches_pinned_node_on_arbitrary_transcripts` | original `credentials.rs`; `_keys=` |
| `05ffab3c` | A provider key survived in context | same | A key on its own line never survives | `a_provider_key_never_survives_redaction` | provider passes removed |
| new (finding 1) | Keys in a dotted run | none | No key in a dot-joined run survives | `no_key_survives_inside_a_dotted_run_of_keys` | original `credentials.rs` |
| `cb13860a`, `f45069ae` | An expired session in a second `Cookie` field was ignored | desktop differential | Same value as pinned `parseCookies` for any repeated fields | `the_session_cookie_matches_pinned_node_across_repeated_fields` | first field only; finding 4 |
| `959c6c84` | Logout could end every session of an installation | `logout_preserves_other_sessions_and_open_codes_for_the_same_installation` | After any logouts only those sessions are dead, also after reopen | `logout_ends_exactly_one_session_and_expiry_ends_each` | installation-wide revoke |
| `b8c96177` | Expired session authenticated (guard mutant) | `expired_sessions_do_not_authenticate` | No session authenticates past expiry | same | expiry guard removed |
| `04fa169b`, `828a4e1e` | A frame for one person reached or woke another stream | `person_frames_reach_only_the_named_person`, `parked_streams_wake_only_for_frames_they_may_see` | Replayed and live frames seen are exactly the visible ones, in order | `a_stream_yields_exactly_the_frames_its_person_may_see` | delivery filter removed |
| `cd4ec408` | Hook JSON keys were reordered | `hook_forwards_current_token_and_exits_with_open_stdin` | Bytes equal Node's `JSON.stringify(JSON.parse(x))` | `forwarded_json_keeps_the_bytes_pinned_node_would_write` | keys sorted |
| `c73396b8`, `a71aaf43` | A registry read checkpointed the WAL | `detached_registry_matches_the_node_reader_without_writing`, `closing_history_preserves_the_database_and_pending_wal` | Any split between checkpointed and WAL rows reads fully and leaves both files byte for byte | `a_registry_read_sees_wal_rows_without_checkpointing_them` | `NO_CKPT_ON_CLOSE` removed |
| `cd4ec408` | Concurrent transcript reads got 503 | read queue unit test, desktop burst | Exactly `min(requests, running + waiting)` are served | `concurrent_reads_wait_their_turn_and_only_the_overflow_is_refused` | fail-fast acquire |

Test files: `backend/rust/tests/{secret,wire,wal}_properties.rs`,
`backend/rust/tests/upstream_redaction_gaps.rs` and
`backend/rust/src/{standalone_sessions,workspace,workspace/history,workspace/claude_dispatch/reply}/properties.rs`.
The pinned Node oracle is `backend/rust/tests/fixtures/property-oracle.mjs`.

## Defects without a new property

Listed by what would have to be generated. None of these was re-killed in this pass.

| Commit | Defect | Existing test | Property that would generalise it |
|---|---|---|---|
| `f2369af9`, `503c7be5` | Reply delivered before a matching session init; wrong session cursor | runner subprocess tests in `claude_turn.rs` | for any frame order, no delta before a matching init |
| `05ffab3c` | Stop blocked behind a stalled delta observer; premature process reap | runner tests | Stop completes for any stall point |
| `f2369af9` | Failed Stop settlement or retry lost state; obsolete receipt after Node switchback | HTTP differential | model of fault points against the stored digest |
| `7597b3fe`, `7bab5ee2` | Re-pairing not atomic across rename and directory sync failure | `pairing_again_rolls_back_until_the_session_store_is_published` | any fault sequence leaves old or new, never both |
| `959c6c84`, `b8c96177` | `cookie: true` typed code lost its cookie; authority fingerprint, revocation wake-up, inbox origin, spend visibility, nested help, duplicate-owner transcript mutants | standalone differential and unit tests | per-audience projection never holds a field outside its scope |
| `7bab5ee2` | T3 compat mutation without write authority; forged Companion header; config lease | 13 compat tests | every mutating route × every bad credential leaves bytes unchanged |
| `605edde5`, `2192ca77` | Presence write failure suppressed retry; language-less ping skipped the throttle | presence tests | model of writes and faults against the two files |
| `a1c09e79`, `487db597` | A phone read a sibling's push activity; quota threshold at 30 s | settings tests | each device sees only its own rows; threshold boundary |
| `331c3ef5`, `69a44d6d` | Arbitrary HTTP Live endpoint accepted | `settings_status` differential | accepted URL set equals pinned Node's |
| `a19b5972`, `b3d573b0`, `07934e50` | Short credential hint; computer name counted in UTF-16 units | `settings_credentials`, `settings_status` | equal to pinned Node over arbitrary strings |
| `812df7de` | Overlapping credential skipped in the header summary; VPS field disclosed | `settings_status` | covered in part by the redaction differential |
| `558d5686`, `43f95108`, `b036226c` | Stale Codex catalog after the executable changed; default discovery and environment scrub | `codex_catalog`, `codex_login` | any replacement or retarget changes the stamp |
| `05ffab3c`, `cd4ec408` | Lease post-link check, reaper liveness, workspace symlink and journal refusal | `workspace_lease.rs`, TLA+ model | arbitrary record bytes are refused unchanged |
| `05ffab3c` | Hook followed a symlinked token file; banner staging symlink written through | `claude_hook.rs`, banner test | any link chain is refused and its target unchanged |
| `05ffab3c` | Read route owner check removed (mutant) | `mutation-reads.mjs` | every read route × every bad credential |
| `cd4ec408` | Missing `activity`/`busy` on format-3 reads; object key order on projections | projection corpus | corpus generation against pinned Node |
| `69fbb102`…`e4da7b3c` | Missing fallback model catalogs | paired differential | not generalisable: fixed data |

## Open items the properties do not cover

`tasks/todo.md` still lists contextual credential syntax in live text (for example `password=…`
without a known shape). The live matcher knows only held values and provider shapes.
