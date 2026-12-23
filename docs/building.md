# Building Hyperia for Release

## One command for a local Windows installer

Use the checked-in PowerShell entrypoint from the repo root:

```powershell
.\bin\build-local.ps1
```

The default command uses the current commit and asks which version to bump:
**major**, **minor**, or **incremental (patch)**. It shows the resulting numbers
before you choose, starting from the highest source, release tag, or completed
local-build version. Enter `q` to cancel without changes.

To select an exact reviewed commit, add `-Source <reviewed-commit>`. For
automation, `-Version X.Y.Z` supplies an explicit version and skips the prompt.
Start from a clean checkout with dependencies installed. The script creates
`build/vX.Y.Z-local`, updates and commits **all four** version files (including
the `hyperia-sidecar` entry in
`sidecar/Cargo.lock`), rebuilds the sidecar, and runs
`yarn run dist --publish never`. Existing build branches are never reset; retry
is allowed only when they differ from the source by version files alone.

The script checks for repo dev processes without stopping them. The installed
app can remain running. It removes only the known `.antigravitycli` build
landmine and refuses tracked files there. It never installs, pushes, tags,
merges, publishes, or kills an app.

Completed installer versions cannot be reused. The script checks local tags,
existing installers, and build records in Git's common directory under
`local-builds/`. Keep those records: deleting `dist` must not erase the version
history. An interrupted build with no installer can be retried with the same
version. If an installer exists when packaging or verification fails, the
version is conservatively consumed.

Logs and the result manifest are in `dist/local-builds/`. The result includes
source/build commits, SHA256, size, signature, and package verification. The
packaged app version and app assets must match `target`; the packaged sidecar
must match the just-built binary. Signing is mandatory: the script requires the SDK, signing library, and
`AZURE_CLIENT_SECRET` (environment or `.signing.env`) before building.
The installer, packaged app, and packaged sidecar must all have a **Valid**
Authenticode signature. There is no unsigned success mode. A failed signature
check still consumes a completed version.

Use `-CheckOnly` to check prerequisites without changing files or building.
The bounded script checks run with `pwsh -NoProfile -File test/build-local.test.ps1`;
they clean their fixture directory under `dist` when finished.

The manual steps below document the same build sequence.

For the end-to-end release flow (CI + signing + GitHub release + auto-update channel + install-script deploy), use **`deploy/operations/release-build.md`** — that's the operations runbook. This file covers the per-platform local-build mechanics only.

## Dev workflow (the standing cadence)

- **Every change = implement → bump the version → commit → build the local installer.** This is the default for *every* change, unprompted. A new feature/fix gets its own version bump (patch by default; minor for a milestone). **Never rebuild the same version number with new code** — the version must always reflect what's in the binary.
- **"deploy" / "push" / "release" = put it on GitHub** — push `canary` then tag the release (`git tag vX.Y.Z && git push --no-verify origin vX.Y.Z`); the tag-triggered CI publishes the cross-platform signed artifacts. Do this ONLY when explicitly asked with one of those words.

## Prerequisites

- **Node.js 22+** (`>= 22.12`) + **Yarn**
- **Rust** (stable toolchain via rustup; vendored crates under `sidecar/crates/{lume,aegis-edit,grub-md}` are in-tree — no sibling checkouts required)
- **Windows:** Visual Studio Build Tools (C++ workload) + **Windows SDK** (`build/win/sign.js` dynamically locates `signtool.exe` from `SIGNTOOL_PATH` or the newest installed `Windows Kits\10\bin\*\x64\signtool.exe`)
- **Linux (Debian/Ubuntu):** `build-essential libx11-dev libxkbfile-dev python3 pkg-config libasound2-dev` (`libasound2-dev` is required by the default `tts` feature via `rodio`/`alsa-sys`; omit with `--no-default-features`)
- **Azure Trusted Signing (Windows releases)** — one env var required at build time:
  ```
  AZURE_CLIENT_SECRET=<value>
  ```
  Tenant ID, Client ID, endpoint, and account name are configured in `build/win/sign.js`.
  `bin/build-local.ps1` requires valid Authenticode signing; manual `yarn run dist` without `AZURE_CLIENT_SECRET` warns and completes unsigned.
