---
name: verify-omb
description: "Verify OpenMausBot server and conversation changes against an isolated fake-engine instance before claiming they work."
---

# Verify OpenMausBot

Follow the canonical instructions in `docs/verification/README.md`. Use its
shared control tool; do not improvise raw API calls or drive the user's live
OpenMausBot instance. The feature map lists the server flows and the chat UI
flows (`control-omb ui`) that tool can prove; for other renderer-only behavior
the README says which isolated smoke test to use instead.
