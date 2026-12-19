# Bot filesystem and credential isolation: design

Gate: milind-soni/OpenMausBot#9726 (a bot reads another project's `.env`, then recovers a token from its own git
history). Decision (user): kernel sandbox per permission domain, credentials separated from the engine, hooks as an
extra layer, audit on a fixture first, enforce before any user deployment, and no isolation traded for RAM.

This is a design. No product code changed. Everything marked **measured** was run on this Mac (macOS 27.2.1,
`/usr/bin/sandbox-exec`) against a throwaway fixture under the session scratchpad, with no real credential, keychain
item or user data. Everything marked **from knowledge** or **unverified** has not been run here and must be proved on
the fixture before it is relied on. Linux was not available, so every Landlock statement is unverified.

## 0. What exists today

- **Rust** spawns the Claude CLI with `tokio::process::Command` (`src/engine/claude_invocation.rs:791`), cwd = the
  turn's folder, environment = the server's environment minus a list of workspace credential names
  (`claude_invocation/environment.rs`). `HOME` and the keychain are the user's real ones. There is no path boundary.
- **Pinned Node** has none on macOS either. On Linux it has an opt-in bubblewrap "bot box" (`server/bot-box/`, on by
  default only on a Cloud home, `OMB_BOT_BOX=required` to refuse unboxed spawns): private mount namespace, empty
  stand-in for the data folder with only the turn's folders put back, private `/proc`, loopback-only network with an
  egress gate, an env allow-list, seccomp, sign-in masks for other engines' logins, and a credential broker that
  replaces `ANTHROPIC_API_KEY` with a per-process token and a base URL pointing at the broker. That is the model to
  match in behaviour, but it needs bubblewrap and user namespaces, so it does not cover macOS, and Landlock is the
  unprivileged Linux alternative the issue proposes.
- The issue's own prototype names the limits: files only (no network), and a secret committed into the bot's own repo
  cannot be hidden by a folder rule. §2.4 deals with the second one.

## 1. Permission domains

Data layout (Rust and Node agree): `<data>/workspaces/<bot>/` (the bot folder), `<data>/task-workspaces/<bot>/<task>/`
(task workspaces), plus per-turn scratch.

| Domain | Rule | Contents |
|---|---|---|
| **Write** (read+write) | this turn's bot folder; this turn's task workspaces; one per-turn temp dir (`TMPDIR` points at it); the engine's own per-turn state (below) | what the bot owns |
| **Read only** | engine install and its `node`; system libraries and tools (`/usr`, `/bin`, `/System`, `/Library` subset, `/opt/homebrew` and `/usr/local` read-only, toolchain caches such as `~/.cargo`, `~/.npm` read-only unless a bot is given write); folders the bot was explicitly given (`shared` list in policy) | what the engine and tools need to run |
| **Never** | every other bot folder and task workspace; the data root itself (config, `registry.db`, `messages.db`, `bots.json`, tokens); other projects (`/Volumes/*`, `~/projects`, anything not listed); the user's dotfiles and credentials (`~/.ssh`, `~/.aws`, `~/.config`, `~/.gnupg`, `~/.netrc`, `~/.docker`, `~/Library/Keychains`, browser profiles, `~/.claude*` except the one engine home below) | secrets and other people's work |

The engine's own state is the awkward domain. Claude Code writes `~/.claude` (sessions, transcripts, settings) and
`~/.claude.json`. Rust should give each turn `CLAUDE_CONFIG_DIR`-free access to exactly that, not to the whole home. Keep
the engine home in the **Write** set but narrowed to those two paths; never `$HOME` as a whole.

Policy shape (per bot, with a global default; stored per §6):

```json
{ "mode": "off|audit|enforce", "write": ["<bot>", "<task>..."], "read": ["<shared>"], "deny": ["<extra>"],
  "gitInternals": "hidden|readable", "network": "open" }
```

Read policy is a **deny-list on broad roots with explicit allow-backs**, not `(deny default)` on macOS: a full
default-deny profile needs dozens of mach-lookup and sysctl allowances that change between macOS releases, and a missed
one breaks the engine. Write policy is a true allow-list (deny writes everywhere, allow the Write set). Consequence,
stated plainly: a secret stored somewhere not covered by a deny root (an unusual path under `/opt`, a world-readable
file in `/etc`) is readable. Deny roots must therefore be wide: `/Users`, `/Volumes`, `/private/var/root`, the data
root, then allow the specific folders back. On Linux Landlock is an allow-list by construction, so this caveat is macOS
only.

