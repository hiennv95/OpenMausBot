Both desktop Bot API switch routes compare exact status and error payloads with
pinned Node for empty, malformed, whitespace-only and BOM-prefixed JSON, plus
an invalid UTF-8 byte inside a JSON string. The prior JSON validation and key
management assertions remain in place. The fixture uses generated test keys.

The old binary returns the generic switch schema hint for an empty request
instead of Node's required-field diagnostic (red.log). The fix parses an empty
body as an empty object and uses the same UTF-8 replacement when decoding
nonempty bodies. Rust's existing body-size limit remains outside this slice.

Debug compares both switch routes and passes the existing key lifecycle test
(debug-green.log). Restoring the former malformed JSON diagnostic is caught
(mutant.diff and mutant.log). The mutant compiled before the test, and the
original source was restored afterward.
