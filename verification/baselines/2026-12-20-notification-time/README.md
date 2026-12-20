# Fractional notification timestamps

The fixture changes the timestamps of two saved notifications to adjacent
fractional milliseconds. It compares the complete feeds with pinned Node and
clears strictly older entries at a fractional boundary. Pinned Node then
reopens Rust's data and reads that same post-clear feed.

- `red.log` records Rust returning 500 when decoding a fractional timestamp.
- `green.log` covers the new differential and two neighboring persistence cases using a default debug binary.
- `mutant-round-time.diff` rounds the projected timestamp to whole milliseconds.
- `mutant-round-time.log` records the differential rejecting that change.
- `setup-binary-path.log` records the initial run using the wrong binary variable.

With Node 26 and a default binary, run

```sh
OMB_RUST_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='desktop notifications retain fractional|desktop selection persists|a Rust write survives SIGKILL' \
  backend/rust/tests/differential/conversation-writes.test.mjs
```
