use crate::model::{LoaderHint, RawJarMeta, SideHint};
use serde::Deserialize;
use std::io::{Read, Seek};
#[cfg(test)]
use std::path::Path;
use zip::ZipArchive;

const MAX_META_BYTES: u64 = 2 << 20;

fn non_empty_trimmed(s: Option<&str>) -> Option<String> {
    let trimmed = s?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn read_zip_entry<R: Read + Seek>(archive: &mut ZipArchive<R>, name: &str) -> Option<Vec<u8>> {
    let entry = archive.by_name(name).ok()?;
    let cap = (entry.size().min(MAX_META_BYTES)) as usize;
    let mut out = Vec::with_capacity(cap);
    entry.take(MAX_META_BYTES).read_to_end(&mut out).ok()?;
    Some(out)
}

fn manifest_version<R: Read + Seek>(archive: &mut ZipArchive<R>) -> String {
    let Some(raw) = read_zip_entry(archive, "META-INF/MANIFEST.MF") else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&raw);
    for line in text.split('\n') {
        if let Some(rest) = line.strip_prefix("Implementation-Version:") {
            return rest.trim().to_string();
        }
    }
    String::new()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FabricDoc {
    id: Option<String>,
    name: Option<String>,
    version: Option<String>,
    description: Option<String>,
    environment: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TomlModsDoc {
    client_side_only: bool,
    mods: Vec<TomlModEntry>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TomlModEntry {
    mod_id: String,
    display_name: String,
    version: String,
    description: String,
    display_test: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct QuiltDoc {
    quilt_loader: Option<QuiltLoader>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct QuiltLoader {
    id: Option<String>,
    version: Option<String>,
    metadata: Option<QuiltMetadata>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct QuiltMetadata {
    name: Option<String>,
    description: Option<String>,
}

fn trim_space_quotes(s: &str) -> String {
    s.trim_matches(|c| c == ' ' || c == '"' || c == '\'')
        .to_string()
}

pub(crate) fn extract_jar_meta_from_reader<R: Read + Seek>(reader: R) -> Option<RawJarMeta> {
    let mut archive = ZipArchive::new(reader).ok()?;

    if let Some(raw) = read_zip_entry(&mut archive, "fabric.mod.json") {
        if let Ok(doc) = serde_json::from_slice::<FabricDoc>(&raw) {
            if let Some(id) = doc.id.filter(|s| !s.is_empty()) {
                let side = match doc.environment.as_deref() {
                    Some("server") => SideHint::ServerOnly,
                    Some("client") => SideHint::ClientOnly,
                    _ => SideHint::Unknown,
                };
                return Some(RawJarMeta {
                    loader_hint: LoaderHint::Fabric,
                    mod_id: id,
                    display_name: non_empty_trimmed(doc.name.as_deref()),
                    version: non_empty_trimmed(doc.version.as_deref()),
                    description: non_empty_trimmed(doc.description.as_deref()),
                    side_hint: side,
                });
            }
        }
    }

    for (file_name, loader) in [
        ("META-INF/neoforge.mods.toml", LoaderHint::NeoForge),
        ("META-INF/mods.toml", LoaderHint::Forge),
    ] {
        if let Some(raw) = read_zip_entry(&mut archive, file_name) {
            let parsed = std::str::from_utf8(&raw)
                .ok()
                .and_then(|s| toml::from_str::<TomlModsDoc>(s).ok());
            if let Some(doc) = parsed {
                if let Some(m) = doc.mods.first() {
                    let mut ver = m.version.trim().to_string();
                    if ver.is_empty() || ver == "${file.jarVersion}" {
                        ver = manifest_version(&mut archive);
                    }
                    let side = if doc.client_side_only
                        || matches!(
                            m.display_test.as_str(),
                            "IGNORE_SERVER_VERSION" | "IGNORE_ALL_VERSION" | "NONE"
                        ) {
                        SideHint::ClientOptional
                    } else {
                        SideHint::Unknown
                    };
                    if !m.mod_id.is_empty() {
                        return Some(RawJarMeta {
                            loader_hint: loader,
                            mod_id: m.mod_id.clone(),
                            display_name: non_empty_trimmed(Some(&m.display_name)),
                            version: non_empty_trimmed(Some(&ver)),
                            description: non_empty_trimmed(Some(&m.description)),
                            side_hint: side,
                        });
                    }
                }
            }
        }
    }

    if let Some(raw) = read_zip_entry(&mut archive, "quilt.mod.json") {
        if let Ok(doc) = serde_json::from_slice::<QuiltDoc>(&raw) {
            if let Some(loader) = doc.quilt_loader {
                if let Some(id) = loader.id.filter(|s| !s.is_empty()) {
                    let meta = loader.metadata.unwrap_or_default();
                    return Some(RawJarMeta {
                        loader_hint: LoaderHint::Quilt,
                        mod_id: id,
                        display_name: non_empty_trimmed(meta.name.as_deref()),
                        version: non_empty_trimmed(loader.version.as_deref()),
                        description: non_empty_trimmed(meta.description.as_deref()),
                        side_hint: SideHint::Unknown,
                    });
                }
            }
        }
    }

    for yml in ["paper-plugin.yml", "plugin.yml"] {
        if let Some(raw) = read_zip_entry(&mut archive, yml) {
            let text = String::from_utf8_lossy(&raw);
            let mut name = String::new();
            let mut version = String::new();
            let mut desc = String::new();
            for line in text.split('\n') {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("name:") {
                    name = trim_space_quotes(rest);
                } else if let Some(rest) = trimmed.strip_prefix("version:") {
                    version = trim_space_quotes(rest);
                } else if let Some(rest) = trimmed.strip_prefix("description:") {
                    desc = trim_space_quotes(rest);
                }
            }
            if !name.is_empty() {
                return Some(RawJarMeta {
                    loader_hint: LoaderHint::Paper,
                    mod_id: name.to_lowercase(),
                    display_name: non_empty_trimmed(Some(&name)),
                    version: non_empty_trimmed(Some(&version)),
                    description: non_empty_trimmed(Some(&desc)),
                    side_hint: SideHint::ServerOnly,
                });
            }
        }
    }

    None
}

#[cfg(test)]
pub(crate) fn extract_jar_meta(path: &Path) -> Option<RawJarMeta> {
    let file = std::fs::File::open(path).ok()?;
    extract_jar_meta_from_reader(std::io::BufReader::new(file))
}
