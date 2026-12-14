# OpenMausBot Rust backend architecture

The migration starts with one feature-oriented Rust backend owning each active workspace. The existing renderer and preload bridge serve as desktop compatibility references. The published mobile client continues to use the existing protocols. The OSS behavioral reference is commit `0674580efe916bd6853dcaa52ec452f4b052f10b`. The [current Rust contracts](../../backend/rust/README.md) cover public health and replay retention. See the [migration glossary](../../GLOSSARY.md) for shared terms.

## Production boundaries

| Boundary | Upstream behavior that the migration preserves |
| --- | --- |
| Electron launch | Main holds the data-directory lease and supervises the child. The readiness probe uses a plain loopback request and checks the app identifier, child PID and static asset readiness. Treat readiness and authorization as separate checks. Main accepts private messages from the current child and resends grants after readiness. [Launcher](../../electron/main.mjs#L1081), [readiness probe](../../electron/server-boot-probe.mjs#L77) |
| HTTP and SSE | The backend distinguishes loopback, trusted parent/Companion, remote and tunnel ingress. It resolves session and route scope before applying resource visibility. The SSE feed checks cursor generation, retained sequence coverage, frame mode and audience changes. The renderer attempts WebSocket before SSE and queues frames received during hydration. [Request authorization](../../server/request-auth.ts), [SSE handler](../../server/index.ts#L14384), [web transport](../../src/lib/live-events.ts#L239), [hydration](../../src/state/store.tsx#L2969) |
| Mobile | Desktop Companion owns pairing, E2E admission and a device registry stored separately from the backend workspace. It forwards authorized requests to the backend and projects the health response for phones. Standalone backend pairing is a separate contract. Keep the Node Companion during the main backend port to verify mobile interoperability, then port Companion to Rust. The native mobile client lives outside this checkout. [Companion entry point](../../companion/src/index.ts#L173), [forwarding](../../companion/src/proxy.ts), [device registry](../../companion/src/devices.ts#L59), [standalone pairing](../../server/index.ts#L12523) |
| Workspace | The lease covers workspace ownership. Registry authority depends on the JSON and SQLite layout markers. Messages and runtime work have separate persistence. Backups include consistent database snapshots. [Lease](../../server/data-dir-lease.ts), [registry](../../server/registry-state.ts), [messages](../../server/message-db.ts), [runtime](../../server/runtime/store.ts), [backup](../../server/workspace-backup-databases.ts) |

## Ownership and module shape

| Shape | State and deployment | Decision |
| --- | --- | --- |
| Workspace-level selection | Each workspace runs either the Node or Rust backend with one lease. The same fixture is exercised against separate workspace copies during development. | Selected. Authorization, durable writes and event ordering share one backend. |
| Route-by-route delegation | Node forwards migrated routes to Rust. Both runtimes participate in authorization, writes and event publication for one workspace. | Rejected. Snapshot and reconnect would require a cross-runtime consistency protocol, and deployment would retain both runtimes. |

Start with the existing Cargo package. Add modules when they own a contract.

- `protocol` decodes HTTP, SSE and private desktop control messages. A listener and channel determine ingress provenance. The adapter combines verified transport facts with request headers and serializes wire replies.
- `permissions` authorizes an operation on a resource and issues narrowly scoped grants. `sessions` owns backend sessions and revocation, and `devices` owns device identity and pairing. Keep the existing Companion device registry and standalone backend session authority distinct when porting them.
- `bots` owns bot records. `conversations` owns threads, durable messages and their lifecycle. Add `engines`, `scheduler` and other feature modules as their contracts move. Keep feature SQL and lifecycle transitions private to their owning modules.
- `events` owns the stream epoch, ordering, retention and subscription admission. Read the snapshot and capture its cursor at a consistent boundary with committed updates. Check resumability and attach the subscriber in the same order as publication. Check session and audience changes while delivering, and bound per-client buffering.
- `storage` owns connections, transactions and layout validation. Only a verified workspace lease and a supported layout can open writable storage. Keep operation receipts with the durable state they protect so retry and crash recovery agree.

The following Rust signatures describe the boundaries. Implementation can narrow them when the contracts land.

```rust
// Caller receives a request-specific grant with private construction.
Permissions::authorize<A: Action>(
    &self, ingress: &Ingress, proof: RequestProof, resource: A::Resource,
) -> Result<Grant<A>, Denied>;

WorkspaceStore::open_for_write(
    lease: WorkspaceLease, layout: SupportedLayout,
) -> Result<WorkspaceStore, OpenError>;

Bootstrap::snapshot(
    &self, grant: Grant<ReadBots>, query: SnapshotQuery,
) -> Result<SnapshotAtCursor, ReadError>;

Events::subscribe(
    &self, grant: Grant<ReadEvents>, resume: ResumeRequest,
) -> Result<Subscription, SubscribeError>;
```

A stream grant identifies a principal and its allowed audience. Long-lived delivery checks revocation rather than treating the initial grant as permanent. The bootstrap operation coordinates the bot read and event cursor without transferring bot ownership to the event module. Start with explicit limits for cache bytes, event bytes and subscriber queues. Profile before choosing their production values.

## Implementation and acceptance

See the [implementation plan](../../tasks/plan.md) for execution order, architecture decisions that remain open, and release gates.

## Design review

Two independent proposals converged on workspace-level ownership. The cross-review used the available Codex model. The review favored the Electron startup contract as the first checkpoint because it can reject an incompatible backend before data writes are in scope. The design takes the authenticated snapshot/SSE checkpoint, WAL-aware cutover rehearsal and matched performance measurements from the other proposal.
