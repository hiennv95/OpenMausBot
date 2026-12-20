# Desktop send with a removed provider

The differential seeds a pinned Node workspace, then replaces the configured
provider with a differently named instance of the same fake CLI. It compares
the exact 409 response and verifies that the transcript stays unchanged on
both formats. Neither backend starts a Claude turn in the passing cases.

- [Red](red.log): the previous default release returned 202 and saved a message.
- [Green](green.log): both formats and the existing empty-model case pass on debug.
- [Mutant](mutant.log): checking whether the entire fleet is empty lets a send
  to a removed instance through again.

The initial roster-override fixture and compiler diagnostics are retained.
The final comparison uses the Node-written roster and changes only config.
