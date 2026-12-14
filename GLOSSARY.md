# OpenMausBot migration

The Rust migration preserves the behavior that people rely on in OpenMausBot OSS.

## Language

**Upstream baseline**. The pinned OpenMausBot OSS version and its recorded behavior, used to compare a backend upgrade or replacement.

**Native mobile client**. The phone app that a person uses to access OpenMausBot.

**Desktop Companion**. The desktop service that pairs the **native mobile client** to the desktop installation and carries its remote requests.

**Backend cutover**. The switch that gives the Rust backend responsibility for serving an existing workspace.

**Backend rollback**. The return to the Node backend on the same workspace, including changes made since the **backend cutover**.
