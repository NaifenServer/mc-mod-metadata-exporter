# mc-mod-metadata-exporter

Lightweight single-binary Rust exporter for cross-loader Minecraft mod JAR metadata and hashes.

Reads embedded JAR metadata across multiple server `mods/` and `plugins/` directories (Fabric, NeoForge, Forge, Quilt, Bukkit/Paper) via the ZIP Central Directory (`MANIFEST.MF` fallback included), computes `SHA-512` and CurseForge normalized `Murmur2` hashes, skips non-`.jar` files silently, caches unchanged files locally by `(size, mtime)`, and exports inventories over HTTPS (`POST /api/sync` with Bearer token and chunked `partial` loop). HTTPS validates certificates against the OS trust store and honors standard proxy environment variables.

## Configuration

- `scanDirs`: Parent directories (or individual server directories) to auto-discover at depth 1. Only checks `<server>/mods` and `<server>/plugins` without reading `world/`, `logs/`, or other directories.
  - Only `mods/` exists -> `serverId` is `<folder>`; scanned JAR entries carry `"kind": "mod"`.
  - Only `plugins/` exists -> `serverId` is `<folder>`; scanned JAR entries carry `"kind": "plugin"`.
  - Both `mods/` and `plugins/` exist -> one `RawInventoryRequest` with `serverId` `<folder>` containing entries from both directories, serialized with `"kind": "mod"` or `"kind": "plugin"`.
- `servers`: Optional explicit `{ "serverId", "modsDir"?, "pluginsDir"? }` entries (at least one directory). Explicit entries override auto-discovered directories pointing to the same path; when an explicit entry shares a `serverId` with a discovered hybrid folder, the folder's unclaimed directory is merged into the explicit entry, while conflicting extra directories still error as duplicate `serverId`.
- `maxPartialBatches`: Maximum `partial` retry batches per server (`0` by default = no fixed cap while `remaining` strictly decreases; aborts immediately if `remaining` stalls or is `<= 0`).
- Exit status: Exits with code `1` if discovery, scanning, or upload fails for any server so Windows Task Scheduler detects failures.

## Build (Windows x64)

GitHub Actions (`.github/workflows/build.yml`) builds `mc-mod-metadata-exporter.exe` with Rust stable on `windows-latest` on every push/PR/manual dispatch, uploading `dist/mc-mod-metadata-exporter.exe` and `dist/checksums.txt` as the `mc-mod-metadata-exporter-windows-amd64` workflow artifact, then attaches both files to GitHub Releases on `v*` tags.

To build locally with Rust stable on Windows:

```bash
cargo test
cargo build --release
```

This produces `target/release/mc-mod-metadata-exporter.exe`.

## Task Scheduler Usage

1. Copy `mc-mod-metadata-exporter.exe` and `exporter.json` (from `exporter.example.json`) to `C:\mc-mod-metadata-exporter\`.
2. Set `MC_MOD_METADATA_EXPORTER_TOKEN` in the Task Scheduler environment.
3. Run periodically: `C:\mc-mod-metadata-exporter\mc-mod-metadata-exporter.exe -config C:\mc-mod-metadata-exporter\exporter.json`.
