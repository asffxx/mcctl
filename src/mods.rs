//! Mod management: metadata from jar manifests, duplicate detection,
//! enable/disable by renaming, and modpack manifest assistance.
use crate::config::Config;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

/// Suffix Minecraft ignores, so a renamed jar is simply not loaded.
pub const DISABLED: &str = ".disabled";

#[derive(Debug, Clone, Default)]
pub struct ModInfo {
    /// File name on disk, including `.jar` or `.jar.disabled`.
    pub file: String,
    /// Mod id from the jar metadata (file stem when unknown).
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub size: u64,
    /// Other files carrying the same mod id.
    pub duplicates: Vec<String>,
    /// Lowercased "name id version" for allocation-free search matching.
    haystack: String,
}

/// Incremental substring filter over the mod list. Every keystroke that only
/// narrows the query re-checks the previous matches instead of the whole list,
/// and matching is a plain `contains` over pre-lowercased text (no per-row
/// allocation).
#[derive(Default)]
pub struct ModFilter {
    query: String,
    matches: Vec<usize>,
}

impl ModFilter {
    pub fn update(&mut self, query: &str, mods: &[ModInfo]) {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            self.query.clear();
            if self.matches.len() != mods.len() {
                self.matches = (0..mods.len()).collect();
            }
            return;
        }
        if query == self.query {
            return;
        }
        let previous = std::mem::take(&mut self.matches);
        let candidates: Vec<usize> = if self.query.is_empty() || !query.starts_with(&self.query) {
            (0..mods.len()).collect()
        } else {
            previous
        };
        self.matches = candidates
            .into_iter()
            .filter(|&i| mods[i].haystack.contains(&query))
            .collect();
        self.query = query;
    }

    /// Matching mod indexes in list order.
    pub fn indices(&self) -> &[usize] {
        &self.matches
    }
}

#[derive(Debug, Clone, Default)]
pub struct ModScan {
    pub mods: Vec<ModInfo>,
    pub error: Option<String>,
}

impl ModScan {
    pub fn enabled(&self) -> usize {
        self.mods.iter().filter(|m| m.enabled).count()
    }

    /// Mod ids installed more than once (two versions of the same mod).
    pub fn duplicate_groups(&self) -> Vec<(String, Vec<String>)> {
        let mut by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for m in &self.mods {
            if !m.id.is_empty() {
                by_id.entry(m.id.clone()).or_default().push(m.file.clone());
            }
        }
        by_id
            .into_iter()
            .filter(|(_, files)| files.len() > 1)
            .collect()
    }
}

#[derive(Debug, Clone, Default)]
struct ModMeta {
    id: String,
    name: String,
    version: String,
}

/// Read one entry out of a jar, refusing huge entries.
fn read_entry<F: std::io::Read + std::io::Seek>(
    zip: &mut zip::ZipArchive<F>,
    name: &str,
) -> Option<String> {
    let mut entry = zip.by_name(name).ok()?;
    if entry.size() > 1024 * 1024 {
        return None;
    }
    let mut text = String::new();
    entry.read_to_string(&mut text).ok()?;
    Some(text)
}

fn clean_version(value: &str) -> Option<String> {
    let v = value.trim();
    // Forge templates like ${file.jarVersion} are resolved at runtime.
    if v.is_empty() || v.contains("${") {
        None
    } else {
        Some(v.to_string())
    }
}

/// Best-effort TOML read of the first `[[mods]]` block (no TOML dependency).
fn parse_mods_toml(text: &str) -> Option<(String, String, String)> {
    let mut in_mods = false;
    let (mut id, mut version, mut name) = (String::new(), String::new(), String::new());
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_mods = line == "[[mods]]";
            if !in_mods && !id.is_empty() {
                break;
            }
            continue;
        }
        if !in_mods {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"').to_string();
        match key.trim() {
            "modId" => id = value,
            "version" => version = value,
            "displayName" => name = value,
            _ => {}
        }
    }
    if id.is_empty() {
        None
    } else {
        Some((id, version, name))
    }
}

fn from_entry(value: &serde_json::Value) -> Option<ModMeta> {
    let id = value.get("id")?.as_str()?.to_string();
    let name = value
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(&id)
        .to_string();
    // `name` is owned now, so `id` can move into the result.
    let version = clean_version(value.get("version")?.as_str()?).unwrap_or_default();
    Some(ModMeta { id, name, version })
}

