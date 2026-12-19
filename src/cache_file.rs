use crate::model::LocalCacheEntry;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

struct CacheWire<'a>(&'a BTreeMap<PathBuf, LocalCacheEntry>);

impl Serialize for CacheWire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, entry) in self.0 {
            map.serialize_entry(&key.to_string_lossy(), entry)?;
        }
        map.end()
    }
}

pub(crate) fn load_cache(path: &Path) -> (BTreeMap<PathBuf, LocalCacheEntry>, bool) {
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (BTreeMap::new(), false),
        Err(_) => return (BTreeMap::new(), false),
    };
    let Ok(parsed) = serde_json::from_slice::<BTreeMap<String, serde_json::Value>>(&raw) else {
        return (BTreeMap::new(), true);
    };
    let mut cache = BTreeMap::new();
    let mut dropped = false;
    for (key, value) in parsed {
        match serde_json::from_value::<LocalCacheEntry>(value) {
            Ok(entry) => {
                cache.insert(PathBuf::from(key), entry);
            }
            Err(_) => {
                dropped = true;
            }
        }
    }
    (cache, dropped)
}

fn write_cache_atomic(path: &Path, dir: &Path, cache: &BTreeMap<PathBuf, LocalCacheEntry>) -> Result<(), String> {
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "exporter-cache.json".to_string());
    let tmp_path = dir.join(format!(".{base}.{}.tmp", std::process::id()));

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&tmp_path)
        .map_err(|e| format!("{}: {}", tmp_path.display(), e))?;
    let mut writer = BufWriter::new(file);
    let write_res = serde_json::to_writer_pretty(&mut writer, &CacheWire(cache))
        .map_err(|e| format!("marshal cache: {e}"))
        .and_then(|()| {
            writer
                .flush()
                .map_err(|e| format!("{}: {}", tmp_path.display(), e))
        });
    drop(writer);
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("{}: {}", path.display(), e));
    }
    Ok(())
}

pub(crate) fn save_cache(path: &Path, cache: &BTreeMap<PathBuf, LocalCacheEntry>) {
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!("create cache dir: {}: {}", dir.display(), e);
        return;
    }
    if let Err(err) = write_cache_atomic(path, dir, cache) {
        eprintln!("write cache: {err}");
    }
}