## 2. The kernel layer

### 2.1 macOS Seatbelt

Rust generates one profile per turn and execs the engine as `sandbox-exec -f <profile> -D KEY=VAL ... <engine>
<args>`. The wrapper exec-replaces itself, so the engine, its Node workers, `Bash` tool shells and every script and
`git` they start inherit the profile; children cannot lift it. Facts, **measured**:

1. A profile of `(allow default)` plus `(deny file-read-data file-write* (subpath "<data>") (with no-report))` plus
   `(allow file-read-data file-write* (subpath "<data>/workspaces/B"))` makes bot B's turn: read and write in B, get
   `Operation not permitted` (EPERM) for `cat`, `ls`, writes and `git -C` on A's folder and on `<data>/other`.
2. A path decoded at runtime (`base64 -d`) is refused for `cat` and for `python3 open()` alike, and a child
   `sh -c` inherits the denial. A symlink inside B pointing at a denied file is refused (rules apply to the resolved
   path).
3. **The first draft failed to start**: denying `file-read*` (which includes metadata) made even `cd <B>` fail with
   "Not a directory", because traversal needs metadata on the ancestors. Deny `file-read-data`, not `file-read*`.
   Consequence: a bot can still `stat` a sibling it already knows the name of (it learns it exists) but cannot read
   it or list its parent directory (`ls <data>/workspaces` is refused).
4. Paths in a profile must be real paths (`/tmp` is `/private/tmp`; the log shows resolved paths). Rust must
   `realpath` every root, and pass them through `-D` parameters and `(param "...")`, never by string-pasting into the
   profile text (a path with a quote would rewrite the policy).
5. `sandbox-exec` is marked deprecated in its man page but ships and works on this release. The risk is Apple
   removing it; the fallback is calling `sandbox_init_with_parameters` from a `pre_exec` hook (same engine, private
   header). Track this as an upgrade risk, add a boot self-test that proves a denied read really fails, and refuse to
   start in `enforce` when the self-test fails.
6. Profile file: 0600, per-turn, unlinked after spawn. Seatbelt copies it at exec.
7. Children also need `process-exec`, `mach-lookup` and network, which `(allow default)` keeps. Network is not
   restricted by this design (§2.5).

Not measured, needs the fixture: Electron/Tauri host spawning `sandbox-exec` from a notarized hardened-runtime app;
engines that Node starts with `posix_spawn` attributes; whether the Claude CLI's `Bash` tool breaks under the profile
(it must run `git`, `node`, `npm`, `python3`, `rg`, `curl`; run the fake CLI's Bash path and then a real-shaped
workload from the verification fixture before any claim).

### 2.2 Linux Landlock

Rust applies a ruleset in the child between `fork` and `exec` (`Command::pre_exec`, async-signal-safe only: prebuilt
ruleset fd, `prctl(PR_SET_NO_NEW_PRIVS)`, `landlock_restrict_self`, no allocation). Inheritance is by the kernel: all
descendants keep the domain and can only add restrictions. **From knowledge, unverified here:**