fn metadata(path: &Path) -> Option<ModMeta> {
    let file = std::fs::File::open(path).ok()?;
    let mut zip = zip::ZipArchive::new(file).ok()?;
    // Fabric
    if let Some(text) = read_entry(&mut zip, "fabric.mod.json")
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(meta) = from_entry(&value)
    {
        return Some(meta);
    }
    // Quilt
    if let Some(text) = read_entry(&mut zip, "quilt.mod.json")
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(loader) = value.get("quilt_loader")
    {
        let mut meta = from_entry(loader)?;
        if let Some(name) = loader
            .get("metadata")
            .and_then(|m| m.get("name"))
            .and_then(|n| n.as_str())
        {
            meta.name = name.to_string();
        }
        return Some(meta);
    }
    // Forge / NeoForge
    for entry in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        if let Some(text) = read_entry(&mut zip, entry)
            && let Some((id, version, name)) = parse_mods_toml(&text)
        {
            let name = if name.is_empty() { id.clone() } else { name };
            return Some(ModMeta {
                id,
                name,
                version: clean_version(&version).unwrap_or_default(),
            });
        }
    }
    // Legacy Forge
    if let Some(text) = read_entry(&mut zip, "mcmod.info")
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
    {
        let first = value
            .as_array()
            .and_then(|a| a.first())
            .or_else(|| value.get("modList").and_then(|l| l.as_array())?.first());
        if let Some(first) = first
            && let Some(id) = first.get("modid").and_then(|v| v.as_str())
        {
            return Some(ModMeta {
                id: id.to_string(),
                name: first
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(id)
                    .to_string(),
                version: first
                    .get("version")
                    .and_then(|v| v.as_str())
                    .and_then(clean_version)
                    .unwrap_or_default(),
            });
        }
    }
    None
}

/// Fall back to `name-version.jar` naming when the jar has no metadata.
fn from_file_name(jar_name: &str) -> ModMeta {
    let stem = jar_name.strip_suffix(".jar").unwrap_or(jar_name);
    let mut parts: Vec<&str> = stem.split('-').collect();
    let version = parts
        .iter()
        .rposition(|p| p.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(|i| parts.split_off(i).join("-"))
        .unwrap_or_default();
    let name = parts.join("-");
    let name = if name.is_empty() {
        stem.to_string()
    } else {
        name
    };
    ModMeta {
        id: name.to_lowercase().replace([' ', '_'], "-"),
        name,
        version: if version.is_empty() {
            "?".into()
        } else {
            version
        },
    }
}

pub fn scan(cfg: &Config) -> ModScan {
    let dir = cfg.sp(&["mods"]);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ModScan::default();
        }
        Err(e) => {
            return ModScan {
                error: Some(format!("read {}: {}", dir.display(), e)),
                ..Default::default()
            };
        }
    };
    let mut mods = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file = entry.file_name().to_string_lossy().into_owned();
        let (enabled, jar_name) = if let Some(stem) = file.strip_suffix(DISABLED) {
            (false, stem.to_string())
        } else if file.ends_with(".jar") {
            (true, file.clone())
        } else {
            continue;
        };
        let meta = metadata(&path).unwrap_or_else(|| from_file_name(&jar_name));
        let version = if meta.version.is_empty() {
            from_file_name(&jar_name).version
        } else {
            meta.version
        };
        let haystack = format!(
            "{} {} {} {}",
            meta.name.to_lowercase(),
            meta.id.to_lowercase(),
            version.to_lowercase(),
            file.to_lowercase()
        );
        mods.push(ModInfo {
            file,
            id: meta.id,
            name: meta.name,
            version,
            enabled,
            size: entry.metadata().map(|m| m.len()).unwrap_or(0),
            duplicates: Vec::new(),
            haystack,
        });
    }
    // Enabled first so the Mods view can split them into two sections while
    // the flat row index still maps onto this list.
    mods.sort_by(|a, b| {
        b.enabled
            .cmp(&a.enabled)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.file.cmp(&b.file))
    });
    let mut scan = ModScan { mods, error: None };
    for (id, files) in scan.duplicate_groups() {
        for m in scan.mods.iter_mut().filter(|m| m.id == id) {
            m.duplicates = files.iter().filter(|f| **f != m.file).cloned().collect();
        }
    }
    scan
}

