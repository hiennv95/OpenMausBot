# Node-saved `ya29.` command rules

Base: `3e699102`. Linux x86_64, rustc 1.97.0, `CARGO_BUILD_JOBS=4`, debug test build.

Pinned Node's `redactSecretsInText` keeps a bare Google access token, so Node can save a command rule holding one. Rust masks it (#9706), and before this change it read the whole `command-allowlist.json` as damaged: every saved command asked again and Rust could save none.

Rust now keeps such a rule as Node wrote it and never lets it grant. Any other credential, including one inside a Google token or a token in a `TOKEN=` value or `Bearer` header, still makes the store damaged, as in Node. A store Node refuses for shape, control characters or another credential still grants nothing and is not overwritten.

| Log | Result |
| --- | --- |
| [red.log](red.log) | Base code: the Node-saved store grants nothing |
| [green.log](green.log) | 9 of 9 grant tests pass |
| [mutant-covers.log](mutant-covers.log) | A masked rule matching its command: caught |
| [mutant-never-masked.log](mutant-never-masked.log) | Masked flag never set: caught |
| [mutant-google-only.log](mutant-google-only.log) | Google-only check without the pass that excludes Google tokens: caught twice |
| [template-privacy-lib.log](template-privacy-lib.log) | Redaction library tests pass with `OMB_VERIFY_UPSTREAM_SOURCE` set to the extracted pinned tree |
| [node-verdicts.jsonl](node-verdicts.jsonl) | Pinned Node `server/redact.ts` run directly under Node 26.13.0; `same: true` means Node saves the command |

The Node oracle integration tests (`upstream_redaction_gaps`) could not run here: the oracle needs the pinned dependencies, and their install needs `cdn.sheetjs.com`, which this environment's network refuses.
