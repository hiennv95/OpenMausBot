# Bot API switch body limit

The desktop-owner differential sends 1,000,000-byte and 1,000,001-byte JSON bodies to both Bot API switch routes. Pinned Node validates the first and returns 413 for the second.

- [Red](red.log): the previous default release rejects the first at its 8,192-byte limit.
- [Green](green.log): the updated regular debug binary agrees on both routes.
- [Mutant](mutant.log): increasing the limit by one lets the second request through and fails the comparison.

No request enables Bot API or starts an engine.
