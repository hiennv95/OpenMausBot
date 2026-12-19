# #9726 isolation decision (user, 2026-12-19)

Source: milind-soni/OpenMausBot#9726. Pinned Node has the same gap; Rust must not ship it.

## Release rules

- P0 feature parity continues.
- #9726 is recorded as inherited from Node and stays a security release gate.
- Rust Claude dispatch is not made the default for users while the gate is open.
- Claude hooks alone never close the issue.
- The sandbox must be verified before the gate passes.
- If the sandbox cannot start, the bot does not run. There is no fallback to running unsandboxed.
- If the 34-bot 1 GB target conflicts with isolation, isolation wins; benchmark again and publish the real cost.

## Layers (defense in depth)

1. **Filesystem, kernel sandbox, default deny.** Read/write: the bot's workspace, its own HOME and temp. Read-only: needed system libraries. Per policy: granted shared folders. Denied: other bots' workspaces, other projects and their `.git`, `~/.ssh`, `~/.aws`, `~/.config`, the shared `~/.claude`, OpenMausBot's database and config. Allow what is needed instead of listing secret file names. Two bots with different rights on one project get a filtered workspace or a separate copy, since a sandbox cannot protect a secret inside an allowed path.
2. **Credentials.** Secrets live in the macOS Keychain or a backend-managed store. The backend checks the bot's identity and each operation's right, and makes the call with the token, through MCP or a credential broker. The backend's environment is never passed down to the engine. Bots never reach the shared credential store. A bot not granted a service is refused even if it knows the API address.
3. **Network.** Only needed endpoints. Control localhost, Unix sockets and internal services. Model-provider access is separate from business-API access. The engine cannot leave the sandbox.
4. **Engine permissions.** Claude hooks, Ask mode, deny rules and the MCP allowlist stay as an extra layer for early refusal, permission prompts and audit. Claude Code's own sandbox covers Bash, so it is not the boundary for the whole engine.

The policy model is independent of Seatbelt (`sandbox-exec` is deprecated), so the enforcement mechanism can be replaced later. Seatbelt first; a separate macOS user or a VM where stronger identity or untrusted code needs it.

## Engine process sharing (ADR 0004)

Seatbelt applies per process. Sharing an engine process needs the same filesystem, credential and network policy and the same trust domain; same model, account or permission mode is not enough. Even then, where session data must stay isolated, use separate processes or a verified equivalent.

## Phases

- **0 (now, in P0):** continue the migration, keep the gate, define the per-bot policy, do not enable Rust dispatch by default.
- **1 Audit:** isolated fixture with fake secrets. Observe the files, folders and connections the engine really needs: Claude startup, authentication, resume, MCP, subprocesses. Audit logs never hold file contents, tokens or environment values. Log-only mode builds the policy and is not a safe state for real data.
- **2 Enforce:** sandbox the engine and every subprocess from spawn. Separate HOME, temp, config and credentials. Default deny. No fallback when the sandbox fails. Recheck on every engine CLI upgrade.
- **3 Gate:** close #9726 only when integration tests prove all of:

| Test | Required |
|---|---|
| Read another bot's `.env` | Denied |
| Read a file outside the workspace through Bash | Denied |
| Read another project's git history | Denied |
| Escape through a symlink | Denied |
| Access through a subprocess | Denied |
| Credentials in the inherited environment | No secret beyond the bot's grant |
| Another bot's config or session | Denied |
| Call CRM without the grant | Denied |
| Sandbox fails to start | Bot does not run |
| Read and write the bot's own workspace | Passes |
| Claude startup, resume, authentication | Passes |
| 34 bots at once | No cross-bot leak |

## Exposed tokens

A real token that was ever in a `.env` or git history must be revoked and rotated, and its API use reviewed. Deleting the file or rewriting history does not invalidate a copied token.