## Check which Hyperia is running

An installed Hyperia under `AppData\\Local\\Programs` uses its own sidecar and
can stay running during a local build. A repo dev instance (`yarn start` /
`electronmon`) holds the repo binary and must be stopped by the user first.
The local build script reports repo dev processes and exits; it never kills
or restarts the installed app.

## Step 1 — Bump the Version

Before every release build, set the selected version in **all four** files:

- `package.json` — `"version": "X.Y.Z"`
- `app/package.json` — `"version": "X.Y.Z"` ← the real source; `tsc -b` copies this to `target/package.json`
- `sidecar/Cargo.toml` — `version = "X.Y.Z"`
- `sidecar/Cargo.lock` — version in the `hyperia-sidecar` package entry

`target/package.json` is generated from `app/package.json` by `tsc -b`. Do not edit `target/package.json` directly — it will be overwritten. The installer artifact name comes from `target/package.json`, so if `app/package.json` is wrong the installer will be named with the old version.

## Step 2 — Build the Rust Sidecar

```bash
cd sidecar
cargo build --release
cd ..
```

Output: `sidecar/target/release/hyperia-sidecar.exe` (Windows) or `sidecar/target/release/hyperia-sidecar` (Linux).

- **Without TTS (`--no-default-features`):** On headless Linux without ALSA (`alsa.pc`) or Intel macOS (`x86_64-apple-darwin`, where `ort` has no prebuilt ONNX Runtime), build and test with `--no-default-features`.
- **Pre-release verification (recommended before packaging):**
  ```bash
  node ./bin/verify-version.js
  node --test cli/tui/*.test.mjs
  npx tsc --build && npx webpack --mode production
  cargo test --manifest-path sidecar/Cargo.toml              # or --no-default-features without ALSA
  ```

The sidecar build must complete before packaging. `electron-builder` picks up the binary via `extraResources` in `electron-builder.json`.
## Step 3 — Build and Package

```bash
set AZURE_CLIENT_SECRET=<your secret>
yarn run dist
```

`yarn run dist` runs in sequence:
1. `webpack` (production mode)
2. `tsc -b` (TypeScript compile)
3. `babel` minification pass on the renderer bundle
4. `electron-builder` — produces the NSIS installer in `dist/`

Output: `dist/Hyperia-X.Y.Z-x64.exe`

## Signing Details

Signing uses Azure Trusted Signing via the Microsoft dlib bundled at
`build/win/trustedsigning/bin/x64/Azure.CodeSigning.Dlib.dll`.

- Account: `nuts-services`
- Certificate profile: `hyperia-signing`
- Timestamp: `http://timestamp.acs.microsoft.com`
- Tenant ID and Client ID are hardcoded in `build/win/sign.js`

The signing config is written to a temp JSON file at runtime and deleted after each file is signed.

## Full Build Sequence (Windows, after closing Hyperia)

```bat
cd sidecar && cargo build --release && cd ..
set AZURE_CLIENT_SECRET=<your secret>
yarn run dist
```

---

## Troubleshooting build hangs & failures

These have each cost real time. Check here before assuming a build is "stuck."

### `yarn run dist` hangs for minutes in the native-module rebuild

`electron-builder` defaults to `npmRebuild: true`, which **recompiles native modules
(`node-pty`) from source** against the Electron headers on every package. That step can stall
indefinitely (node-gyp / network / file locks) and produces no output — the build looks frozen.
The native modules are already built for the pinned Electron during `postinstall`
(`electron-builder install-app-deps`), so the rebuild is redundant. **Skip it:**

```bash
# build the renderer/sidecar once (yarn run build), then package with the rebuild disabled:
npx electron-builder --config.npmRebuild=false
```

This is the single biggest cause of "the build won't finish." Watch the live phase with
`Get-CimInstance Win32_Process | ? { $_.CommandLine -like '*hyperia*' }` — if it sits in
`@electron/rebuild` / `app-builder-lib...remote-rebuild` for more than ~1 min, it's this.

### `EACCES: permission denied, lstat '...\.antigravitycli\*.json'` (Windows)

