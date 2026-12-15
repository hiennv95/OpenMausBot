# Bot API key management review

Muse CLI reviewed the proposed change. The default backend now mounts key-management routes only where the settled workspace can also mount conversation writes. The format-2 rollback test confirms that the older layout refuses the mutation and returns to Node with its files intact. Its teardown now waits for Node before removing the fixture.

The pinned Node schema accepts a missing or true `actsAsOwner` and `asOwner` flag. Explicit false is outside the stored format. The handler authorizes the desktop capability before reading Host. That authorization also requires a valid loopback authority and checks the request origin. The production differential checks denial without an owner capability and refusal to grant owner authority.

Credential changes publish a private, synchronized temporary file with one rename under the original workspace directory descriptor. A directory sync failure after rename emits a diagnostic. The resulting crash-durability window has no fault-injection evidence here. Journal appends remain best effort, as in pinned Node's queued append. The failure case checks that a journal write failure still allows revocation. The key lifecycle tests verify serialized concurrent enables and a sequential Node rollback. Availability during conversation-write saturation and out-of-band data-directory edits remain unqualified.
