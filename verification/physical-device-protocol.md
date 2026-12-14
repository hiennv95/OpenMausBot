# Human-assisted physical device protocol

This protocol covers the "Original mobile and desktop" gate in the [plan](../tasks/plan.md). It runs only the published app, unmodified, from its official store, with disposable workspaces and controlled engines. Record each run in `verification/baselines/<date>-pinned/` using the [Android record](baselines/2026-12-14-pinned/published-android.txt) as the format. Omit addresses, codes, tokens and personal identifiers. Work that does not need a device continues while this protocol is waiting for an operator.

## Roles and preparation

- **Operator** (human): holds the phone, installs or updates the store app, performs the taps listed below and reports what the phone shows. Do not sign in to any personal account in the app.
- **Driver** (agent or engineer): prepares the backends, mints invites, observes the server side and writes the record.

Before each session, the driver records:

1. App name, package or bundle ID, version and build number, store, and the SHA-256 of the installed APK where it can be read (`adb shell pm path` then `adb pull`).
2. Device model, OS version, and network path: USB reverse, same Wi-Fi LAN, Tailscale or another VPN, or HTTPS on a VPS.
3. Candidate revision, release artifact SHA-256, pinned reference revision, and whether each backend is the production artifact or a fixture. Only production artifacts count toward the gate. Fixture runs are diagnostic.
4. An empty temporary workspace, the engine mode (deterministic fake engine or a named real provider with a disposable account), and the Companion fleet directory.

## Topologies (same app build for all)

| ID | Backend | Companion | Counts toward |
| --- | --- | --- | --- |
| T1 | pinned Node | pinned Node Companion | reference |
| T2 | Rust candidate | pinned Node Companion | transitional |
| T3 | Rust candidate | Rust Companion | gate |
| T4 | pinned Node, standalone typed address and code | none | reference |
| T5 | Rust candidate, standalone typed address and code | none | gate |

## Steps and expected observations

Run every step on each topology and record pass, fail or not applicable, with the server-side evidence.

1. **Fresh pairing.** The driver mints an invite (deep link or typed code). The operator opens it. Expected: the phone shows the backend name and an encrypted connection, and the server shows exactly one new device record with the expected scope.
2. **History.** The operator opens the seeded bot. Expected: the seeded transcript appears in order. The server logs no 4xx or 5xx on startup reads.
3. **Chat.** The operator sends `Device check <topology> <n>`. Expected: the reply appears and streams if the engine streams. The server shows one request with the phone's send ID.
4. **Attachment.** The operator attaches a small photo and sends it. Expected: a thumbnail appears on both the phone and the desktop, and the stored bytes match the original.
5. **Stop.** The driver holds the engine open. The operator taps Stop. Expected: the turn shows as stopped within 2 s, and the server records the cancellation once.
6. **Approval.** The driver scripts one tool permission request. The operator taps Allow once, then Deny on a second request. Expected: both decisions are recorded once and the engine receives them.
7. **Network switch.** With a turn streaming, the operator switches Wi-Fi ↔ cellular or toggles the VPN. Expected: the stream resumes without duplicate or missing messages (compare against the server transcript).
8. **Background and lock.** The operator locks the phone for 60 s during a turn, then unlocks. Expected: the completed reply is shown and nothing is duplicated.
9. **Relaunch.** The operator force-stops and reopens the app. Expected: it reconnects with the existing pairing, without a new device record.
10. **Existing pairing.** Repeat steps 2–3 using a pairing created by pinned Node before switching the backend to Rust (T1 → T3 on the same fleet). Expected: no re-pairing.
11. **Revocation.** The driver revokes the device. Expected: the phone shows the removal message, and new requests and an open stream are refused.
12. **Unsupported routes.** The driver captures status codes for every request the app made. Any 404, 501 or 503 not also returned by the reference topology is a failure to triage.

## Evidence to capture

For each step: the server request log (method, path, status, timing), device record diffs, screenshots or the operator's verbatim description, and the transcript rows before and after. After cleanup: `adb reverse --list` is empty, temporary workspaces are removed, and nothing remains in the app's pairing list.

## Gate decision

The gate passes for a platform only when T3 and, where supported, T5 pass every applicable step on that physical device with production artifacts, and T1 or T4 confirms the expected behavior. A step that cannot run (no device, no network path) is recorded as **blocked** with the reason, never as passed.