/// Enable or disable a mod by renaming it. Returns the new file name.
pub fn set_enabled(cfg: &Config, file: &str, enabled: bool) -> Result<String, String> {
    let dir = cfg.sp(&["mods"]);
    let from = dir.join(file);
    if !from.is_file() {
        return Err(format!("mod not found: {}", file));
    }
    let to_name = if enabled {
        file.strip_suffix(DISABLED)
            .ok_or_else(|| format!("{} is already enabled", file))?
            .to_string()
    } else {
        if file.ends_with(DISABLED) {
            return Err(format!("{} is already disabled", file));
        }
        format!("{}{}", file, DISABLED)
    };
    let to = dir.join(&to_name);
    if to.exists() {
        return Err(format!("{} already exists", to_name));
    }
    std::fs::rename(&from, &to).map_err(|e| format!("rename {}: {}", file, e))?;
    Ok(to_name)
}

pub fn delete(cfg: &Config, file: &str) -> Result<(), String> {
    let path = cfg.sp(&["mods", file]);
    std::fs::remove_file(&path).map_err(|e| format!("delete {}: {}", file, e))
}

/// A modpack manifest found in the server folder.
#[derive(Debug, Clone, Default)]
pub struct Modpack {
    pub name: String,
    pub version: String,
    pub source: String,
    /// Files the pack expects, relative to the server root (`mods/foo.jar`).
    pub expected: Vec<String>,
}

