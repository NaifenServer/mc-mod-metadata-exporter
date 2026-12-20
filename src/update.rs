use crate::upload::{get_bytes, HttpClient};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use url::Url;

const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/NaifenServer/mc-mod-metadata-exporter/releases/latest";
const UPDATE_URL_ENV: &str = "MC_MOD_METADATA_EXPORTER_UPDATE_URL";
const ASSET_NAME: &str = "mc-mod-metadata-exporter.exe";
const CHECKSUMS_NAME: &str = "checksums.txt";
const HIGHLIGHT_COLOR: &str = "\x1b[1;33m";
const SUCCESS_COLOR: &str = "\x1b[1;32m";
const RESET_COLOR: &str = "\x1b[0m";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<ReleaseAsset>,
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UpdateOutcome {
    UpToDate { current: String },
    Updated { from: String, to: String },
}

pub(crate) fn run_update() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("resolve current executable: {e}"))?;
    let endpoint = std::env::var(UPDATE_URL_ENV)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| LATEST_RELEASE_URL.to_string());
    let current = env!("CARGO_PKG_VERSION");
    run_update_with(&endpoint, &exe, current)?;
    Ok(())
}

pub(crate) fn run_update_with(
    release_api_url: &str,
    exe_path: &Path,
    current_version: &str,
) -> Result<UpdateOutcome, String> {
    let colors = colors_enabled();
    if colors {
        enable_ansi();
    }

    println!("Current version: {current_version}");

    let mut client = HttpClient::new();
    let api_url =
        Url::parse(release_api_url).map_err(|e| format!("invalid update URL: {e}"))?;
    let user_agent = format!("mc-mod-metadata-exporter/{current_version}");
    let body = get_bytes(
        &mut client,
        &api_url,
        &[
            ("User-Agent", user_agent.as_str()),
            ("Accept", "application/vnd.github+json"),
        ],
    )
    .map_err(|e| format!("fetch latest release: {e}"))?;
    let release: Release =
        serde_json::from_slice(&body).map_err(|e| format!("parse latest release: {e}"))?;

    let tag = release.tag_name.as_str();
    let latest = tag
        .strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(tag)
        .to_string();
    if compare_versions(&latest, current_version) != Ordering::Greater {
        println!("Already up to date.");
        return Ok(UpdateOutcome::UpToDate {
            current: current_version.to_string(),
        });
    }
    println!(
        "{}",
        paint(
            colors,
            HIGHLIGHT_COLOR,
            &format!("New version available: {latest}")
        )
    );

    let exe_asset = find_asset(&release, ASSET_NAME)?;
    let checksums_asset = find_asset(&release, CHECKSUMS_NAME)?;
    let exe_url = asset_url(exe_asset)?;
    let checksums_url = asset_url(checksums_asset)?;
    let checksums = get_bytes(
        &mut client,
        &checksums_url,
        &[("User-Agent", user_agent.as_str())],
    )
    .map_err(|e| format!("fetch {CHECKSUMS_NAME}: {e}"))?;
    let checksums_text = String::from_utf8(checksums)
        .map_err(|e| format!("parse {CHECKSUMS_NAME}: {e}"))?;
    let expected = expected_sha256(&checksums_text, ASSET_NAME)
        .ok_or_else(|| format!("{CHECKSUMS_NAME} has no checksum for {ASSET_NAME}"))?;

    println!("{}", downloading_line(exe_asset.size));
    let binary = get_bytes(
        &mut client,
        &exe_url,
        &[("User-Agent", user_agent.as_str())],
    )
    .map_err(|e| format!("download {ASSET_NAME}: {e}"))?;
    let actual = sha256_hex(&binary);
    if actual != expected {
        return Err(format!(
            "checksum mismatch for {ASSET_NAME}: expected {expected}, got {actual}"
        ));
    }
    println!("Verified sha256:{actual}");

    println!("Installing update...");
    install_binary(exe_path, &binary)?;
    println!();
    println!(
        "{}",
        paint(
            colors,
            SUCCESS_COLOR,
            &format!("✔ Updated to {latest} at {}", exe_path.display())
        )
    );
    Ok(UpdateOutcome::Updated {
        from: current_version.to_string(),
        to: latest,
    })
}

