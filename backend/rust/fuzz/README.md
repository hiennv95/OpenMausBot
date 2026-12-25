# omb-backend fuzz targets

libFuzzer targets for the parsers that read input from outside the backend. None needs Node.

| Target | Input |
| --- | --- |
| `yamux_frames` | Companion multiplexer frames from a paired phone, with flow-control accounting |
| `companion_handshake` | Noise NKpsk0 first message, raw and with a valid handshake around a fuzzed hello |
| `backup_tar` | The tar inside a decrypted `.ombbackup`: header, PAX and GNU names, sizes, types and the entry checks of `stageWorkspaceBackup` |
| `backup_manifest` | A backup's `manifest.json`, through the same checks as Node's `validateManifest` |
| `backup_container` | A `.ombbackup` file: its size, magic and header checks, before any key is derived |
| `restore_input` | What a restore reads from a backup and from the workspace beside it: JSON rewritten for the new folder, message attachment tags, and the recovery journal |
| `device_store` | `devices.json`, then save and reload |
| `bot_link_bodies` | The bodies of `PUT /api/bot-link` and `POST /api/bot-link/pair`, `bot-link.json` and `bot-link-ended.json` |
| `cloud_send_bodies` | The bodies of `POST /api/cloud-send/chats/verify` and `/chats/attachments`, the query of `POST /api/cloud-send/files`, the bodies of `POST /api/cloud-send/copied` and `POST /api/cloud-send/chats`, `/chats/settings` and `/chats/owner`, and the attachment paths a conversation row names |
| `move_bodies` | The bodies of `POST /api/cloud-send/scope`, `/lease`, `/arrived`, `/home`, `/verify-secrets` and `/memory`, and `PUT /api/cloud-send/kind` |
| `coordinate_input` | The arguments of `coordinate_bots` as the tool process checks them, and the body the route reads |
| `bot_api_call` | The body of a Bot API call (`POST /hooks/api/bots/<id>/messages`): its schema, the image's first bytes and the preview a row keeps |
| `harness_json` | Harness MCP request JSON |
| `redact_credentials` | Text and held credentials passed to credential redaction |
| `sse_replay` | Frames pushed into the SSE replay buffer |
| `registry_roster` | `bots.json` and `groups.json` beside a row-backed `registry.db` |
| `manifest_frontmatter` | YAML front matter of a bot manifest (the binary's `botmrr/frontmatter.rs`) |
| `hermes_config` | Hermes' `config.yaml` read for its default model and provider, and its command line split into words |
| `codex_messages` | The lines a Codex app-server prints (replies, notifications, permission and question requests), the turn the server hands the driver, and the Codex settings |
| `droid_models` | The text of `droid exec --help`, then the text of Droid's `settings.json` merged over what it listed |
| `github_link` | The address of a GitHub template link (the checks of Node's `githubTemplateSource` and `repoFolderOf`), the files a manifest's front matter names, a fetched file's bytes and a `content-length` value, and the request path written for a skill file |
| `mcp_sign_ins` | `mcp-oauth.json` read, written and read again, and a `mcp-oauth.sealed` that is not sealed under this computer's key |
| `icloud_answers` | What iCloud's CalDAV server answers, the saved iCloud Calendar account's text, and a sealed file this computer's key does not open |
| `service_settings` | `config.json`'s Postiz entry, the body of `POST /api/postiz/key-check`, and the X usage answer |

```sh
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
cd backend/rust/fuzz
cargo +nightly fuzz run -O yamux_frames -- -max_total_time=600 -rss_limit_mb=2048
```

`./smoke.sh [seconds]` runs every target in turn (60 seconds each by default).

A crash is written to `artifacts/<target>/`; replay it with
`cargo +nightly fuzz run -O <target> artifacts/<target>/<file>`.
