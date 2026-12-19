use crate::model::{Config, ServerTarget};
use crate::paths::{absolute_clean, base_name, PathKey};
use std::collections::{HashMap, HashSet};
use std::fs::DirEntry;
use std::path::{Path, PathBuf};

fn read_dir_sorted(path: &Path) -> Result<Vec<DirEntry>, String> {
    let read =
        std::fs::read_dir(path).map_err(|e| format!("read directory {}: {}", path.display(), e))?;
    let mut entries = Vec::new();
    for entry in read {
        let entry = entry.map_err(|e| format!("read directory {}: {}", path.display(), e))?;
        entries.push(entry);
    }
    entries.sort_by_cached_key(|entry| entry.file_name());
    Ok(entries)
}

fn is_existing_dir(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

pub(crate) fn discover_dir_targets(server_name: &str, server_dir: &Path) -> Option<ServerTarget> {
    let mods_path = server_dir.join("mods");
    let plugins_path = server_dir.join("plugins");
    let mods_dir = is_existing_dir(&mods_path).then_some(mods_path);
    let plugins_dir = is_existing_dir(&plugins_path).then_some(plugins_path);

    if mods_dir.is_none() && plugins_dir.is_none() {
        return None;
    }
    Some(ServerTarget {
        server_id: server_name.to_string(),
        mods_dir,
        plugins_dir,
    })
}

fn primary_dir(target: &ServerTarget) -> &Path {
    target
        .mods_dir
        .as_deref()
        .or(target.plugins_dir.as_deref())
        .unwrap_or_else(|| Path::new(""))
}

fn trim_non_empty_path(path: Option<&PathBuf>) -> Option<PathBuf> {
    let path = path?;
    if path.as_os_str().is_empty() {
        return None;
    }
    match path.to_str() {
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed == s {
                Some(path.clone())
            } else {
                Some(PathBuf::from(trimmed))
            }
        }
        None => Some(path.clone()),
    }
}

struct ResolveState {
    targets: Vec<ServerTarget>,
    errs: Vec<String>,
    seen_dirs: HashSet<PathKey>,
    seen_ids: HashMap<String, usize>,
}

impl ResolveState {
    fn strip_if_seen(&self, slot: &mut Option<PathBuf>) -> bool {
        if slot
            .as_deref()
            .is_some_and(|dir| self.seen_dirs.contains(&PathKey::new(dir)))
        {
            *slot = None;
            true
        } else {
            false
        }
    }

    fn record_dir(&mut self, dir: &Path) {
        self.seen_dirs.insert(PathKey::new(dir));
    }

    fn merge_slot(&mut self, dest: &mut Option<PathBuf>, src: Option<PathBuf>) {
        if let Some(dir) = src {
            self.seen_dirs.insert(PathKey::new(&dir));
            *dest = Some(dir);
        }
    }

    fn register(&mut self, mut c: ServerTarget, discovered: bool) {
        let mut stripped = false;
        if discovered {
            stripped |= self.strip_if_seen(&mut c.mods_dir);
            stripped |= self.strip_if_seen(&mut c.plugins_dir);
            if c.mods_dir.is_none() && c.plugins_dir.is_none() {
                return;
            }
        }

        if let Some(&idx) = self.seen_ids.get(&c.server_id) {
            let can_merge = discovered
                && stripped
                && (c.mods_dir.is_none() || self.targets[idx].mods_dir.is_none())
                && (c.plugins_dir.is_none() || self.targets[idx].plugins_dir.is_none());
            if can_merge {
                if let Some(mods_dir) = c.mods_dir.take() {
                    let mut existing = self.targets[idx].mods_dir.take();
                    self.merge_slot(&mut existing, Some(mods_dir));
                    self.targets[idx].mods_dir = existing;
                }
                if let Some(plugins_dir) = c.plugins_dir.take() {
                    let mut existing = self.targets[idx].plugins_dir.take();
                    self.merge_slot(&mut existing, Some(plugins_dir));
                    self.targets[idx].plugins_dir = existing;
                }
                return;
            }
            self.errs.push(format!(
                "duplicate serverId {:?} ({:?} and {:?})",
                c.server_id,
                primary_dir(&self.targets[idx]),
                primary_dir(&c)
            ));
            return;
        }

        if let Some(dir) = c.mods_dir.as_deref() {
            self.record_dir(dir);
        }
        if let Some(dir) = c.plugins_dir.as_deref() {
            self.record_dir(dir);
        }
        let idx = self.targets.len();
        self.seen_ids.insert(c.server_id.clone(), idx);
        self.targets.push(c);
    }
}

pub(crate) fn resolve_targets(cfg: &Config) -> (Vec<ServerTarget>, Vec<String>) {
    let mut state = ResolveState {
        targets: Vec::new(),
        errs: Vec::new(),
        seen_dirs: HashSet::new(),
        seen_ids: HashMap::new(),
    };

    for t in &cfg.servers {
        let server_id = t.server_id.trim();
        let mods_dir = trim_non_empty_path(t.mods_dir.as_ref());
        let plugins_dir = trim_non_empty_path(t.plugins_dir.as_ref());
        if server_id.is_empty() || (mods_dir.is_none() && plugins_dir.is_none()) {
            state.errs.push(format!(
                "invalid server entry (serverId={:?}, modsDir={:?}, pluginsDir={:?})",
                t.server_id, t.mods_dir, t.plugins_dir
            ));
            continue;
        }
        state.register(
            ServerTarget {
                server_id: server_id.to_string(),
                mods_dir,
                plugins_dir,
            },
            false,
        );
    }

    for raw_root in &cfg.scan_dirs {
        let Some(root_path) = trim_non_empty_path(Some(raw_root)) else {
            continue;
        };
        let info = match std::fs::metadata(&root_path) {
            Ok(info) => info,
            Err(e) => {
                state.errs.push(format!("scan dir {:?}: {}", root_path, e));
                continue;
            }
        };
        if !info.is_dir() {
            state
                .errs
                .push(format!("scan dir {:?} is not a directory", root_path));
            continue;
        }

        let root_label_path = absolute_clean(&root_path);
        if let Some(direct) = discover_dir_targets(&base_name(&root_label_path), &root_path) {
            state.register(direct, true);
            continue;
        }

        let entries = match read_dir_sorted(&root_path) {
            Ok(entries) => entries,
            Err(e) => {
                state.errs.push(e);
                continue;
            }
        };

        for entry in entries {
            let file_name = entry.file_name();
            let child_dir = root_path.join(&file_name);
            let file_type = entry.file_type().ok();
            let mut is_dir = file_type.as_ref().is_some_and(|t| t.is_dir());
            if !is_dir && file_type.as_ref().is_some_and(|t| t.is_symlink()) {
                is_dir = is_existing_dir(&child_dir);
            }
            if !is_dir {
                continue;
            }
            let name = file_name.to_string_lossy().into_owned();
            if let Some(target) = discover_dir_targets(&name, &child_dir) {
                state.register(target, true);
            }
        }
    }

    (state.targets, state.errs)
}
