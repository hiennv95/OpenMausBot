# Bearer redaction keeps the whole token

Issue: `milind-soni/OpenMausBot#9950`. The Bearer pass ran after the provider-prefix pass. A prefixed key inside a Bearer token was masked first, which left the text before and after it visible: `Bearer pre.sk-proj-…post` became `Bearer pre.«redacted 26 chars».post`.

Fix: the Bearer pass now runs first, so the whole token is masked in one piece. Output is `Bearer «redacted 35 chars»`.

Node pinned `0674580efe916bd6853dcaa52ec452f4b052f10b` has the same defect (probe run with `node --experimental-strip-types` against `shared/redact.ts`, both `Bearer` and `Authorization: Bearer` forms). Rust therefore deliberately differs from Node here. Node is not changed, because the upstream repository is not to be modified.

Regression cases: two new entries in `removes_secrets_outside_the_publication_patterns` (`backend/rust/src/template_privacy/credentials.rs`). Before the fix the test failed with `left: "Bearer pre.«redacted 26 chars».post"`.

Results on the worktree (`rust/bearer-redaction`, based on `rust/ask-approval`):

| Check | Result |
| --- | --- |
| `cargo test --lib template_privacy` (with `OMB_VERIFY_UPSTREAM_SOURCE`) | 5 passed |
| `cargo clippy --all-targets -- -D warnings`, default, `--no-default-features`, `contract-fixture`, `all-features` | clean |
| `cargo test --locked`, default | 3 runs after one unexplained failure: all passed (`default-run-*.log`) |
| `cargo test --locked --features contract-fixture` | 452 passed, 0 failed |

Unexplained: one default-build run reported one failed test whose name was not captured. Five later reruns passed. Two workspace tests failed in this worktree at first. They spawn Node fixtures and failed on the base commit too, because the worktree had no `node_modules`. Linking the checkout's `node_modules` fixed both.
