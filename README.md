# mc-mod-metadata-exporter

Exports installed Minecraft server mod and plugin metadata and hashes to a sync endpoint.

## Usage

Run with a config file:

```bash
mc-mod-metadata-exporter.exe -config C:\mc-mod-metadata-exporter\exporter.json
```

### Update

Update to the latest release:

```bash
mc-mod-metadata-exporter.exe update
```

## Configuration

Copy `exporter.example.json` to `exporter.json` and edit it for your servers.

- `endpoint`: Sync server URL.
- `tokenEnv`: Name of the environment variable holding the sync token. `token` can be set in the config file instead; a non-empty `tokenEnv` value overrides `token`.
- `scanDirs`: Parent folders (or individual server folders) to scan for `mods` and `plugins` directories. Each server folder is exported with its folder name as `serverId`.
- `servers`: Explicit server entries with `serverId` and optional `modsDir` / `pluginsDir`. At least one directory is required.
- `cachePath`: Optional path for the local file cache.
- `maxPartialBatches`: Optional limit on retry batches when the sync server reports partial progress (`0` means no fixed limit).

The exporter exits with code `1` if any server fails to scan or upload, so Windows Task Scheduler can detect failures.

## Task Scheduler Usage

1. Copy `mc-mod-metadata-exporter.exe` and `exporter.json` (from `exporter.example.json`) to `C:\mc-mod-metadata-exporter\`.
2. Set `MC_MOD_METADATA_EXPORTER_TOKEN` in the Task Scheduler environment.
3. Run periodically: `C:\mc-mod-metadata-exporter\mc-mod-metadata-exporter.exe -config C:\mc-mod-metadata-exporter\exporter.json`.
