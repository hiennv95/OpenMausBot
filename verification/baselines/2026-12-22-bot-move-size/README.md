# Bot move size (`GET /api/bot-moves/:bot/size`)

Differential test: `backend/rust/tests/differential/bot-move-size.test.mjs`, formats 2 and 3, Rust default binary against pinned Node 7e949472. 20 checks per format.

Rust already served the route before this change, with its own copy of the file rules. This change makes it use `bot_move_files` (`moved_file_path`, `walks_into`) and matches Node where the wider test found differences.

| Log | Binary | Result |
| --- | --- | --- |
| `red.log` | route as it was at afa2cb59 | 28 pass, 12 fail |
| `mutant.log` | fixed route, links followed (`lstat` replaced by `stat`) | 36 pass, 4 fail (`links are never followed`, both formats) |
| `green.log` | fixed route | 40 pass, 0 fail |

Differences the red run found, all fixed:

- A bot folder (`workspaces/<bot>`, `task-workspaces/<bot>`) that is a symlink: Node follows it, Rust counted 0.
- A folder that cannot be read: Node counts it as empty, Rust answered 503.
- A tree deeper than 128 folders: Node counts it, Rust answered 503.
- A refused caller using POST/PUT/DELETE/PATCH, or a foreign origin on GET: Node's request gate answers first (`desktopOrPaired`, `crossOrigin` with `errorKey`); Rust gave the route's own 403 text.
- File rules were hand-copied in the route. They now come from `bot_move_files`.

Not checked: the 200,000-file cap (`overCap`) and the 4096-character path limit (macOS `PATH_MAX` is 1024, so such a tree cannot be built here); Rust still stops with 503 after 500,000 directory entries where Node has no limit.
