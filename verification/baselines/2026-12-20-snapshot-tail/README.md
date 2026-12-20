# Unopened bot snapshot tails

The test seeds a pinned Node workspace where a person message precedes 119 bot
messages. An unopened Node snapshot reaches back to the person message if it
falls within the requested message window. Open bots retain the full requested
page. The existing dense conversation test also compares the first retained ID.

- [Red](red.log): the old default release sends 20 or 50 rows instead of 120.
- [Green](green.log): both default-debug snapshot differentials pass.
- [Mutant](mutant.log): keeping only the requested floor again drops the person
  message and fails the sparse case.

The implementation preserves the shared history byte budget and the cached
default snapshot fallback when the read is contended or exceeds that budget.
