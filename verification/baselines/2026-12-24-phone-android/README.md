# Published Android app against the default Rust build (T3, partial)

Diagnostic run of [the device protocol](../../physical-device-protocol.md) on 24 and 25 December 2026. **P2 stays open**: T1, T2, T4, T5, iPhone and the steps listed as not done below have no evidence here.

- App: MausBot 3.0.3 from the store, unmodified, on a physical Samsung phone with Android 14.
- Network path: USB reverse. No Wi-Fi or cellular path was tried.
- Backend: default Rust release build with its own Companion, disposable workspace, fake Claude CLI that streams a fixed reply for about 29 seconds. No provider account.

| Step | Result | What was observed |
| --- | --- | --- |
| 1 Pairing, 2 History, 3 Chat, 9 Relaunch | Pass | Paired once; the seeded transcript, a sent message and its streamed reply appeared; reopening the app kept the pairing |
| 4 Attachment | Phone passes after a fix; desktop thumbnail not checked | See below |
| 5 Stop | Pass after an earlier fix | The running turn stopped once |
| 6 Approval | Pass | Allow once and Deny were each delivered once |
| 7 Network switch | Not done | Only a cut connection and a server restart were tried; both recovered without duplicate or missing text |
| 8 Lock | Pass, the phone's side by the operator's own look | Second try on 25 December: sent at 08:11:23, screen off from 08:11:27 to 08:16:02 by Android's own log, unlocked at 08:16:09. The reply finished at 08:11:52 while the phone was locked and is stored complete and once. The operator then looked at the phone and reported that the message shows normally. The driver did not read the screen, since the phone was no longer on USB. A first try was only 48 seconds long |
| 11 Revocation | Partial | The owner route removed every device (204). The app showed "This phone was removed from Rust phone check. Pair again." No turn was streaming at that moment |
| 12 Unsupported routes | Not done | The traffic is encrypted end to end, so the proxy sees only the upgrade request |

## The picture preview

The first photo (JPEG, 640,052 bytes, 5265 pixels wide) was stored whole and the bot answered, but the app said "This image couldn't be previewed." and offered "Try again".

Cause: a paired phone's `GET /api/attachments/<name>` passed the Companion's allowlist, then the download route looked for the mark that only uploads carry and answered 403 `loopback host required`. Pinned Node serves the bytes.

After the fix the same message, without sending the photo again, showed its thumbnail on the same phone. The operator reported the picture shown at 06:34 (UTC+7) on 25 December 2026.

The comparison `the default Rust binary serves paired phones the reads Node Companion serves` now covers a 700,000 byte picture, files opened from a message, refusals and audio ranges. It failed on the previous build with that 403 and passes on this one. Two more differences were closed with it: `POST /api/threads/<id>/messages/<id>/file` was not allowed for phones, and `Range` was dropped before the harness saw it.
