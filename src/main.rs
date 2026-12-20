mod cache_file;
mod cli;
mod discovery;
mod hash;
mod jar;
mod model;
mod paths;
mod scan;
mod update;
mod upload;

#[cfg(test)]
mod unit_tests;

use discovery::resolve_targets;
use model::Config;
use scan::scan_server;
use std::collections::HashSet;
use std::path::PathBuf;
use std::process;
use std::time::Duration;
use upload::{post_with_chunk_loop, HttpClient};

fn main() {
    let cfg_path = match cli::command_from_env() {
        cli::Command::Run { config } => config,
        cli::Command::Update => {
            if let Err(e) = update::run_update() {
                eprintln!("update failed: {e}");
                process::exit(1);
            }
            return;
        }
    };

    let cfg_raw = match std::fs::read(&cfg_path) {
        Ok(raw) => raw,
        Err(e) => {
            eprintln!("read config: {}: {}", cfg_path.display(), e);
            process::exit(1);
        }
    };
    let cfg: Config = match serde_json::from_slice(&cfg_raw) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("parse config: {e}");
            process::exit(1);
        }
    };

    let mut token = cfg.token.clone().unwrap_or_default();
    if let Some(env_name) = cfg.token_env.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(env_val) = std::env::var(env_name) {
            if !env_val.is_empty() {
                token = env_val;
            }
        }
    }
    if token.is_empty() {
        eprintln!("missing sync token");
        process::exit(1);
    }

    if cfg.scan_dirs.is_empty() && cfg.servers.is_empty() {
        eprintln!("no servers or scanDirs configured");
        process::exit(1);
    }

    let (targets, discover_errs) = resolve_targets(&cfg);
    let has_discover_errs = !discover_errs.is_empty();

    let cache_path = cfg
        .cache_path
        .as_deref()
        .filter(|p| !p.as_os_str().is_empty());
    let (mut cache, mut cache_dirty) = match cache_path {
        Some(path) => cache_file::load_cache(path),
        None => (Default::default(), false),
    };

    let mut failed: usize = 0;
    let mut scan_failed: usize = 0;
    for err in discover_errs {
        eprintln!("discovery failed: {err}");
        failed += 1;
    }

    let mut client = HttpClient::new();
    let mut seen_keys: HashSet<PathBuf> = HashSet::new();

    for target in targets {
        let inv = match scan_server(&target, &mut cache, &mut seen_keys, &mut cache_dirty) {
            Ok(inv) => inv,
            Err(e) => {
                eprintln!("[{}] scan failed: {}", target.server_id, e);
                failed += 1;
                scan_failed += 1;
                continue;
            }
        };
        if let Err(e) = post_with_chunk_loop(
            &mut client,
            &cfg.endpoint,
            &token,
            &inv,
            cfg.max_partial_batches,
            Duration::from_millis(500),
        ) {
            eprintln!("[{}] upload failed: {}", target.server_id, e);
            failed += 1;
        }
    }

    if !has_discover_errs && scan_failed == 0 {
        let before = cache.len();
        cache.retain(|k, _| seen_keys.contains(k));
        if cache.len() < before {
            cache_dirty = true;
        }
    }

    if let Some(path) = cache_path {
        if cache_dirty {
            cache_file::save_cache(path, &cache);
        }
    }

    if failed > 0 {
        eprintln!("exporter finished with {failed} error(s)");
        process::exit(1);
    }
}
