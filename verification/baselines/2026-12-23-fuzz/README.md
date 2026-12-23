# Fuzz targets, first run

macOS arm64, cargo-fuzz 0.13.2, rustc 1.103.0-nightly (2026-12-22), `backend/rust/fuzz/smoke.sh 60` on 23d149b7: 16 targets, 60 seconds each from an empty corpus, no crash, timeout or memory limit reached. One minute is a smoke run, not a campaign. `Cargo.lock` lacked 16 crates the backend already used; they were added at the versions in the backend's own lock.

| Target | Inputs run |
| --- | --- |
| `backup_container` | 172840 |
| `backup_manifest` | 413397 |
| `backup_tar` | 94087 |
| `bot_link_bodies` | 395004 |
| `cloud_send_bodies` | 409773 |
| `companion_handshake` | 56062 |
| `device_store` | 103178 |
| `droid_models` | 417008 |
| `harness_json` | 415629 |
| `hermes_config` | 386414 |
| `manifest_frontmatter` | 399053 |
| `redact_credentials` | 364007 |
| `registry_roster` | 216950 |
| `runtime_row` | 421312 |
| `sse_replay` | 402199 |
| `yamux_frames` | 421120 |
