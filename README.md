# mc-mod-metadata-exporter

Lightweight single-file cross-loader Minecraft mod JAR metadata and hash exporter.

Reads embedded JAR metadata across multiple server `mods/` directories (Fabric, NeoForge, Forge, Quilt, Bukkit/Paper) via the ZIP Central Directory (`MANIFEST.MF` fallback included), computes `SHA-512` and CurseForge normalized `Murmur2` hashes, skips non-`.jar` files silently, caches unchanged files locally by `(size, mtime)`, and exports inventories over HTTPS (`POST /api/sync` with Bearer token and chunked `partial` loop).

## Build (Windows x64)

```bash
GOOS=windows GOARCH=amd64 CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o mc-mod-metadata-exporter.exe .
```

## Task Scheduler Usage

1. Copy `mc-mod-metadata-exporter.exe` and `exporter.json` (from `exporter.example.json`) to `C:\mc-mod-metadata-exporter\`.
2. Set `MC_MOD_METADATA_EXPORTER_TOKEN` in the Task Scheduler environment.
3. Run periodically: `C:\mc-mod-metadata-exporter\mc-mod-metadata-exporter.exe -config C:\mc-mod-metadata-exporter\exporter.json`.
