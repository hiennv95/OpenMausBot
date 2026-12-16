# OpenMausBot migration

The Rust migration preserves the behavior that people rely on in OpenMausBot OSS.

## Language

**Upstream baseline**. The pinned OpenMausBot OSS version and its recorded behavior, used to compare a backend upgrade or replacement.

**Native mobile client**. The phone app that a person uses to access OpenMausBot.

**Desktop Companion**. The desktop service that pairs the **native mobile client** to the desktop installation and carries its remote requests.

**Backend cutover**. The switch that gives the Rust backend responsibility for serving an existing workspace.

**Backend rollback**. The return to the Node backend on the same workspace, including changes made since the **backend cutover**.

**Engine**. An external agent program such as Claude Code, Codex or Gemini that does a bot's model work.

**Bot session**. One bot's own conversation state inside an **engine**. Each bot running a turn has its own bot session.

**Engine process**. A running copy of an **engine**. It holds one or more **bot sessions**.

**Spawn contract**. The account, home, configuration and permissions an **engine process** starts with. Only **bot sessions** with the same spawn contract may share an engine process.

**Single-session engine**. An **engine** whose process can hold only one **bot session**, such as Claude Code.