pub fn modpack(cfg: &Config) -> Option<Modpack> {
    if let Ok(text) = std::fs::read_to_string(cfg.sp(&["modrinth.index.json"]))
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
    {
        let expected = value
            .get("files")
            .and_then(|f| f.as_array())
            .map(|files| {
                files
                    .iter()
                    .filter_map(|f| f.get("path").and_then(|p| p.as_str()))
                    .filter(|p| p.starts_with("mods/"))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        return Some(Modpack {
            name: value
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Modrinth pack")
                .to_string(),
            version: value
                .get("versionId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            source: "modrinth".into(),
            expected,
        });
    }
    if let Ok(text) = std::fs::read_to_string(cfg.sp(&["manifest.json"]))
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
    {
        let count = value
            .get("files")
            .and_then(|f| f.as_array())
            .map(|f| f.len())
            .unwrap_or(0);
        return Some(Modpack {
            name: value
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("CurseForge pack")
                .to_string(),
            version: value
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            // The CurseForge manifest only stores numeric project ids, so the
            // file names cannot be resolved without their API.
            source: format!("curseforge · {} files", count),
            expected: Vec::new(),
        });
    }
    None
}

#[derive(Debug, Clone, Default)]
pub struct ModpackDiff {
    /// Expected mod files that are not installed.
    pub missing: Vec<String>,
    /// Installed jars the pack does not list.
    pub extra: Vec<String>,
}

pub fn modpack_diff(scan: &ModScan, pack: &Modpack) -> ModpackDiff {
    let installed: Vec<&str> = scan.mods.iter().map(|m| m.file.as_str()).collect();
    let expected: Vec<String> = pack
        .expected
        .iter()
        .filter_map(|p| Path::new(p).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    ModpackDiff {
        missing: expected
            .iter()
            .filter(|e| !installed.contains(&e.as_str()))
            .cloned()
            .collect(),
        extra: installed
            .iter()
            .filter(|i| !expected.iter().any(|e| e == *i))
            .map(|s| s.to_string())
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_config(tag: &str) -> Config {
        let dir = std::env::temp_dir().join(format!("mcctl-mods-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        Config {
            server_dir: dir.to_string_lossy().into_owned(),
            backup_dir: dir.join("backups").to_string_lossy().into_owned(),
            ..Default::default()
        }
    }

    fn write_jar(path: &Path, entries: &[(&str, &str)]) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, content) in entries {
            writer
                .start_file(
                    *name,
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn reads_fabric_forge_and_legacy_metadata() {
        let cfg = temp_config("meta");
        let dir = cfg.sp(&["mods"]);
        write_jar(
            &dir.join("fabric-thing-1.2.3.jar"),
            &[(
                "fabric.mod.json",
                r#"{"id":"fabric-thing","name":"Fabric Thing","version":"1.2.3"}"#,
            )],
        );
        write_jar(
            &dir.join("forge-thing-4.5.6.jar"),
            &[(
                "META-INF/mods.toml",
                "modLoader=\"javafml\"\n[[mods]]\nmodId=\"forge_thing\"\nversion=\"4.5.6\"\ndisplayName=\"Forge Thing\"\n",
            )],
        );
        write_jar(
            &dir.join("legacy-7.8.9.jar"),
            &[(
                "mcmod.info",
                r#"[{"modid":"legacy","name":"Legacy","version":"7.8.9"}]"#,
            )],
        );
        let scan = scan(&cfg);
        let find = |file: &str| scan.mods.iter().find(|m| m.file == file).unwrap();
        assert_eq!(find("fabric-thing-1.2.3.jar").id, "fabric-thing");
        assert_eq!(find("forge-thing-4.5.6.jar").version, "4.5.6");
        assert_eq!(find("forge-thing-4.5.6.jar").name, "Forge Thing");
        assert_eq!(find("legacy-7.8.9.jar").id, "legacy");
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn detects_duplicates_and_toggles_without_deleting() {
        let cfg = temp_config("dupes");
        let dir = cfg.sp(&["mods"]);
        let fabric = |v: &str| format!(r#"{{"id":"sodium","version":"{}"}}"#, v);
        write_jar(
            &dir.join("sodium-0.5.11.jar"),
            &[("fabric.mod.json", &fabric("0.5.11"))],
        );
        write_jar(
            &dir.join("sodium-0.5.12.jar"),
            &[("fabric.mod.json", &fabric("0.5.12"))],
        );
        let found = scan(&cfg);
        assert_eq!(found.duplicate_groups().len(), 1);
        assert!(found.mods.iter().all(|m| m.duplicates.len() == 1));

        // Disable by rename; the jar stays on disk.
        let new_name = set_enabled(&cfg, "sodium-0.5.12.jar", false).unwrap();
        assert_eq!(new_name, "sodium-0.5.12.jar.disabled");
        assert!(dir.join(&new_name).is_file());
        let found = scan(&cfg);
        assert_eq!(found.enabled(), 1);
        assert!(found.mods.iter().any(|m| m.file == new_name && !m.enabled));
        // And back.
        set_enabled(&cfg, &new_name, true).unwrap();
        assert_eq!(scan(&cfg).enabled(), 2);
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn filter_narrows_and_rescans() {
        let cfg = temp_config("filter");
        let dir = cfg.sp(&["mods"]);
        write_jar(
            &dir.join("sodium-0.5.11.jar"),
            &[(
                "fabric.mod.json",
                r#"{"id":"sodium","name":"Sodium","version":"0.5.11"}"#,
            )],
        );
        write_jar(
            &dir.join("lithium-0.12.jar"),
            &[(
                "fabric.mod.json",
                r#"{"id":"lithium","name":"Lithium","version":"0.12"}"#,
            )],
        );
        let scanned = scan(&cfg);
        let mut filter = ModFilter::default();
        filter.update("", &scanned.mods);
        assert_eq!(filter.indices().len(), 2);
        // Case-insensitive match on name, id, version or file name.
        filter.update("SOD", &scanned.mods);
        assert_eq!(scanned.mods[filter.indices()[0]].name, "Sodium");
        // Narrowing only re-checks previous matches...
        filter.update("sodium", &scanned.mods);
        assert_eq!(filter.indices().len(), 1);
        // ...while backspacing rescans the full list ("i" appears in both).
        filter.update("i", &scanned.mods);
        assert_eq!(filter.indices().len(), 2);
        filter.update("zzz", &scanned.mods);
        assert!(filter.indices().is_empty());
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn parses_modpack_manifest_and_diffs_installed_mods() {
        let cfg = temp_config("pack");
        std::fs::write(
            cfg.sp(&["modrinth.index.json"]),
            r#"{"name":"Test Pack","versionId":"1.0","files":[
                {"path":"mods/sodium-0.5.11.jar"},
                {"path":"mods/lithium-0.12.jar"},
                {"path":"config/whatever.json"}]}"#,
        )
        .unwrap();
        let dir = cfg.sp(&["mods"]);
        write_jar(
            &dir.join("sodium-0.5.11.jar"),
            &[("fabric.mod.json", r#"{"id":"sodium","version":"0.5.11"}"#)],
        );
        write_jar(
            &dir.join("extra-mod-1.0.jar"),
            &[("fabric.mod.json", r#"{"id":"extra","version":"1.0"}"#)],
        );
        let pack = modpack(&cfg).unwrap();
        assert_eq!(pack.name, "Test Pack");
        assert_eq!(pack.expected.len(), 2);
        let diff = modpack_diff(&scan(&cfg), &pack);
        assert_eq!(diff.missing, vec!["lithium-0.12.jar"]);
        assert_eq!(diff.extra, vec!["extra-mod-1.0.jar"]);
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }
}
