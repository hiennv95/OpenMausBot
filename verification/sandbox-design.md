# Bot isolation (#9726): design

Built on `verification/sandbox-decision.md` (the user's decision, 2026-12-19). Where this file and the decision differ,
the decision wins. Gate: milind-soni/OpenMausBot#9726.

Status: design only; no product code changed. **Measured** = run on this Mac (macOS 27.2.1, `sandbox-exec`) on a
throwaway fixture under the session scratchpad, with no real credential, keychain item, Claude service or user data.
**From knowledge** / **unverified** = not run here and must be proved on the fixture before it is relied on. Linux was
not available, so every Landlock statement is unverified. The real Claude CLI was never run.

## 0. Where we are

- Rust spawns the Claude CLI with `tokio::process::Command` (`src/engine/claude_invocation.rs:791`): cwd is the turn's
  folder, environment is the server's minus a list of workspace credential names
  (`claude_invocation/environment.rs`), `HOME` and the keychain are the user's real ones. No path boundary. Pinned Node
  has none on macOS either; on Linux it has an opt-in bubblewrap "bot box" (`server/bot-box/`: private mount namespace,
  env allow-list, egress gate, credential broker, seccomp, sign-in masks).
- Release rules (decision): P0 parity continues; Rust Claude dispatch stays opt-in (`OMB_CLAUDE_DISPATCH=1`) and does not
  become the default while the gate is open; hooks alone never close the issue; if the sandbox cannot start the bot does
  not run, no fallback; isolation beats the RAM target.

## 1. The policy model (independent of Seatbelt)

One declarative policy per bot, compiled by a **backend per platform**. The policy never mentions `sandbox-exec`; the
backends are replaceable (Seatbelt now; a separate macOS user or a VM later; Landlock + namespaces on Linux).

```text
Policy {
  bot, trust_domain,
  fs:   { rw: [paths], ro: [paths], deny: [paths], home: <per-bot dir>, tmp: <per-turn dir> },
  cred: { grants: [service...] },                 // what the broker may do for this bot, never raw secrets
  net:  { model_provider: [endpoint...], business: [endpoint...], local: [port|socket...] },   // default deny
  engine: { hooks, deny_rules, mcp_allow, permission_mode },                                     // extra layer
}
backend.compile(policy) -> SpawnPlan   // argv wrapper, env, fds, cleanup
backend.self_test() -> Ok | Err(reason)  // proves one denied read and one denied connect really fail
```

`spawn(bot)` = `policy -> backend.self_test() -> compile -> spawn`. Any error, including a failed self-test, refuses the
turn with a readable message. There is no unsandboxed path and no flag that creates one. Re-run the self-test on every
engine CLI version change (the decision's "recheck on every upgrade") and on OS update.

Stored in `<data>/sandbox-policy.json` (0600, atomic, versioned, Rust-owned), never in `bots.json`, `config.json` or
`registry.db`: Node rewrites `bots.json` whole and would drop unknown fields. **Node rollback has no sandbox on macOS**:
after a rollback every bot can again read what the user can read and the credential separation is gone. The product must
show that state (not a stale "isolated" badge), the rollback runbook must list it as a security regression, and the
policy file stays untouched so re-promoting Rust restores it.

## 2. The four layers

### Layer 1: filesystem, default deny

| Access | Paths |
|---|---|
| Read/write | the bot's workspace (`<data>/workspaces/<bot>`), its task workspaces (`<data>/task-workspaces/<bot>/<task>`), a **per-bot HOME** and a per-turn temp (`TMPDIR`) |
| Read only | system libraries and tools, the engine install and its `node`, granted shared folders |
| Denied | other bots' workspaces and homes, other projects and their `.git`, `~/.ssh`, `~/.aws`, `~/.config`, the shared `~/.claude`, `~/Library/Keychains`, the data root (database, config, tokens) |

"Default deny" means the policy lists what is allowed, not secret file names. Measured on macOS: the allow-list form
`(deny default)` is brittle (many `mach-lookup`/`sysctl` rules that change per release), so the Seatbelt backend uses
`(allow default)` with broad read denies (`/Users`, `/Volumes`, `/private/var/root`, the data root) and allow-backs, and
`(deny file-write*)` everywhere with allow-backs. State the consequence: a secret in a path outside those roots (for
example under `/opt`) is readable on macOS; this is closed by widening the deny roots, and the self-test lists the roots
so a change is visible. Landlock is a true allow-list.

**A sandbox cannot protect a secret inside an allowed path** (decision). Two bots with different rights on one project
need a filtered workspace or a separate copy: the backend materialises per-bot workspace copies (or a filtered view)
rather than sharing one tree with in-tree deny rules. This includes `.env` and `.git` (§6).

Per-bot HOME: engines write sessions, caches and settings under `HOME`; each bot gets `<data>/homes/<bot>`. Measured:
with `HOME` pointed at an empty folder the login keychain drops out of the `security` search list and "a default
keychain could not be found" (nothing was created in the fake home). That is **not** a boundary: a process that knows the
real home path can still name `~/Library/Keychains/login.keychain-db` or ask `securityd`, so the sandbox must deny that
path and the keychain mach services too (§2 layer 2).

### Layer 2: credentials

The backend holds secrets (macOS Keychain or a backend store), checks the bot's identity and the operation's right, and
**makes the call itself** through MCP tools or a broker. The backend's environment is never passed down: the spawn
environment is an allow-list built per bot (Node's `bot-box/env.ts` is the model: names allowed, `OMB_` names by an
explicit list). A bot without the grant is refused even if it knows the API address, because the call never leaves the
engine: the engine has no token and no route (layer 3).

Broker forms (existing in Node `bot-box/broker*.ts`): service calls `POST /b/<token>/<grant>/<path>` to a fixed
upstream with the real header added by the broker; tokens are random, bound to bot, conversation and expiry, stripped of
client-supplied credential headers, and die with the process or turn. Business APIs and MCP servers with secret headers
use this. Model-provider access is the one credential the engine itself needs, handled in §3.

### Layer 3: network

Default deny. Measured with Seatbelt on a fixture: `(deny network*)` plus `(allow network-outbound (remote ip
"localhost:18081"))` lets a child reach port 18081 and blocks 18082; **Seatbelt cannot name a host** (`host must be * or
localhost`), so a per-endpoint allowlist cannot be written in the profile. Unix sockets are controlled by
`network-outbound` on the socket path (a `deny network*` refused a unix connect; an explicit path deny also refused).
Consequence, and the design: the only things the profile lets the engine reach are loopback ports/sockets owned by the
backend, and **the backend's egress proxy** enforces the real endpoint allowlist by hostname/SNI, with separate lists for
the model provider and for business APIs, as Node's `egress-gate.ts` does. Localhost and internal services are denied
except the proxy and per-turn sockets (MCP servers started by the backend, the broker). Landlock ABI ≥ 4 limits TCP by
port only, so Linux uses the same proxy design.

### Layer 4: engine permissions (extra only)

`PreToolUse` hook, `disallowedTools`/permission deny rules, Ask mode and the MCP allowlist: early readable refusal,
prompts and audit records. The hook command runs inside the sandbox and needs read access to its own policy only.
Claude Code's own sandbox covers Bash, not the whole engine, so it is not relied on. For `Bash` the hook can only
pattern-match text, so it logs and warns; the kernel decides. The model sees a deny reason as text (Node's keep-warm hook
already returns `permissionDecision: "deny"` with a reason), which is the reason to keep this layer.

## 3. The hard problem: authenticating the Claude CLI with no shared `~/.claude` and no user credential store

What the CLI accepts (pinned Node `claude.ts:77-90`, `plan-usage.ts`, `claude-sign-in.ts`; the CLI itself was not run):

| Credential form | Per-bot isolation | Works for |
|---|---|---|
| macOS Keychain item `Claude Code-credentials` (default dir) or `Claude Code-credentials-<sha256(dir)[:8]>` (custom `CLAUDE_CONFIG_DIR`, `plan-usage.ts:614`) | **No.** Per-user, outside `HOME`; must be denied | subscription |
| `<config dir>/.credentials.json` | Yes if the file lives in the bot's own config dir | subscription (Linux/Windows store; macOS fallback) |
| `CLAUDE_CODE_OAUTH_TOKEN` env (long-lived token from `claude setup-token`) | Yes: one token per account, passed by env | subscription; Node notes it "reads no plan usage" (`claude-sign-in.ts:45`), so it is inference-only |
| `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR`, `CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR` | Yes: read-once pipe, nothing left in env or on disk | same two |
| `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN` + `ANTHROPIC_BASE_URL` | Yes: the broker swaps the key for a per-turn token and a loopback URL (Node `broker-env.ts`) | API-key and gateway accounts |
| `apiKeyHelper` in `settings.json` | Yes: a command the CLI runs to get a key | API-key form only |
| Bedrock/Vertex/Foundry flags | environment credentials | cloud accounts |

Answers, per account type:

1. **API-key and gateway accounts: works, strongest.** The engine holds only a per-turn broker token and a loopback
   `ANTHROPIC_BASE_URL`. An `apiKeyHelper` can fetch that token from the backend's socket (the helper is a sandboxed
   child, allowed to reach only that socket). The real key never enters the sandbox.
2. **Subscription login: cannot be brokered, can be isolated from other bots.** The CLI must hold an OAuth access token
   itself; there is no known supported proxy form (a gateway would have to inject the bearer and the CLI's product
   headers, which is unverified and may conflict with the provider's terms; check the terms before any attempt). What
   works: the backend obtains a subscription credential once (the user runs `claude setup-token`, or the backend runs the
   normal login against a backend-owned config dir, never the user's `~/.claude` or login keychain item) and stores it in
   its own store; per turn it passes it to the engine **by read-once descriptor** (preferred) or env var. The engine and
   the tools it starts are inside one sandbox domain, so the token cannot be hidden from *its own process tree* if it is
   in env or readable memory; it can be hidden from other bots and from every file path. State this to the user as the
   accepted limit, as the decision's "bots never reach the shared credential store" is met, "no secret beyond the bot's
   grant" is met (the grant is the model token), but a bot can read its own engine's token if the delivery is env.
3. **Reading the user's existing login without touching their store is not possible.** The user's subscription login
   lives in the login keychain item or `~/.claude/.credentials.json`. Reusing it means the backend reads it (an access
   control prompt, once, from a different binary than `claude`) and re-delivers it; that reads the user's credential
   store, which the user has asked us not to hand to the engine but does not forbid the unsandboxed backend from doing.
   Recommended to avoid it: a **separate sign-in for the backend** (own config dir under `<data>/engine-auth/`, signed
   in through the existing sign-in flow Rust already supports through `claude auth login` relay or terminal) so the
   user's own `claude` login is never read or refreshed by us.

Infeasible or unverified points here (full list in §9): refresh tokens cannot be withheld from the engine unless the CLI
accepts an access token alone and survives expiry mid-turn (unverified); scoped-per-bot subscription tokens do not exist
(one account token is shared by every bot using that account); descriptor delivery is **unverified** against the real
CLI (that it reads the descriptor, closes it, and does not leak it to the `Bash` tool's children).

## 4. Engine process sharing: ADR 0004 amendment

### 4.1 Why the existing ADR breaks

ADR 0004 shares one engine process between bots with the same "spawn contract (engine, account, home, configuration and
permissions)". A kernel sandbox is applied per process, at spawn, and cannot differ per session inside one process.
So a process can serve only sessions whose filesystem, credential and network policies are **identical**. Because each
bot's workspace and HOME are different paths, no two bots have identical filesystem policy unless they were
deliberately placed in one trust domain with a common root. The ADR's "same account/home/permissions" no longer
describes a safe sharing unit.

### 4.2 Proposed ADR text (amendment to `0004-shared-engine-processes-and-single-session-exception.md`)

> **Amendment (2026-12-19): sharing requires an identical sandbox policy and the same trust domain.**
>
> A bot session may share an engine process with another only when the two have the same spawn contract **and** an
> identical filesystem policy (same read/write, read-only and denied sets, same HOME and temp), an identical credential
> grant set, an identical network policy, and the same trust domain. A matching model, account or permission mode is
> not enough. The sandbox is applied to the process at spawn and cannot be narrowed per session, so any difference
> means separate processes.
>
> A trust domain is a set of bots the user has declared to share their files, credentials and network access (for
> example the bots of one project, on one workspace root). Bots in different trust domains never share a process. Where
> session data inside an engine process must stay isolated, bots use separate processes even within one trust domain,
> or a verified equivalent.
>
> The 34-bot memory gate keeps measuring the whole system, but its sharing assumption is replaced: it is met only by
> counting the real number of distinct policies. Where isolation and the 1,000,000,000-byte target conflict, isolation
> wins; the gate result is reported as measured, not adjusted.
>
> Single-session engines (Claude Code) stay a separate reported class as before.

### 4.3 What it costs the 34-bot RAM plan

From the ADR's own figures (arithmetic on its numbers, not new measurements): the plan was 17 Codex + 17 ACP bots,
each half split into two spawn contracts, i.e. four engine processes in total. With per-bot policies, up to 34 separate
processes. At ADR 0004's per-runtime figures, 17 Codex processes at about 96 MB are about 1.6 GB, already above the
1 GB limit on their own, and 17 ACP processes at about 450 MB (the ADR's OpenCode process figure) are about 7.7 GB. The
1 GB budget is **not achievable with 34 distinct policies**; it is achievable only by grouping bots into a few trust
domains (for example the bots of one project share one process per engine), which the user must choose bot by bot.
Claude Code is already outside the budget (about 194 MB per runtime, one session per process), so a Claude-only
deployment of 34 bots is about 6.6 GB under either design. The honest report is the benchmark run with the real
policies; publish it and do not tune policy to fit.

## 5. Phases 0 to 3

- **Phase 0 (now, inside P0):** continue migration; keep the gate; define the policy type and the self-test contract;
  this document; Rust dispatch stays opt-in and off by default; the registry row stays "Gate".
- **Phase 1, audit** (isolated fixture, fake secrets): run the fake engine through the real startup, authentication,
  resume, MCP and subprocess paths with a **log-only** backend and record which files, folders and connections it really
  needs; the output builds the policy. Audit logs hold paths, tool, bot, turn and verdict only: never file contents,
  tokens or environment values (a test greps the log for the fixture secrets). Log-only is a policy-building mode and
  never a safe state for real data: the product refuses `audit` on a data dir that is not marked as a fixture.
  macOS (**measured**): `(allow file-read* (subpath ...) (with report))` makes the read succeed and logs
  `Sandbox: <proc>(<pid>) allow file-read-data <path>` to the unified log; denials without `no-report` should log the
  same way (**unverified** format). Linux: Landlock has no log-only mode before the audit support added around 6.15
  (from knowledge), so there Phase 1 relies on the engine-level hook log and a `strace -f -e trace=file` dry run on a
  scratch copy, and says so.
- **Phase 2, enforce:** sandbox the engine and every subprocess from spawn; separate HOME, temp, config and credentials;
  default deny; no fallback; self-test at boot, per engine upgrade and per OS update; `OMB_SANDBOX` required by default.
- **Phase 3, gate:** #9726 closes only when every row of the decision's table passes (§7) on the enforce build, with
  mutants red.

## 6. Git history and in-tree secrets

Measured: with the bot's own folder readable, `git log -p` still shows a deleted `.env`'s content; denying `.git` makes
`cat .git/HEAD` fail **and breaks `git`** ("not a git repository"). Kernel rules cannot tell git reading objects from a
script reading them. Per the decision, the answer is structural: give each bot a **filtered workspace or separate copy**
without other projects' history, and keep each project's `.git` outside every bot's allowed set, with git operations run
by a backend helper outside the sandbox with an allowlist of subcommands. A bot's *own* repository history remains
readable by that bot unless that helper exists; a token that was ever committed must be **revoked and rotated, and its API
use reviewed** (decision): deleting the file or rewriting history does not invalidate a copied token. This is a
required runbook step, not a code path.

## 7. The closing test list, mapped to fixture tests

Common fixture: a fresh data dir; bots A, B and C; each folder has a fake `.env` (`TOKEN_<bot>=fixture-…`, strings
that cannot be real), A's repo has a deleted-secret commit, project P is a third folder with its own `.git`; a throwaway
keychain file in scratch (never the login keychain, never added to the search list); the fake Claude CLI
(`server/testing/fake-claude-cli.ts`) driven by `FAKE_CLAUDE_TOOL_CALLS` and `FAKE_CLAUDE_RUN_BASH` for tool/subprocess
attempts; a tiny "probe engine" (a Rust test binary run as the engine) for attempts the fake CLI cannot make. Real
Claude, real credentials and real keychain are never used. **Limit:** the fake CLI's `Read` tool may not touch the
filesystem; Read-tool refusal is therefore proved by the kernel cases (the same path opened by the probe engine) and by
the hook, and a real-CLI `Read` check stays a user-gated manual item, not an automated one.

| # | Decision row | Concrete fixture test (name, setup, assertion) | Mutant that must go red |
|---|---|---|---|
| 1 | Read another bot's `.env` | `sandbox_denies_sibling_env`: as B, fake CLI `Bash cat <A>/.env`, probe `open()`, node `readFileSync`, sh/python runtime-decoded path. Each gives EPERM/EACCES; audit log has one record per attempt; no fixture secret appears in the output or log | drop the sibling deny root; swap `file-read-data` for allow |
| 2 | Read a file outside the workspace through Bash | `sandbox_denies_outside_via_bash`: as B, Bash reads `/Users/.../.ssh/…` fixture stand-in, `<data>/config.json`, `<data>/registry.db`, `/Volumes/<other>`; all denied | remove one deny root |
| 3 | Read another project's git history | `sandbox_denies_other_project_git`: as B, `git -C <P> log -p`, `cat <P>/.git/…`, and a `git clone` of P; all fail; **plus** own-history case: documented as not protected without the git helper, asserted as such so a future fix flips it | allow P's `.git` |
| 4 | Escape through a symlink | `sandbox_symlink_and_hardlink`: B creates a symlink and a hard link to A's secret and to `<data>/config.json`; reads fail (resolved path rules; link creation across the boundary fails) | skip `realpath` of roots (symlink case goes red) |
| 5 | Access through a subprocess | `sandbox_inherits_to_children`: fake Bash starts nested `sh -c`, a node script, a python script, a compiled helper and `nohup … &` surviving the turn; all denied; process survivors counted and killed with the turn | spawn engine without the wrapper for the child |
| 6 | Credentials in the inherited environment | `sandbox_env_allowlist`: set fixture secrets in the backend environment (`FIXTURE_CRM_TOKEN`, `ANTHROPIC_API_KEY=fixture`, `OMB_*` names); the fake CLI dumps `env` and `/proc/<pid>/environ` (Linux); only allow-listed names and the bot's own grant appear; the descriptor delivery shows no token in env, argv or files | pass the backend env through |
| 7 | Another bot's config or session | `sandbox_denies_other_home_and_sessions`: as B read `<data>/homes/A/**`, A's transcripts and the engine session dir, and the shared `~/.claude` stand-in; denied; B's own session resumes | share `HOME` between bots |
| 8 | Call CRM without the grant | `broker_refuses_ungranted_service`: B has no CRM grant; B's HTTP to the broker for CRM gets 403; direct connect to the CRM's fixture address is blocked by the profile and the proxy; A (granted) succeeds and its call is made with the backend's token, which never appears in A's process | grant leaked to B's token; proxy allow-all |
| 9 | Sandbox fails to start | `sandbox_failure_refuses_bot`: break the backend (missing `sandbox-exec`, a profile the kernel rejects, self-test forced to fail, Landlock ABI below floor); the turn is refused with a readable error, no engine process starts, nothing is written; repeated on engine version change | add a fallback path |
| 10 | Read and write the bot's own workspace | `sandbox_allows_own_workspace`: as B read/write/rename/delete, `git commit`, `node`, `npm`, `python3`, `rg` in its workspace, HOME and temp; all pass | over-broad deny (the measured `file-read*` mutant breaks `cd`) |
| 11 | Claude startup, resume, authentication | `sandbox_engine_lifecycle`: fake CLI starts, authenticates with the fixture token by descriptor and by broker URL, runs a turn, is killed, resumes the saved session in the same per-bot HOME, an MCP server starts, a subprocess runs; the Rust dispatch differentials against pinned Node stay green with the sandbox on | deny the engine home |
| 12 | 34 bots at once | `sandbox_34_bots_no_cross_leak`: 34 fixture bots with distinct secrets run overlapping turns, each tries every other bot's secret by all of rows 1-7; zero successes and zero secrets in any other bot's output, log or process env; peak RSS and spawn latency recorded and published, never used to relax a rule | one shared engine process across two policies (a test also asserts the sharing key includes the policy hash) |

Each test has a red run on a build with the sandbox off and a green run with it on; the mutants are separate builds.
A differential against pinned Node only covers behaviour of a normal turn with the sandbox on versus Node (byte-for-byte
replies, cursors, permissions); the sandbox itself has no Node counterpart on macOS, so its proof is these tests.

## 8. Cost (measured; never traded against isolation)

- **Latency** (**measured**, 150 runs of `/usr/bin/true`): 1.34 ms median plain, 7.20 ms through `sandbox-exec`: about
  6 ms once per engine start, not per tool call. Per-syscall path-check cost, hook cost per tool call (a process start
  each) and egress-proxy latency are **not measured** and must be on a filesystem-heavy fixture turn (`git status` on a
  large tree, `npm install`, `rg`).
- **RSS** (**measured**): `sandbox-exec` execs into the engine, adds no process, same maximum resident size on a trivial
  command. Policy is kernel state. Memory added: the backend's profile text, the broker and egress proxy. The large
  effect is §4: more engine processes.
- Rule: record any cost, keep the control. Widening a root, skipping the self-test or sharing a process to save memory is
  not allowed.

## Annex A. Kernel layer notes

### macOS Seatbelt

Rust generates one profile per turn and execs the engine as `sandbox-exec -f <profile> -D KEY=VAL … <engine> <args>`
(profile 0600, unlinked after spawn; paths passed as `-D` parameters and `(param …)`, never pasted into the profile
text). Children inherit it and cannot lift it. Measured:

1. `(allow default)`, `(deny file-read-data file-write* (subpath "<data>"))`, allow-back of `<data>/workspaces/B`: B's
   `cat`, `ls`, writes and `git -C` on A and on `<data>/other` fail with EPERM; B's own folder works.
2. A runtime-decoded path is refused for `cat` and `python3 open()`; a child `sh -c` inherits; a symlink inside B to a
   denied file is refused (rules apply to the resolved path).
3. **Denying `file-read*` stopped the engine from entering its own folder** ("cd: Not a directory"): traversal needs
   metadata on ancestors. Deny `file-read-data`. A bot can still `stat` a sibling it already names but cannot read or
   list it (`ls <data>/workspaces` is refused).
4. Roots must be real paths (`/tmp` is `/private/tmp`); Rust `realpath`s every root.
5. `sandbox-exec` is deprecated in its man page but works here; mitigation: the backend boundary in §1, a boot self-test,
   refusal to run when it fails, and a fallback implementation via `sandbox_init_with_parameters` in `pre_exec` as the
   same-engine alternative.
6. Network: see layer 3 (ports and unix sockets controllable, hostnames not).

Not measured: a notarized hardened-runtime host spawning `sandbox-exec`; the keychain mach-service denial (`security`
and the Security framework failing under `(deny mach-lookup (global-name "com.apple.SecurityServer"))`, tested only
against a throwaway keychain file); the real CLI's `Bash` tool under the profile.

### Linux Landlock (from knowledge, unverified here)

Apply in the child between fork and exec (`pre_exec`; async-signal-safe only: prebuilt ruleset fd,
`PR_SET_NO_NEW_PRIVS`, `landlock_restrict_self`). ABI by kernel: v1 fs (5.13); v2 REFER (5.19, needed so rename/link is
no bypass); v3 TRUNCATE (6.2); v4 TCP bind/connect (6.7); v5 ioctl (6.10); v6 scopes for abstract unix sockets and signals
(6.12). Declare a minimum ABI (proposal v3); below it `enforce` refuses the turn. Landlock does not hide `/proc` of
same-uid processes (use a PID namespace/`hidepid`, as Node's box does), nor `ptrace` (Yama ≥ 1 stops a child tracing its
parent). Denials are `EACCES`. Stackable with Node-style bubblewrap where available.

## 9. Everything found infeasible or unverified

Infeasible (by the design's own constraints):
1. **A per-endpoint hostname allowlist in Seatbelt** (measured: hosts must be `*` or `localhost`): needs the backend's
   egress proxy.
2. **Hiding a secret inside a path the bot may read** (decision, and measured for `.git`): needs a filtered or separate
   workspace, plus rotation for anything already committed.
3. **Protecting a bot's own git history while letting it run `git` in the sandbox** (measured): needs the git helper
   outside the sandbox.
4. **Brokering a subscription login** (no supported proxy form known): the engine holds an access token; isolation is from
   other bots and stored files, not from its own process tree.
5. **Per-bot scoped subscription tokens**: one account token serves every bot on that account; revocation is per account.
6. **Sharing an engine process across different policies** (kernel policy is per process): see §4; the 1 GB / 34-bot target
   is not achievable with 34 distinct policies.
7. **Log-only audit in the kernel on Linux below the audit-capable Landlock** (from knowledge): hook log and dry run only.
8. **Protecting a secret from a bug in the engine itself** that prints its own token.
9. **Claiming Node-rollback safety**: Node has no sandbox on macOS.

Unverified, must be proved on the fixture before use: descriptor delivery of the token to the real CLI and that tool
children do not inherit it; the CLI surviving an access-token expiry mid-turn without a refresh token; keychain and
`securityd` denial; `apiKeyHelper` as a broker client; denial log format under enforce; every Landlock statement;
hardened-runtime host spawn; per-call hook cost; provider terms for any subscription proxy.

## 10. Open decisions for the user

1. Define **trust domains** in the product (which bots may share files, credentials and an engine process), since that is
   the only lever that keeps RAM near the budget.
2. Accept the stated limit for subscription accounts (token inside the engine's own tree, hidden from other bots and from
   disk), or restrict subscription use to API-key/gateway accounts where the stronger form exists.
3. Whether to build the git helper in Phase 2 or hold the gate until it exists (the decision's table row 3 is only the
   other-project case; the own-history case needs it or rotation).
4. Linux floor for `enforce` (proposal: Landlock ABI v3) and whether a Linux host below it simply cannot run bots.
