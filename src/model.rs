use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ModKind {
    Mod,
    Plugin,
}

impl ModKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ModKind::Mod => "mod",
            ModKind::Plugin => "plugin",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LoaderHint {
    Fabric,
    NeoForge,
    Forge,
    Quilt,
    Paper,
}

#[derive(
    Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SideHint {
    #[default]
    Unknown,
    ServerOnly,
    ClientOnly,
    ClientOptional,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ServerTarget {
    #[serde(default)]
    pub(crate) server_id: String,
    #[serde(default)]
    pub(crate) mods_dir: Option<PathBuf>,
    #[serde(default)]
    pub(crate) plugins_dir: Option<PathBuf>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Config {
    #[serde(default)]
    pub(crate) endpoint: String,
    #[serde(default)]
    pub(crate) token_env: Option<String>,
    #[serde(default)]
    pub(crate) token: Option<String>,
    #[serde(default)]
    pub(crate) cache_path: Option<PathBuf>,
    #[serde(default)]
    pub(crate) scan_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub(crate) servers: Vec<ServerTarget>,
    #[serde(default)]
    pub(crate) max_partial_batches: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawJarMeta {
    pub(crate) loader_hint: LoaderHint,
    pub(crate) mod_id: String,
    #[serde(default)]
    pub(crate) display_name: Option<String>,
    #[serde(default)]
    pub(crate) version: Option<String>,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) side_hint: SideHint,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawModFile {
    pub(crate) kind: ModKind,
    pub(crate) filename: String,
    pub(crate) size_bytes: i64,
    pub(crate) sha512: String,
    pub(crate) murmur2: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) jar_meta: Option<RawJarMeta>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawInventoryRequest {
    pub(crate) server_id: String,
    pub(crate) inventory_hash: String,
    pub(crate) scanned_at: String,
    pub(crate) mods: Vec<RawModFile>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalCacheEntry {
    pub(crate) size_bytes: i64,
    pub(crate) mtime_unix: i64,
    pub(crate) sha512: String,
    pub(crate) murmur2: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) jar_meta: Option<RawJarMeta>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SyncResponse {
    #[serde(default)]
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) remaining: i64,
}
