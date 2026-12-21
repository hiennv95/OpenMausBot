# omb-backend agent notes

The repository's `AGENTS.md` applies here too.

## JSON from outside

- Parse JSON that comes from outside the backend (request bodies, phone and pairing messages,
  harness MCP input, bot manifests, the community catalog) with `omb_backend::json_input`, never
  `serde_json::from_*` directly. serde_json's `raw_value` feature reads an object whose first key
  is `$serde_json::private::RawValue` as raw JSON; `json_input` refuses that key.
  `tests/outside_json.rs` fails when a function that reads a request body parses it with serde_json.
- A new type that deserializes outside JSON by hand refuses that key as `harness_mcp::Json` does.
- Numbers keep their exact value: serde_json is built with `float_roundtrip`
  (`tests/json_numbers.rs`).

## Fuzzing

- A new parser of outside input gets a target in `fuzz/` (see `fuzz/README.md`).
- Before merging a change to a parser that has a target, run `fuzz/smoke.sh`; it needs nightly and
  `cargo-fuzz`.
