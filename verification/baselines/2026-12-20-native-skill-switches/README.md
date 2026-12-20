# Per-bot Claude native skill switches

Port the native skill switch reader from `f8ad07b8` into the current Claude launch path. The pinned Node fixture includes a native switch, an imported switch, a removed imported skill, a duplicate, an invalid skill name, and a switch belonging to a different bot. It compares the ordered skill deny rules in the actual fake CLI arguments.

- [Red](red.log) shows Rust passing no skill deny rules where Node passes four.
- [Default release green](green.log) compares the four rules and verifies the existing phone MCP, native tool arguments, hook environment, and system prompt.
- [Mutant](mutant.diff) ignores the removed imported skill file. The [fixture rejects the missing deny rule](mutant.log).

Use fake Claude and isolated temporary directories. Claude dispatch stays opt-in under #9726. The older branch's user-skill directory linking and settings changes are separate work.
