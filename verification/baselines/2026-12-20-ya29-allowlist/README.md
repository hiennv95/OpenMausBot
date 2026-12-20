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

## Store validation coverage (cargo-mutants)

`cargo mutants` on the store functions (`load`, `covers`, `shaped`, `checked`, `save_command`, `command_saved`) left 14 mutants alive in validation code that predates this change ([before](cargo-mutants-store-before.log)): the rule id, duplicate id, bot id and per-bot count checks, a missing store, and the 200-rule and 8 MiB save limits. Four tests now cover them, each against pinned Node's `CommandAllowlistStore` rules: a store Node reads as unreadable (bad id, duplicate id, bad bot id, 201 rules for a bot, a symlink, a directory) grants nothing and is not written; a missing store takes its first rule; a bot keeps at most 200 rules; and a store may reach exactly 8 MiB but not pass it.

[After](cargo-mutants-store-after.log): 72 caught, 2 unviable, 2 missed. Both are equivalent here: `folder::read` opens with `O_NOFOLLOW` and refuses anything but a regular file, so `metadata.is_file()` is a second guard; and the `NotFound` guard differs only on another metadata error, which a test cannot produce as root. [bin-suite.log](bin-suite.log): 239 pass; the same 7 fail on the base commit, all for want of the pinned Node packages.