fn colors_enabled() -> bool {
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

pub(crate) fn paint(enabled: bool, color: &str, text: &str) -> String {
    if enabled {
        format!("{color}{text}{RESET_COLOR}")
    } else {
        text.to_string()
    }
}

pub(crate) fn downloading_line(size: Option<u64>) -> String {
    match size {
        Some(size) if size > 0 => format!(
            "Downloading {ASSET_NAME} ({:.1}MB)…",
            size as f64 / (1024.0 * 1024.0)
        ),
        _ => format!("Downloading {ASSET_NAME}…"),
    }
}

#[cfg(windows)]
fn enable_ansi() {
    type Handle = *mut std::ffi::c_void;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(std_handle: u32) -> Handle;
        fn GetConsoleMode(handle: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: Handle, mode: u32) -> i32;
    }

    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0u32;
        if GetConsoleMode(handle, &mut mode) != 0 {
            let _ = SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}

#[cfg(not(windows))]
fn enable_ansi() {}

fn find_asset<'a>(release: &'a Release, name: &str) -> Result<&'a ReleaseAsset, String> {
    release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .ok_or_else(|| format!("release {} has no {name} asset", release.tag_name))
}

fn asset_url(asset: &ReleaseAsset) -> Result<Url, String> {
    Url::parse(&asset.browser_download_url)
        .map_err(|e| format!("invalid URL for {}: {e}", asset.name))
}

pub(crate) fn compare_versions(a: &str, b: &str) -> Ordering {
    let (a_core, a_pre) = split_version(a);
    let (b_core, b_pre) = split_version(b);
    let max_len = a_core.len().max(b_core.len());
    for index in 0..max_len {
        let a_part = a_core.get(index).copied().unwrap_or(0);
        let b_part = b_core.get(index).copied().unwrap_or(0);
        if a_part != b_part {
            return a_part.cmp(&b_part);
        }
    }
    match (a_pre, b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => compare_prerelease(a, b),
    }
}

fn split_version(raw: &str) -> (Vec<u64>, Option<&str>) {
    let trimmed = raw
        .strip_prefix('v')
        .or_else(|| raw.strip_prefix('V'))
        .unwrap_or(raw);
    let without_build = trimmed
        .split_once('+')
        .map_or(trimmed, |(core, _)| core);
    let (core, pre) = match without_build.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (without_build, None),
    };
    let parts = core
        .split('.')
        .map(|part| {
            let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u64>().unwrap_or(0)
        })
        .collect();
    (parts, pre)
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let a_parts: Vec<&str> = a.split('.').collect();
    let b_parts: Vec<&str> = b.split('.').collect();
    for (a_part, b_part) in a_parts.iter().zip(b_parts.iter()) {
        let ord = match (a_part.parse::<u64>(), b_part.parse::<u64>()) {
            (Ok(a_num), Ok(b_num)) => a_num.cmp(&b_num),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => a_part.cmp(b_part),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a_parts.len().cmp(&b_parts.len())
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn expected_sha256(checksums: &str, asset_name: &str) -> Option<String> {
    for line in checksums.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let name = name.trim_start_matches('*');
        if name == asset_name
            && hash.len() == 64
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> Result<PathBuf, String> {
    let name = path
        .file_name()
        .ok_or_else(|| format!("invalid executable path: {}", path.display()))?;
    let mut new_name = OsString::from(name);
    new_name.push(suffix);
    Ok(path.with_file_name(new_name))
}

pub(crate) fn install_binary(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let new_path = sibling_with_suffix(target, ".new")?;
    let old_path = sibling_with_suffix(target, ".old")?;

    let write_result = (|| -> Result<(), String> {
        let mut file = File::create(&new_path)
            .map_err(|e| format!("create {}: {e}", new_path.display()))?;
        file.write_all(bytes)
            .map_err(|e| format!("write {}: {e}", new_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("sync {}: {e}", new_path.display()))?;
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = fs::remove_file(&new_path);
        return Err(e);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(target) {
            let _ = fs::set_permissions(
                &new_path,
                fs::Permissions::from_mode(meta.permissions().mode()),
            );
        }
    }

    let _ = fs::remove_file(&old_path);
    if let Err(e) = fs::rename(target, &old_path) {
        let _ = fs::remove_file(&new_path);
        return Err(format!("move current executable aside: {e}"));
    }
    if let Err(e) = fs::rename(&new_path, target) {
        let _ = fs::rename(&old_path, target);
        let _ = fs::remove_file(&new_path);
        return Err(format!("install new executable: {e}"));
    }
    let _ = fs::remove_file(&old_path);
    Ok(())
}
