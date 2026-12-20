# Default release task defaults and Companion read marks

Pin the reference to Node revision `0674580efe916bd6853dcaa52ec452f4b052f10b`. Use isolated data directories, fake Claude, and fake tokens. These changes run with Claude dispatch off.

| Commit | Behavior | Evidence |
| --- | --- | --- |
| `70a28e1c` | Desktop creation defaults to selecting the new task and inherits the bot's saved approval settings on formats 2 and 3. The task ordinarily follows the bot model. Rust refuses an implicit request with a distinct saved model pick before storage. | [Red, green, and two mutants](../2026-12-20-task-create-defaults/README.md) |
| `fc04a5ae` | Native encrypted Companion rename and pin are verified on format 2 and retain the format 3 checks. | [Both release cases](../2026-12-20-companion-metadata-inline/README.md) |
| `2404a3c2` | Native encrypted Companion read marks match Node on format 3. An omitted target is ambiguous with multiple tasks. A valid mark preserves the held and selected conversations and stores the same read cursor. | [Red, green, and caught hold mutant](../2026-12-20-companion-readmark/README.md) |
| `1a1e8ee4` | Encrypted Companion read marks also match Node's authoritative inline task records on format 2. | [Both release cases](readmarks-both-release.log) |

The [default release build](build.log) passed seven [task creation cases](tasks-release.log), eight [Companion and readiness cases](companion-readiness-release.log), three [Claude regression cases](dispatch-release.log), and both [read-mark cases after merging the fixture changes](readmarks-both-release.log). The [format 3 recovery test](recovery-release.log) covers four interrupted write and reopen combinations. [Repository lint](lint.log) passed.

Startup SSE remains open. The prior release shows [nine Node config events and zero Rust config events](../2026-12-20-round9/startup-release-red.log). Provider availability and saved-model fallback remain open for task creation. Encrypted read marks during a live turn remain unverified.
