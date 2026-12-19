# #9726 Phase 1 fixture audit

The audit ran on macOS with `/usr/bin/sandbox-exec`, only synthetic files and
fake tokens. It does not close #9726. No real Claude service, credentials,
keychain or user application data were used. The existing repository fake CLI
was used for version, synthetic authentication and stream-json resume.

Run from the repository root:

```sh
python3 verification/sandbox-audit.test.py
# Select Node >=24 if the default executable is older.
OMB_AUDIT_NODE=/path/to/node OMB_SANDBOX_AUDIT=1 python3 verification/sandbox-audit.py
```

The executable is an audit fixture, not a Rust dispatch integration. Without
its explicit switch it refuses to run. Every probe is spawned through a fresh
per-turn Seatbelt profile with its bot's HOME and temp. The allow-by-default
profile reports fixture file reads; the audit emits only path/verdict JSON.
It captures child output privately and never writes child stdout, stderr,
tokens, file contents or environment values into evidence. The fixture's exact
temporary root is deleted after the run; evidence paths identify the probes.

`baselines/2026-12-19-sandbox/audit.jsonl` records:

- other-bot `.env`, Bash cat, script, git history, symlink and subprocess reads;
- another bot's config/session and own-workspace read/write;
- read-once descriptor EOF and closure before spawning descendants;
- another bot receiving no grant descriptor, and an allowlisted environment;
- existing fake CLI startup, synthetic authentication and resumed prompt;
- an invalid profile preventing the engine command from running;
- 34 concurrently launched sandbox probes with distinct HOME/temp roots.

Cross-bot reads are **observed allowed**, as expected in log-only mode.
The descriptor is granted to a fixture adapter, which consumes and closes it
before spawning. This proves the adapter's lifecycle, not that an untrusted
engine which has already read a token cannot copy it to a child. After closing its descriptor the adapter launches the existing fake Claude CLI
as a child with close_fds enabled. No token is passed to that CLI, which reports
synthetic authentication without needing credentials. Business credentials must remain in a broker;
the engine must receive operation-scoped authority, not raw service tokens.

No-grant CRM is explicitly blocked pending a credential broker; the fixture
makes no CRM connection. The 34-process audit probes filesystem behavior; it
is not 34 full Claude engines, an RSS benchmark or a no-leak enforcement claim.
Rust dispatch integration is explicitly blocked; product behavior is unchanged.

`default-deny-draft.sb` is a starting policy, not a production allowlist. It
allows only engine/runtime/system reads, its own workspace/HOME/temp writes,
and process creation. All network, Mach services and other files remain denied.
Do not deploy it until measured startup requirements have been added narrowly.
The audit's broad allow profile must never be selected for user data.

Remaining real-CLI confirmations after product integration:

- CLI startup, resumed sessions, refresh, sign-in/out and cache behavior using
  per-bot HOME; no shared session/config/keychain access;
- a broker-supported auth transport whose descriptor closes before any tools
  or MCP children start; raw business tokens never enter the engine;
- MCP startup and tools under the same kernel sandbox, exact required Mach
  services, system paths, runtime files and scoped network endpoints;
- actual default-deny rejection for every audit vector and no-grant CRM;
- stop/crash cleanup, profile failure at every launch stage, new turn profiles,
  and no fallback after a sandbox rejection;
- 34 real isolated engines, cross-bot tests and published RAM/CPU measurements.

Evidence: `red.log` fails because the launcher did not exist; `green.log` has
four passing tests. `mutant-fallback.diff` adds an unsandboxed retry; the
failure test catches it (`mutant-fallback.log`). No assertion was weakened.

The initial audit is retained as `audit-first.jsonl`: its descriptor probe failed
on an OS-injected environment key and its selected Node lacked TypeScript
loading. The corrected run uses Node 26 plus explicit TypeScript stripping,
recognizes the OS-added key without logging its value, and all required runnable
probes pass. Unexpected FAIL verdicts cause exit 1; the always-success exit
mutant is caught by a fake-CLI failure test. Blocked broker/product-integration
items remain explicit, rather than being counted as successful probes.
