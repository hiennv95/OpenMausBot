# Literal notification read IDs

The desktop fixture compares the complete pinned Node responses for an encoded
existing ID, invalid UTF-8, punctuation, a missing literal ID, and a valid ID.
It checks both feeds before and after the valid request, and pinned Node reads
Rust's persisted state after shutdown.

- `red.log` shows an encoded ID marking the notification read in Rust while Node returns 404.
- `green.log` covers the differential and two neighboring cases with a default debug binary.
- `desktop-writes.log` also checks the existing authenticated writes and switchback trace.
- `setup-build.log` records the initial compile error from using a static-message helper for a request path.
- `mutant-percent-id.diff` gives percent signs the same path grammar as literal ID characters.
- `mutant-percent-id.log` records the differential rejecting that change.

With Node 26 and a default binary, run

```sh
OMB_RUST_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='desktop notification IDs|desktop notifications retain fractional|desktop selection persists|desktop conversation writes match pinned Node' \
  backend/rust/tests/differential/conversation-writes.test.mjs
```