The electron-builder file walker dies on a **broken symlink** in the repo root —
`.antigravitycli/<uuid>.json → /opt/nemesis8/.gemini/...` — a Gemini/antigravity-CLI artifact
that points at a Unix path which doesn't resolve on Windows. It's gitignored but still on disk.
Remove it before packaging: `rm -rf .antigravitycli`.

### "Access is denied" replacing `hyperia-sidecar.exe`

A running Hyperia (or the respawning `electronmon` dev app) still holds the binary. See
**Close Hyperia Before Building** above — kill the whole `electronmon`/`electron` chain, not
just the windows.

---

## Building on macOS

### Prerequisites

- **Node.js** + **Yarn**
- **Rust** (stable toolchain via rustup)
- **Rust targets** — install the target(s) you need:
  ```bash
  rustup target add aarch64-apple-darwin   # Apple Silicon
  rustup target add x86_64-apple-darwin    # Intel
  ```

### Important: use `--target`, not bare `cargo build --release`

The `afterPack` script (`bin/cp-sidecar.js`) copies the sidecar from
`sidecar/target/<rust-target>/release/hyperia-sidecar`.
A bare `cargo build --release` puts the binary at `sidecar/target/release/hyperia-sidecar`
(no target triple in the path) and the script **will not find it**.

### Step 1 — Bump version (same four files as Windows)

### Step 2 — Build the Rust sidecar with the correct target

```bash
# Apple Silicon (arm64, full Kokoro + loqui-g2p TTS):
cd sidecar && cargo build --release --target aarch64-apple-darwin && cd ..

# Intel (x64 — pass --no-default-features because ort has no x86_64-apple-darwin runtime):
cd sidecar && cargo build --release --no-default-features --target x86_64-apple-darwin && cd ..
```
### Step 3 — Package

```bash
yarn dist
```

`electron-builder` auto-detects macOS and calls `cp-sidecar.js` to copy the binary into
`Hyperia.app/Contents/Resources/sidecar/hyperia-sidecar`.

### Full Mac build sequence (Apple Silicon example)

```bash
cd sidecar && cargo build --release --target aarch64-apple-darwin && cd ..
yarn dist
```

### macOS signing & notarization

`yarn dist` on a Mac will attempt to sign with the Developer ID cert and
notarize via Apple's service IF the right env vars are set. The full
walkthrough — D-U-N-S, enrollment, cert creation, CSR, app-specific
password, and the env vars electron-builder reads — is in
**`docs/signing-apple.md`**. Do that setup once per developer machine
or cert cycle, then `yarn dist` produces a signed and stapled `.dmg`.

### Building on macOS — known gotchas

- `bin/cp-sidecar.js` reads from `sidecar/target/<rust-target>/release/`. A bare `cargo build --release` puts the binary at `sidecar/target/release/` (no triple) — the script won't find it and the `.app` ships without a sidecar (silently — only a `Sidecar binary not found … — skipping` line in the build log). Always use `--target`.
- `electron-builder.json` hardcodes `mac.identity: "Developer ID Application: DeepBlue Dynamics LLC"`. With no cert present, electron-builder rejects that prefix. Either: install the cert per `signing-apple.md`, OR pass `--config.mac.identity=null` + set `CSC_IDENTITY_AUTO_DISCOVERY=false` to skip signing.

### CI builds (GitHub Actions)

`.github/workflows/build.yml` runs the cross-platform release build on
`v*` tag push. As of v0.10.7 the workflow:

- Uses **Node 22** (`rcedit@5.0.2` from electron-builder requires ≥22.12)
- Does **not** run `generate-schema` in `postinstall` — the committed `app/config/schema.json` is the source of truth; regenerate manually with `yarn run generate-schema` after editing `typings/config.d.ts`
- Builds the sidecar with explicit `--target x86_64-apple-darwin` on the macOS runner (see gotcha above)
- **Disables macOS signing on CI** via `CSC_IDENTITY_AUTO_DISCOVERY=false` and `--config.mac.identity=null` because the Apple cert + secrets aren't wired into repo yet. This is a workaround — see `deploy/operations/release-build.md` for the path to retire it.

Releases are uploaded as a **draft**. Real release notes + signing-status flag are added in `release-build.md` Step 7c before the draft is flipped to a (pre-)release.
