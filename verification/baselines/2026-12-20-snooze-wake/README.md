# Snooze wake survives a task edit

An isolated format 2 or 3 workspace snoozes an active conversation until
activity, lets fake Claude complete its turn, renames the conversation, restarts
Rust, and opens the same workspace in pinned Node. The unread flag and cleared
snooze must survive each step.

- [Red](red.log): format 3 initially wakes, then rename restores the old snooze
  and unread flag. Format 2 already matches Node.
- [Green](green.log): both layouts match Node on the regular debug binary.
- [Mutant](mutant.log): limiting the cached update to turn start reproduces
  the format 3 failure.

The settled read-state change now updates the in-memory format 3 bot record
after the existing save succeeds.
