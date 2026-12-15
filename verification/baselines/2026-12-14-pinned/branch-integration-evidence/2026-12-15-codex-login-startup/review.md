# Native Codex startup login review

Muse CLI identified stale signed-in status after local credentials change. The change records metadata for `auth.json` and `config.toml` and checks it again on every picker read. If a live observation loses its scope, the route omits account and authentication fields from the saved fallback. The installed CLI test removes `auth.json` and verifies the next owner and paired client reads omit authentication for that account. The mutation removes account validation and reproduces both failures.

The pinned Node process environment merges service `CODEX_HOME` with instance overrides. Rust preserves that precedence and clears unrelated environment variables before launching the CLI. A configured alternative executable, routed endpoint, managed billing, and ChatGPT plan require separate account workflows. The checked startup behavior uses the native host-selected executable.

The follow-up review confirmed removal of file-backed authentication invalidates the startup observation. New authentication state requires a fresh login probe. Changes made solely in a system keyring are outside the file check. The installed CLI recognizes the test API-key record locally. It performs no provider request in this check.
