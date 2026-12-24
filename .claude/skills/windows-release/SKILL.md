---
name: windows-release
description: Ship and verify the Windows desktop build (NSIS installer + latest.yml) for the canonical OpenMausBot release and its legacy updater mirror. Use when cutting a release, shipping a new version to Windows users, or when a Windows user reports they are stuck on an old version. The normal path is the Release workflow, which builds every platform; an emergency manual Windows build is covered too.
---

# Windows release

Ships `OpenMausBot-<version>-setup.exe` and its update feed to
[milind-soni/OpenMausBot](https://github.com/milind-soni/OpenMausBot/releases).
The release workflow mirrors the same bytes to the legacy releases
repository for apps installed before the updater migration.

## Normal path: the Release workflow

The **Release** workflow (`.github/workflows/release.yml`) builds macOS,
Windows and Ubuntu from one pinned commit, verifies every installer, feed,
blockmap and digest, and assembles a draft in both repositories. Full details
and the one-time secrets setup are in `docs/releasing.md`.

1. Run **Actions → Prepare next release → Run workflow** with a patch, minor or
   custom bump. It opens a version-bump PR.
2. Merging that PR starts **Release** on the merge commit. For reruns and
   recovery, use **Actions → Release → Run workflow**; a manual run still needs
   `package.json`'s version bumped on the selected ref.
3. Check the canonical draft carries the four Windows assets listed under
   [Upload](#4-upload), then smoke-test its installer as in
   [Smoke-test the installer](#smoke-test-the-installer).
4. Publish the canonical draft in GitHub's UI (or tick **publish** on the run).
   **Sync published release** then verifies and publishes the legacy mirror.
   Never publish only the legacy draft.

The workflow refuses to overwrite an already-published version and rejects a
release with any asset missing or inconsistent, so a Windows-only failure stops
the whole release rather than shipping mac-only.

## Smoke-test the installer

Run the installer and confirm:

1. It installs per-user with no UAC prompt and launches.
2. The chat window renders (not the error page). Server logs land in
   `%APPDATA%\OpenMausBot\logs\server.log`.
3. The model picker lists at least one provider — this exercises the `.cmd`-shim
   resolution in `server/procs.ts`, which only ever runs for real on Windows.
4. No update popup appears on launch. Background check failures are silent by
   design; a popup here means that regressed.

## Emergency: manual Windows build

Use this only when the workflow cannot run. It builds Windows alone; the macOS
build (dmg + notarytool + staple) must run on a Mac, and this path never touches
mac artifacts — but see [Every release ships both](#every-release-ships-both)
before you finish.

### Preconditions

- **Run on Windows.** NSIS packaging from macOS needs Wine; don't.
- **Node 24+** (`package.json` `engines`). Node 23 builds fine but pnpm warns on
  every step and CI runs 24 — don't debug a runtime oddity on the wrong major.
- **pnpm** via `corepack pnpm`. If `corepack enable` fails with EPERM (no admin),
  drop a `pnpm.cmd` shim containing `@echo off` / `corepack pnpm %*` somewhere on
  PATH — `package:win` chains `pnpm package:prepare && …` and needs bare `pnpm` to resolve.

### 1. Version

Bump `version` in `package.json`. It must match the tag on the GitHub release you
upload to, and it becomes the version electron-updater compares against.

### 2. Build

```powershell
pnpm install
pnpm typecheck
pnpm package:win
```

`package:win` deliberately omits `build:speech` — the dictation helper is a signed
macOS Swift binary and has no Windows counterpart.

Output in `release/`:

| File | Purpose |
|---|---|
| `OpenMausBot-<version>-setup.exe` | the installer |
| `latest.yml` | **the update feed** — see [latest.yml is not optional](#latestyml-is-not-optional) |
| `OpenMausBot-<version>-setup.exe.blockmap` | differential updates |
| `OpenMausBot-<version>-x64.zip` | portable, not used by the updater |

### 3. Verify before uploading

Three things silently produce a broken app if wrong. Check all three:

```powershell
Test-Path release\win-unpacked\resources\server\index.js   # harness server
Test-Path release\win-unpacked\resources\ui\index.html     # built UI
Get-Content release\win-unpacked\resources\app-update.yml  # feed config
```

- Missing `server/index.js` → `utilityProcess.fork` fails → the 🐭 "Couldn't start
  the bot server" page.
- Missing `ui/index.html` → server has nothing to serve → black window.
- `app-update.yml` must point at `milind-soni/OpenMausBot` and, while the
  build is unsigned, **must not contain `publisherName`** — electron-updater would
  reject every update as untrusted.

Then [smoke-test the installer](#smoke-test-the-installer).

### 4. Upload

Upload to the **same tag** as the macOS release for that version, so one release
carries both platforms.

```powershell
Copy-Item release/OpenMausBot-<version>-setup.exe release/OpenMausBot-setup.exe
gh release upload v<version> --repo milind-soni/OpenMausBot `
  release/OpenMausBot-<version>-setup.exe `
  release/OpenMausBot-setup.exe `
  release/OpenMausBot-<version>-setup.exe.blockmap `
  release/latest.yml
```

The same four files must also be attached to the matching draft in
`milind-soni/openmausbot-releases`; never replace the bytes of an
already-published asset. After uploading, verify that all four asset names and
SHA-256 digests on the matching release in each repository match the local files.

Both installer names are required, for different consumers:

- **`OpenMausBot-<version>-setup.exe`** is what `latest.yml` references by name and
  sha512. The auto-updater downloads exactly this.
- **`OpenMausBot-setup.exe`** is a byte-identical copy that gives the README's
  `/releases/latest/download/OpenMausBot-setup.exe` button a stable URL. This
  mirrors `OpenMausBot.dmg` sitting beside `OpenMausBot-<version>.dmg`.

## latest.yml is not optional

Without it every installed Windows app 404s on check and stays on its version
forever. It is generated by `package:win` even under `--publish never`.

**Never hand-edit it or carry one forward from a previous build.** It pins the
installer's sha512; a mismatch makes the updater download and then reject the
update, which looks like "updates silently do nothing".

## Every release ships both

A version that exists on macOS but not on this release is a Windows user stuck on
old code with no signal that anything is wrong — the updater reports "up to date"
because `latest.yml` still describes the older build.

The Release workflow guarantees this by assembling every platform before
publishing. On the manual path, **whenever a new version goes out, the Windows
build goes out too.** If Windows can't ship for some reason, don't publish the
mac-only release under a new version tag either — or accept that Windows is
knowingly frozen and say so in the release notes. There the tag is the join
point: cut the release, attach mac artifacts from the Mac, attach Windows
artifacts from a Windows machine.

## Known: the build is unsigned

No certificate is configured, so SmartScreen shows "unknown publisher" and users
click **More info → Run anyway**. The README documents this. Auto-update still
works *because* it's unsigned (no `publisherName` to verify against).

If signing is added later, it goes under `win.signtoolOptions` or
`win.azureSignOptions` in `electron-builder.yml` — electron-builder 26 nests these;
there is no top-level `win.certificateFile`. Once signed, keep the certificate
subject stable forever, or list both old and new in `publisherName`; changing it
strands every already-installed user.
