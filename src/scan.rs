use crate::hash::{hash_file, hex_lower};
use crate::jar::extract_jar_meta_from_reader;
use crate::model::{LocalCacheEntry, ModKind, RawInventoryRequest, RawModFile, ServerTarget};
use crate::paths::lexical_clean;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const HASH_BUF_SIZE: usize = 64 * 1024;

fn system_time_unix_nanos(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos().min(i64::MAX as u128) as i64,
        Err(e) => {
            let n = e.duration().as_nanos();
            if n > i64::MAX as u128 {
                i64::MIN
            } else {
                -(n as i64)
            }
        }
    }
}

pub(crate) fn format_utc_rfc3339(time: SystemTime) -> String {
    let secs = match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => {
            let d = e.duration();
            -(d.as_secs() as i64) - i64::from(d.subsec_nanos() > 0)
        }
    };
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn has_jar_extension(filename: &str) -> bool {
    filename
        .rfind('.')
        .is_some_and(|i| filename[i..].eq_ignore_ascii_case(".jar"))
}

pub(crate) fn scan_server(
    target: &ServerTarget,
    cache: &mut BTreeMap<PathBuf, LocalCacheEntry>,
    seen_keys: &mut HashSet<PathBuf>,
    cache_dirty: &mut bool,
) -> Result<RawInventoryRequest, String> {
    let mut dirs: Vec<(&Path, ModKind)> = Vec::with_capacity(2);
    if let Some(mods_dir) = target.mods_dir.as_deref() {
        dirs.push((mods_dir, ModKind::Mod));
    }
    if let Some(plugins_dir) = target.plugins_dir.as_deref() {
        dirs.push((plugins_dir, ModKind::Plugin));
    }
    if dirs.is_empty() {
        return Err(format!(
            "server {:?} has no mods or plugins directory",
            target.server_id
        ));
    }

    let mut mods: Vec<RawModFile> = Vec::new();
    let mut hash_buf = vec![0u8; HASH_BUF_SIZE];

    for (dir_path, kind) in dirs {
        let entries = std::fs::read_dir(dir_path)
            .map_err(|e| format!("read directory {}: {}", dir_path.display(), e))?;

        for entry in entries {
            let entry =
                entry.map_err(|e| format!("read directory {}: {}", dir_path.display(), e))?;
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                continue;
            }
            let file_name = entry.file_name();
            let filename = file_name.to_string_lossy().into_owned();
            if !has_jar_extension(&filename) {
                continue;
            }
            let jar_path = lexical_clean(&dir_path.join(&file_name));
            let info = entry
                .metadata()
                .map_err(|e| format!("stat {}: {}", jar_path.display(), e))?;
            let mtime = info.modified().map(system_time_unix_nanos).unwrap_or(0);
            let size = info.len() as i64;

            seen_keys.insert(jar_path.clone());

            let cached_hit = cache
                .get(&jar_path)
                .filter(|cached| cached.size_bytes == size && cached.mtime_unix == mtime)
                .cloned();
            let cache_entry = match cached_hit {
                Some(hit) => hit,
                None => {
                    let mut file = File::open(&jar_path)
                        .map_err(|e| format!("open {}: {}", jar_path.display(), e))?;
                    let (sha_hex, mm2) = hash_file(&mut file, &mut hash_buf)
                        .map_err(|e| format!("read {}: {}", jar_path.display(), e))?;
                    let meta = extract_jar_meta_from_reader(BufReader::new(file));
                    let entry = LocalCacheEntry {
                        size_bytes: size,
                        mtime_unix: mtime,
                        sha512: sha_hex,
                        murmur2: mm2,
                        jar_meta: meta,
                    };
                    cache.insert(jar_path, entry.clone());
                    *cache_dirty = true;
                    entry
                }
            };

            mods.push(RawModFile {
                kind,
                filename,
                size_bytes: cache_entry.size_bytes,
                sha512: cache_entry.sha512,
                murmur2: cache_entry.murmur2,
                jar_meta: cache_entry.jar_meta,
            });
        }
    }

    mods.sort_by(|a, b| {
        a.kind
            .as_str()
            .cmp(b.kind.as_str())
            .then_with(|| a.filename.cmp(&b.filename))
    });

    let mut inventory_hasher = Sha256::new();
    for m in &mods {
        inventory_hasher.update(m.kind.as_str().as_bytes());
        inventory_hasher.update(b":");
        inventory_hasher.update(m.filename.as_bytes());
        inventory_hasher.update(b":");
        inventory_hasher.update(m.sha512.as_bytes());
        inventory_hasher.update(b"\n");
    }
    let inv_digest = inventory_hasher.finalize();
    let inventory_hash = hex_lower(&inv_digest);
    let scanned_at = format_utc_rfc3339(SystemTime::now());

    Ok(RawInventoryRequest {
        server_id: target.server_id.clone(),
        inventory_hash,
        scanned_at,
        mods,
    })
}