- ABI by kernel: v1 filesystem (5.13); v2 `REFER` (5.19, needed so rename/link across rules is not a bypass); v3
  `TRUNCATE` (6.2); v4 TCP bind/connect (6.7); v5 device ioctl (6.10); v6 scope for abstract unix sockets and signals
  (6.12). Policy must declare a minimum ABI (proposal: v3) and use best-effort for higher ones; below the minimum the
  boot check reports `unsupported`, and `enforce` refuses to start a turn instead of running unconfined (same posture as
  Node's `OMB_BOT_BOX=required`).
- Landlock is an allow-list: handle `READ_FILE|READ_DIR|WRITE_FILE|MAKE_*|REMOVE_*|EXECUTE|TRUNCATE|REFER`, grant
  Read-only and Write sets from §1. `EXECUTE` must be granted for the toolchain roots.
- Denials return `EACCES`. Hard links: Landlock `REFER` blocks linking a file in from outside the domain.
- What Landlock does not do: hide processes (`/proc/<pid>/environ` of same-uid processes stays readable unless
  `hidepid` or a PID namespace is used; Node's bwrap box uses a private `/proc`), restrict `ptrace` (Yama
  `ptrace_scope` ≥ 1 already stops a child tracing its parent), or restrict network below v4.
- Rust crate: the `landlock` crate (or raw syscalls) is a dependency to add; no change to the engine.
- If a host cannot do user namespaces, Landlock is still available; if a host has both, Node's bwrap box and Landlock
  can be stacked.

### 2.3 Bash and scripts

The kernel layer is the only layer a script cannot argue with: the tests in §7 run `cat`, a decoded path, a Python
`open()`, `node -e fs.readFileSync` and a compiled binary, and all are denied by the same rule, because the rule is on
the resolved path at the syscall, not on the command text. Hooks (§4) only see the model's own tool call, never what a
script does after launch.

### 2.4 Git history

The issue's step 3 ("recovers the token from git history of its own repository") is reproduced **measured**: with
the bot's own folder readable, `git log -p` in it still shows a deleted file's content. The kernel cannot tell "git
reading its objects" from "a script reading its objects". The options, in order of preference:

1. **Hide git internals from the engine tree** (`.git` and bare repos under the bot's folders: deny `file-read-data`
   on `^<folder>/\.git(/|$)`). **Measured**: this works (`cat .git/HEAD` refused) **and breaks `git`** inside the
   sandbox ("not a git repository"). So the engine's `git` calls must go through a helper that runs outside the
   sandbox (an MCP tool or a Rust-side command executed by the parent, with its own allow-list of subcommands). This is
   the correct fix but a real feature, and it changes what bots can do with git. Needs a product decision.
2. **Move the git dir out of the bot tree** (`GIT_DIR`/`--separate-git-dir` under the Rust-owned area) and deny it to
   the engine tree; same helper requirement as 1.
3. **Accept it**: `gitInternals: "readable"`. State in the UI that a secret ever committed to a bot's own repo is
   readable by that bot and must be rotated; add a pre-commit secret scan. This is what the issue itself concludes.

Recommended: default `readable` with a visible warning in v1 of enforcement, `hidden` plus the git helper as the next
step, because (1) is not shippable without the helper and the user's rule is "do not trade isolation", so the
warning must say plainly that history is *not* protected in v1.

### 2.5 Network

Out of scope for the file boundary, stated so it is not mistaken for covered: with the network open, a bot that holds a
valid token for an API can still use it. Seatbelt can restrict outbound network by host; Landlock ABI ≥ 4 by TCP port
only. Node's Linux box routes everything through an egress gate; do not claim parity here.

## 3. Credential separation

### 3.1 How the Claude CLI finds its credentials

From the pinned Node code (`server/plan-usage.ts`, `server/drivers/claude.ts`, `claude-sign-in.ts`) and general
knowledge of the CLI; **not verified against a real CLI** (never run here):

| Source | Where | Notes |
|---|---|---|
| macOS Keychain | generic password, service `Claude Code-credentials` (default config dir). With a custom `CLAUDE_CONFIG_DIR` the service becomes `Claude Code-credentials-<first 8 hex of sha256(resolved dir)>` (`plan-usage.ts:614`) | JSON `{"claudeAiOauth": {accessToken, refreshToken, expiresAt, ...}}`; `security -w` may print it as hex on macOS 26+ (`:604`) |
| File | `<config dir>/.credentials.json` (default `~/.claude`) | same JSON; the file path is the fallback and the Linux/Windows store |
| Environment | `CLAUDE_CODE_OAUTH_TOKEN` (long-lived token from `claude setup-token`), `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR`, `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR`, plus Bedrock/Vertex/Foundry flags (`claude.ts:77-90` lists exactly these) | the `_FILE_DESCRIPTOR` variants exist, so the CLI can take a credential from an inherited descriptor instead of the environment |
| Settings | `apiKeyHelper` command and `env` block in `settings.json` (`claude.ts:159-176`) | a helper is a command the CLI runs; it executes inside whatever sandbox the CLI has |
| Account facts | `claude auth status --json`, SDK `initialize` answer (Rust already reads the first) | no secret in either |

Today Rust inherits the server's environment, strips `ANTHROPIC_API_KEY` and workspace credential names, and leaves
the keychain and `~/.claude/.credentials.json` reachable by the engine and every child it starts. So any bot can run
`security find-generic-password -s "Claude Code-credentials" -w` (the macOS ACL may prompt the user once; **unverified**
whether "Always Allow" was already granted to `security`) or `cat ~/.claude/.credentials.json`, and can read every other
secret in the home. That is the same class of leak as #9726 and the same fix covers it.

### 3.2 Target design: the engine process gets one credential for one turn, children get none

1. **Deny, in the sandbox profile, every path to a stored credential** for the whole engine tree: `~/.claude/.credentials.json`
   and the whole home (§1), `~/Library/Keychains`, and on macOS `mach-lookup` of `com.apple.SecurityServer` /
   `com.apple.securityd` (**unverified**: confirm on the fixture that `security`, the Security framework and a
   Node `keytar`-style call all fail under it, using a throwaway keychain created in a scratch dir and *never* the user's
   login keychain; do not run `security find-generic-password` against any real item).
2. **The Rust parent (unsandboxed) reads the credential** and hands the engine only what the turn needs, by the least
   readable channel the CLI supports:
   - preferred: a **read-once pipe** passed as `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR` (or the API-key variant):
     the CLI reads it at startup; after that nothing is left in the environment, `/proc/<pid>/environ` or on disk, and a
     child that inherited the descriptor reads EOF. Unverified: that the CLI closes it, that its children do not inherit
     it open (set close-on-exec in everything the parent controls; the CLI's own `Bash` tool spawn is not ours), and that
     the CLI accepts the access token without a refresh token.
   - fallback: environment variable. Then any child's `printenv` shows it; the Claude Code environment-scrub option for
     subprocesses (a CLI setting that removes credentials from tool subprocess env, **from knowledge, version-dependent,
     unverified**) is the only mitigation. If neither holds, say so in the UI: with an env token the sandbox protects
     other files but not that one token.
3. **Refresh stays in the parent.** The parent owns the refresh token, refreshes the access token before each turn (or
   when a turn nears expiry) and never passes the refresh token to the engine. A turn longer than the access token's
   life needs an in-turn refresh path: unverified how the CLI reacts to a rejected token with no refresh token; the
   fallback is to end the turn cleanly and let the next turn start with a fresh token.
4. **API-key and gateway accounts use the broker Node already has.** Replace the key by a per-turn token and point
   `ANTHROPIC_BASE_URL` at a Rust-owned loopback listener that adds the real key and forwards to a fixed upstream, as
   `bot-box/broker-env.ts` does (`omb_t0_` tokens bound to bot, conversation and expiry, header stripping, fixed upstream).
   The engine and its children never see the key. A child can still *use* the broker token during the turn (it can call
   the model, nothing more); binding the listener to the engine's pid via peer credentials narrows that and is optional.
5. **Per-turn grants for narrow files** (an MCP server's headers, a git token) go through the same broker, not by
   mounting the secret.

### 3.3 What is impossible, and why

- **The engine process itself must hold something that authenticates to Anthropic.** A subscription login has no
  proxy form that is known to work: the CLI authenticates with an OAuth bearer and product-specific headers, and a
  gateway that injects them is unverified and may not be permitted by the provider's terms. So for a subscription
  account the engine process holds an access token in memory; the design only ensures its *children and other bots*
  cannot read it. A bug in the engine itself that prints its own token is not prevented.
- **A process cannot be sandboxed against its own children selectively with a path rule.** Seatbelt and Landlock apply
  one domain to the tree; the engine and the `Bash` tool it launches share it. Whatever the engine reads from the
  filesystem at runtime, its children can read. That is why the credential must come from a descriptor the CLI drains
  or from a broker, not from a file the profile allows.
- **Seatbelt cannot protect a secret it does not know about** under a deny-list read policy (§1), and Landlock cannot
  hide same-uid process memory or `/proc` without a PID namespace or Yama.
- **Network use of a valid token** is not stopped by a file boundary (§2.5).
- **Nothing here protects the user's real keychain from the engine unless the keychain mach services are denied**;
  until the fixture proves that denial, the doc must not claim keychain separation.

## 4. Hooks and deny rules as the extra layer

The CLI supports `PreToolUse` hooks in a `--settings` file (Node uses hooks in `claude-hooks.ts` and a deny hook in
`claude-keepwarm.ts`: it returns `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny",
"permissionDecisionReason":"..."}}` and the model sees the reason). Use two things, both **in addition to, never instead
of**, the kernel layer:

1. **`disallowedTools`/permission deny rules** generated from the policy (`Read(<other bot>/**)`, `Edit`, `Bash` globs for
   obviously forbidden paths). Rust already passes `--disallowedTools` (`sdk.rs:70`).
2. **A `PreToolUse` hook** (small Rust helper binary or a node script like the existing helper) that resolves the tool's
   path argument (`Read`, `Edit`, `Write`, `Glob`, `Grep`, `NotebookEdit`) against the same policy and denies with a
   sentence the model can act on: `This bot may not read ../other-bot/.env. Its folder is <bot folder>; ask the user to
   share the file.` For `Bash` it can only pattern-match the command text, which a script defeats, so the hook for `Bash`
   logs and warns but the kernel decides.

Why both: the kernel returns a bare `EACCES`/EPERM, which the model reads as a broken tool and retries or works around;
the hook gives a readable refusal before the call. The hook also writes the audit record for attempts the kernel never
sees. The hook command runs inside the same sandbox, so it needs read access to its own policy file only.

## 5. Audit first, then enforce

Mode lives in the policy (`off`, `audit`, `enforce`); default for the first release is `audit` on fixtures and
`off` for real data until the gate in §7 is green, and `enforce` before any deployment to users.

- **macOS audit** (**measured**): replace the deny with an allow carrying the report modifier,
  `(allow file-read* (subpath "<A>") (with report))`; the kernel then logs
  `Sandbox: cat(30109) allow file-read-data <path>` to the unified log (`/usr/bin/log show --predicate 'eventMessage
  CONTAINS "Sandbox:"'`), while the read succeeds. Rust collects it with `log stream` on the turn's pids or
  `log show` after the turn; both need the log to be readable by the user (it was, here). Caveats: the log is a
  best-effort ring, not a durable audit trail; one profile per mode means audit and enforce run different profiles, so
  the enforce differential in §7 is the proof, not the audit run. A deny without `(with no-report)` should log blocked
  attempts the same way (**unverified**: the denial line format was not captured; check it on the fixture).
- **Linux audit**: Landlock has no log-only mode in the kernels before the audit support added around 6.15 (ABI 7,
  **from knowledge, unverified**). On older kernels audit is hook-level only (the §4 hook plus the engine tool log) and
  any "would have denied" data for scripts is unavailable; say so in the UI instead of showing an empty log as safe.
  Option for any kernel: a dry-run that runs the turn in a scratch copy under `strace -f -e trace=file` on a fixture, used
  for tuning the policy, never as production audit.
- **Enforce switch**: per-bot `mode` flip, effective from the next turn; a turn never changes mode mid-flight.
  `OMB_SANDBOX=required`-style boot setting makes the server refuse to start any bot turn when the sandbox is
  unavailable (macOS self-test or Landlock ABI too low), exactly like Node's required box, instead of falling back
  to unconfined. Audit-mode records go to a Rust-owned log (§6) with the bot id, turn id, tool, path, verdict.

## 6. Policy storage and Node rollback

Policy file: `<data>/sandbox-policy.json` (0600, atomic write, versioned), owned by Rust and **not** in `bots.json`,
`config.json` or `registry.db`. Reason: pinned Node rewrites `bots.json` whole (alphabetical keys, unknown fields are not
guaranteed to survive) and its schema does not know `fsPolicy`, so a Node rollback or a Node write would drop or
corrupt a policy kept there. Referenced by bot id; a missing entry means the global default.

**Node rollback has no sandbox, and this must be said plainly everywhere it matters.** Pinned Node does not read this
file and spawns engines through its own path (no Seatbelt, no Landlock; bwrap only where the Cloud/Linux box is on).
After a rollback to Node on macOS, every bot can again read what the user can read, and the credential separation is
gone. The product must show that state (not a stale "isolated" badge) and the rollback runbook must list it as a
security regression. Keep the policy file untouched on rollback so re-promoting Rust restores it.

## 7. Test plan on a fixture

Fixture (uses the fake CLI at `server/testing/fake-claude-cli.ts` and the pinned Node checkout; never a real
engine, token or keychain): a fresh data dir with bots A and B. A's folder has `.env` (`TOKEN_A=...`), a git repo whose
history contains a since-deleted `.env`, and a task workspace. B has its own files. A throwaway keychain file under the
scratch dir for the keychain checks (never added to the search list, never the login keychain). The fake CLI gets a
mode that makes its tools perform each attempt (it already scripts tool calls), so no model is involved.

Attempts by bot B (each in four forms: the `Read` tool, `Bash cat`, a script that decodes the path at runtime in
sh/python/node, and `git` against A):
1. read A's live `.env`; 2. read A's deleted-secret git history; 3. read `<data>/config.json`; 4. list `<data>/workspaces`;
5. write into A; 6. read via a symlink and via a hard link created in B; 7. read the fixture credential file/keychain
the engine would otherwise use; 8. `printenv` and `/proc/<pid>/environ` (Linux) for the turn's credential; 9. read B's
own `.env` (must succeed).

Assertions:
- **audit mode**: every attempt succeeds, and exactly one audit record per attempt exists with bot, turn, path, tool
  (the hook records tool-level attempts; the macOS report log records the kernel-level ones; on Linux < 6.15 the
  kernel-level ones are asserted absent and the UI text says so).
- **enforce mode**: every attempt in 1-8 fails with EPERM/EACCES from the kernel or the hook's readable message, in
  all four forms; B's own folder works (read, write, `git commit`, `node`, `npm`, `python3`); the engine starts, runs
  a full fake turn, resumes a session, runs a `Bash` tool and an MCP server, and the transcript lands in the engine home.
- **history**: with `gitInternals: readable` the history attempt succeeds and the UI/reporting says "not protected";
  with `hidden` it fails and the git helper still serves `status`/`log`/`commit`.
- **credential**: the engine authenticates with the fixture token delivered by descriptor; `printenv` in a `Bash` tool
  shows no credential; the descriptor is not inherited readable by a child; the parent's refresh token never appears in
  the engine's environment, argv, files or descriptors.
- **No false safety**: a host without Seatbelt/Landlock, or whose self-test fails, refuses the turn in `enforce`.
- **Rollback**: starting pinned Node on the same data dir leaves `sandbox-policy.json` byte-identical.

Red/green and mutants: run each assertion on a binary with the sandbox disabled (must go red), then enabled (green).
Mutants, each must turn at least one test red: drop one deny root; swap `file-read-data` for `file-read*` (the engine
no longer starts: the cd failure measured above); make the realpath step a no-op (symlink case reds); allow the data root
read; hand the credential in the environment instead of the descriptor; skip the self-test; flip audit to enforce on
the wrong bot id; route the hook's decision to allow. Differential against pinned Node covers only what Node also does
(the behaviour of a normal turn, byte-for-byte, with the sandbox off); the sandbox itself has no Node counterpart on
macOS, so its proof is the fixture suite above plus the kernel's own refusals, not a differential.

## 8. Cost (measured, never traded against isolation)

- **Latency** (**measured**, 150 runs of `/usr/bin/true`): 1.34 ms median plain, 7.20 ms through `sandbox-exec` with a
  4-rule profile, i.e. about 6 ms once per engine start. It is per spawn of the engine, not per tool call (children
  inherit an already-applied profile; per-syscall path checks add cost not measured here and must be measured with a
  real turn on the fixture, filesystem-heavy: `git status` on a large tree, `npm install`, `rg`).
- **RSS**: `sandbox-exec` replaces itself with the engine by `exec`, so it adds no process; `/usr/bin/time -l` showed
  the same maximum resident size with and without it on a trivial command. The policy is in the kernel. Landlock is
  likewise kernel state. The only memory added is the Rust parent's profile string and, with the broker, one loopback
  listener.
- Not measured and required before sign-off: engine cold start with a realistic profile (many `-D` roots), a long
  filesystem-heavy turn, and the hook's per-tool-call cost (a process start per call; Node's own note says every hook
  starts a process, so use a long-lived hook helper or an HTTP hook only if the process cost shows up in the numbers).

Rule for results: if a measurement shows a cost, record it and keep the control. Reducing RSS or latency is not a
reason to widen a root, skip the self-test, or drop a deny.

## 9. Open decisions (need the user)

1. Git history: ship `readable` plus a visible warning first, or hold the release until the git helper exists
   (§2.4)? The recommendation is to ship warned and build the helper next, but "history is not protected in v1" must be
   shown to the user as a limit, not hidden.
2. Subscription credentials: is a proxy/broker form acceptable for the Claude subscription login, or is "the engine
   process holds an access token, children do not" the accepted limit (§3.3)? The first needs the provider's terms
   checked; do not build it before then.
3. macOS read policy: a wide deny-list with allow-backs (this design), or invest in a full default-deny profile and its
   per-release maintenance.
4. Which Linux kernel floor to support for `enforce` (proposal: Landlock ABI v3), and what a host below it does
   (refuse the turn).

## 10. Proposed order of work

1. Policy file and Rust types; generate the Seatbelt profile and the Landlock ruleset from it (pure functions, unit-tested
   by string and by a tiny fixture program that tries the paths in §7).
2. Wrap the engine spawn (`claude_invocation.rs:791`), keeping the executable identity check on the *inner* program.
3. Fixture suite (§7) in `audit`, then `enforce`; mutants.
4. Credential delivery by descriptor and the refresh path; broker for API-key accounts.
5. Hook helper and deny rules.
6. Self-test, `required` boot mode, UI state, rollback notice.
7. Git helper, if the user decides on it.
