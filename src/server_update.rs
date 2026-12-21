//! Safe server updates: check server software and mod updates, preview the
//! changes, test them on a copy, back up the instance and allow rollback.
use crate::backups;
use crate::config::{Config, expand_home};
use crate::core;
use crate::import;
use crate::install;
use crate::mods;
use crate::update;
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
const VANILLA_MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const PAPER_API: &str = "https://api.papermc.io/v2";
const FABRIC_META: &str = "https://meta.fabricmc.net/v2";
const FORGE_PROMOS: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";
const NEOFORGE_META: &str =
    "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml";
const MODRINTH_API: &str = "https://api.modrinth.com/v2";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// `software` or `mod`.
    pub kind: String,
    pub label: String,
    /// Relative destination path inside the server folder.
    pub target: String,
    /// Old file to remove when the file name changes.
    pub remove: Option<String>,
    pub url: String,
    pub from_version: String,
    pub to_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SoftwareStatus {
    pub software: String,
    pub installed: String,
    pub latest: String,
    /// `update available`, `up to date`, `manual update needed`, ...
    pub status: String,
    pub available: bool,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModStatus {
    pub file: String,
    pub name: String,
    pub installed: String,
    pub latest: Option<String>,
    pub status: String,
    pub available: bool,
    pub url: Option<String>,
    pub new_file: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdatePlan {
    pub server: SoftwareStatus,
    pub mods: Vec<ModStatus>,
    pub changes: Vec<FileChange>,
    pub errors: Vec<String>,
    pub checked: String,
}

impl UpdatePlan {
    /// Changes for server software.
    pub fn software_changes(&self) -> usize {
        self.changes.iter().filter(|c| c.kind == "software").count()
    }

    /// Changes for mods.
    pub fn mod_changes(&self) -> usize {
        self.changes.iter().filter(|c| c.kind == "mod").count()
    }

    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateBackup {
    pub name: String,
    pub created: String,
    pub changed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupMeta {
    created: String,
    changed: Vec<String>,
}

// ---- pure response parsers ----

pub fn parse_vanilla_latest_release(json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .pointer("/latest/release")?
        .as_str()
        .map(str::to_string)
}

pub fn parse_paper_latest_version(json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .get("versions")?
        .as_array()?
        .last()?
        .as_str()
        .map(str::to_string)
}

pub fn parse_fabric_latest_game(json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    let list = value.as_array()?;
    for item in list {
        if item.get("stable").and_then(Value::as_bool) == Some(true)
            && let Some(version) = item.get("version").and_then(Value::as_str)
        {
            return Some(version.to_string());
        }
    }
    list.first()?.get("version")?.as_str().map(str::to_string)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModVersion {
    pub version: String,
    pub url: String,
    pub filename: String,
}

pub fn parse_modrinth_search_project(json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .get("hits")?
        .as_array()?
        .first()?
        .get("project_id")?
        .as_str()
        .map(str::to_string)
}

pub fn parse_modrinth_versions(json: &str) -> Option<ModVersion> {
    let value: Value = serde_json::from_str(json).ok()?;
    for item in value.as_array()? {
        let Some(version) = item.get("version_number").and_then(Value::as_str) else {
            continue;
        };
        let Some(files) = item.get("files").and_then(Value::as_array) else {
            continue;
        };
        let file = files
            .iter()
            .find(|f| f.get("primary").and_then(Value::as_bool) == Some(true))
            .or_else(|| files.first());
        let Some(file) = file else { continue };
        let Some(url) = file.get("url").and_then(Value::as_str) else {
            continue;
        };
        let Some(filename) = file.get("filename").and_then(Value::as_str) else {
            continue;
        };
        return Some(ModVersion {
            version: version.to_string(),
            url: url.to_string(),
            filename: filename.to_string(),
        });
    }
    None
}

fn url_encode(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

fn mod_update_available(latest: &str, current: &str) -> bool {
    let latest = latest.trim();
    let current = current.trim();
    if latest.is_empty() {
        return false;
    }
    if current.is_empty() || current == "?" {
        return true;
    }
    let l = latest.trim_start_matches('v');
    let c = current.trim_start_matches('v');
    if l.eq_ignore_ascii_case(c) {
        return false;
    }
    if update::is_newer(l, c) {
        true
    } else if update::is_newer(c, l) {
        false
    } else {
        // Non-semver version schemes: any different version counts as an update.
        true
    }
}

// ---- update checks ----

fn root_jar_with(root_files: &[String], pred: impl Fn(&str) -> bool) -> Option<&str> {
    root_files
        .iter()
        .filter(|name| name.to_ascii_lowercase().ends_with(".jar") && pred(name))
        .map(|s| s.as_str())
        .next()
}

fn paper_installed_build(root_files: &[String]) -> Option<u32> {
    for name in root_files {
        let lower = name.to_ascii_lowercase();
        if !lower.contains("paper") || !lower.ends_with(".jar") {
            continue;
        }
        let stem = lower.trim_end_matches(".jar");
        if let Some(build) = stem.rsplit('-').next()
            && !build.is_empty()
            && build.chars().all(|c| c.is_ascii_digit())
            && let Ok(n) = build.parse::<u32>()
        {
            return Some(n);
        }
    }
    None
}

fn forge_library_version(cfg: &Config, rel: &[&str]) -> Option<String> {
    let dir = cfg.sp(rel);
    let mut versions: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    versions.sort();
    versions.last().cloned()
}

fn check_vanilla(
    det: &import::DetectedServer,
    sd: &mut SoftwareStatus,
    changes: &mut Vec<FileChange>,
    errors: &mut Vec<String>,
) {
    let manifest = match install::http_get(VANILLA_MANIFEST) {
        Ok(text) => text,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    let Some(latest) = parse_vanilla_latest_release(&manifest) else {
        errors.push("Mojang version manifest had no release".into());
        return;
    };
    sd.latest = latest.clone();
    let installed = det.mc_version.clone().unwrap_or_default();
    if !installed.is_empty() && !update::is_newer(&latest, &installed) {
        sd.status = "up to date".into();
        return;
    }
    sd.status = "update available".into();
    sd.available = true;
    let old = root_jar_with(&det.root_files, |n| {
        let lower = n.to_ascii_lowercase();
        lower == "server.jar" || lower.starts_with("minecraft_server")
    })
    .map(str::to_string);
    let target = "server.jar".to_string();
    match install::parse_vanilla_manifest(&manifest, &latest)
        .ok_or_else(|| format!("Minecraft {} is missing from the manifest", latest))
        .and_then(|meta_url| install::http_get(&meta_url))
        .and_then(|meta| {
            install::parse_vanilla_server_url(&meta)
                .ok_or_else(|| format!("Minecraft {} has no server download", latest))
        }) {
        Ok(url) => changes.push(FileChange {
            kind: "software".into(),
            label: "Vanilla".into(),
            target: target.clone(),
            remove: old.filter(|o| o != &target),
            url,
            from_version: installed,
            to_version: latest,
        }),
        Err(e) => errors.push(e),
    }
}

fn check_paper(
    cfg: &Config,
    det: &import::DetectedServer,
    sd: &mut SoftwareStatus,
    changes: &mut Vec<FileChange>,
    errors: &mut Vec<String>,
) {
    let project = match install::http_get(&format!("{}/projects/paper", PAPER_API)) {
        Ok(text) => text,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    let Some(latest_mc) = parse_paper_latest_version(&project) else {
        errors.push("Paper API had no versions".into());
        return;
    };
    let installed_mc = det.mc_version.clone().unwrap_or_default();
    let installed_build = paper_installed_build(&det.root_files);
    // Stay on the newest Minecraft version Paper supports; when already on it,
    // only the build number matters.
    let same_mc = installed_mc == latest_mc;
    if !same_mc && !installed_mc.is_empty() && !update::is_newer(&latest_mc, &installed_mc) {
        sd.latest = latest_mc;
        sd.status = "up to date".into();
        return;
    }
    let builds_json = match install::http_get(&format!(
        "{}/projects/paper/versions/{}",
        PAPER_API, latest_mc
    )) {
        Ok(text) => text,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    let Some(build) = install::parse_paper_builds(&builds_json) else {
        errors.push(format!("Paper has no builds for Minecraft {}", latest_mc));
        return;
    };
    sd.latest = format!("{} (build {})", latest_mc, build);
    if same_mc && installed_build.is_some_and(|b| b >= build) {
        sd.status = "up to date".into();
        return;
    }
    let build_json = match install::http_get(&format!(
        "{}/projects/paper/versions/{}/builds/{}",
        PAPER_API, latest_mc, build
    )) {
        Ok(text) => text,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    let Some(file) = install::parse_paper_download(&build_json) else {
        errors.push(format!("Paper build {} has no download", build));
        return;
    };
    let url = format!(
        "{}/projects/paper/versions/{}/builds/{}/downloads/{}",
        PAPER_API, latest_mc, build, file
    );
    let old = root_jar_with(&det.root_files, |n| {
        n.to_ascii_lowercase().contains("paper")
    })
    .map(str::to_string);
    let target = "paper.jar".to_string();
    sd.status = "update available".into();
    sd.available = true;
    sd.note = match installed_build {
        Some(b) if same_mc => format!("build {} -> {}", b, build),
        _ => format!("{} -> {} (build {})", installed_mc, latest_mc, build),
    };
    changes.push(FileChange {
        kind: "software".into(),
        label: "Paper".into(),
        target: target.clone(),
        remove: old.filter(|o| o != &target),
        url,
        from_version: if same_mc {
            format!("{} build {}", installed_mc, installed_build.unwrap_or(0))
        } else {
            installed_mc
        },
        to_version: format!("{} build {}", latest_mc, build),
    });
    let _ = cfg;
}

fn check_fabric(
    det: &import::DetectedServer,
    sd: &mut SoftwareStatus,
    changes: &mut Vec<FileChange>,
    errors: &mut Vec<String>,
) {
    let games = match install::http_get(&format!("{}/versions/game", FABRIC_META)) {
        Ok(text) => text,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    let Some(latest_mc) = parse_fabric_latest_game(&games) else {
        errors.push("Fabric meta had no game versions".into());
        return;
    };
    sd.latest = latest_mc.clone();
    let installed = det.mc_version.clone().unwrap_or_default();
    if !installed.is_empty() && !update::is_newer(&latest_mc, &installed) {
        sd.status = "up to date".into();
        return;
    }
    let resolved = install::http_get(&format!("{}/versions/loader/{}", FABRIC_META, latest_mc))
        .and_then(|loader_json| {
            let loader = install::parse_fabric_loader(&loader_json)
                .ok_or_else(|| format!("Fabric has no loader for Minecraft {}", latest_mc))?;
            let installer_json = install::http_get(&format!("{}/versions/installer", FABRIC_META))?;
            let installer = install::parse_fabric_installer(&installer_json)
                .ok_or_else(|| "Fabric has no installer version".to_string())?;
            Ok(format!(
                "{}/versions/loader/{}/{}/{}/server/jar",
                FABRIC_META, latest_mc, loader, installer
            ))
        });
    match resolved {
        Ok(url) => {
            let old = root_jar_with(&det.root_files, |n| {
                n.to_ascii_lowercase().starts_with("fabric-server-launch")
            })
            .map(str::to_string);
            let target = "fabric-server-launch.jar".to_string();
            sd.status = "update available".into();
            sd.available = true;
            changes.push(FileChange {
                kind: "software".into(),
                label: "Fabric".into(),
                target: target.clone(),
                remove: old.filter(|o| o != &target),
                url,
                from_version: installed,
                to_version: latest_mc,
            });
        }
        Err(e) => errors.push(e),
    }
}

fn check_forge(
    cfg: &Config,
    det: &import::DetectedServer,
    sd: &mut SoftwareStatus,
    errors: &mut Vec<String>,
) {
    let mc = det.mc_version.clone().unwrap_or_default();
    if mc.is_empty() {
        errors.push("could not determine the installed Forge Minecraft version".into());
        return;
    }
    let promos = match install::http_get(FORGE_PROMOS) {
        Ok(text) => text,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    let Some(latest) = install::parse_forge_promo(&promos, &mc) else {
        errors.push(format!("Forge has no build listed for Minecraft {}", mc));
        return;
    };
    let installed = forge_library_version(cfg, &["libraries", "net", "minecraftforge", "forge"])
        .and_then(|v| v.strip_prefix(&format!("{}-", mc)).map(str::to_string))
        .unwrap_or_default();
    sd.latest = format!("{} ({})", mc, latest);
    if !installed.is_empty() && (installed == latest || !mod_update_available(&latest, &installed))
    {
        sd.status = "up to date".into();
        return;
    }
    sd.status = "update available".into();
    sd.available = true;
    sd.note = "Forge installer updates: re-run the Installer into the same folder".into();
}

fn check_neoforge(
    cfg: &Config,
    det: &import::DetectedServer,
    sd: &mut SoftwareStatus,
    errors: &mut Vec<String>,
) {
    let mc = det.mc_version.clone().unwrap_or_default();
    if mc.is_empty() {
        errors.push("could not determine the installed NeoForge Minecraft version".into());
        return;
    }
    let xml = match install::http_get(NEOFORGE_META) {
        Ok(text) => text,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    let Some(latest) = install::parse_neoforge_version(&xml, &mc) else {
        errors.push(format!("NeoForge has no build listed for Minecraft {}", mc));
        return;
    };
    let installed = forge_library_version(cfg, &["libraries", "net", "neoforged", "neoforge"])
        .unwrap_or_default();
    sd.latest = format!("{} ({})", mc, latest);
    if !installed.is_empty() && (installed == latest || !mod_update_available(&latest, &installed))
    {
        sd.status = "up to date".into();
        return;
    }
    sd.status = "update available".into();
    sd.available = true;
    sd.note = "NeoForge installer updates: re-run the Installer into the same folder".into();
}

fn mod_loader(software: &str) -> Option<&'static str> {
    match software {
        "Fabric" => Some("fabric"),
        "Forge" => Some("forge"),
        "NeoForge" => Some("neoforge"),
        "Quilt" => Some("quilt"),
        _ => None,
    }
}

fn check_mods(cfg: &Config, plan: &mut UpdatePlan, mc_version: Option<&str>) {
    if !plan.server.software.is_empty()
        && !matches!(
            plan.server.software.as_str(),
            "Fabric" | "Forge" | "NeoForge" | "Quilt" | "Unknown"
        )
    {
        return;
    }
    let scan = mods::scan(cfg);
    let loader = mod_loader(&plan.server.software);
    let mut consecutive_failures = 0usize;
    for mod_info in scan.mods {
        if consecutive_failures >= 2 {
            plan.mods.push(ModStatus {
                file: mod_info.file,
                name: mod_info.name,
                installed: mod_info.version,
                latest: None,
                status: "not checked (network unavailable)".into(),
                available: false,
                url: None,
                new_file: None,
            });
            continue;
        }
        let query = if mod_info.id.starts_with("http") || mod_info.id.contains('/') {
            mod_info.name.clone()
        } else {
            mod_info.id.clone()
        };
        let search = install::http_get(&format!(
            "{}/search?query={}&limit=1",
            MODRINTH_API,
            url_encode(&query)
        ));
        let project_id = match search {
            Ok(text) => parse_modrinth_search_project(&text),
            Err(_) => None,
        };
        let Some(project_id) = project_id else {
            consecutive_failures += 1;
            plan.mods.push(ModStatus {
                file: mod_info.file,
                name: mod_info.name,
                installed: mod_info.version,
                latest: None,
                status: "not found on Modrinth".into(),
                available: false,
                url: None,
                new_file: None,
            });
            continue;
        };
        consecutive_failures = 0;
        let mut params: Vec<String> = Vec::new();
        if let Some(loader) = loader {
            params.push(format!(
                "loaders={}",
                url_encode(&format!("[\"{}\"]", loader))
            ));
        }
        if let Some(mc) = mc_version {
            params.push(format!(
                "game_versions={}",
                url_encode(&format!("[\"{}\"]", mc))
            ));
        }
        let mut url = format!("{}/project/{}/version", MODRINTH_API, project_id);
        if !params.is_empty() {
            url.push('?');
            url.push_str(&params.join("&"));
        }
        match install::http_get(&url) {
            Ok(body) => match parse_modrinth_versions(&body) {
                Some(version) => {
                    let available = mod_update_available(&version.version, &mod_info.version);
                    let disabled = mod_info.file.ends_with(".disabled");
                    let mut target_name = version.filename.clone();
                    if disabled && !target_name.ends_with(".disabled") {
                        target_name.push_str(".disabled");
                    }
                    let target = format!("mods/{}", target_name);
                    let old = format!("mods/{}", mod_info.file);
                    if available {
                        plan.changes.push(FileChange {
                            kind: "mod".into(),
                            label: mod_info.name.clone(),
                            target: target.clone(),
                            remove: (old != target).then_some(old.clone()),
                            url: version.url.clone(),
                            from_version: mod_info.version.clone(),
                            to_version: version.version.clone(),
                        });
                    }
                    plan.mods.push(ModStatus {
                        file: mod_info.file,
                        name: mod_info.name,
                        installed: mod_info.version,
                        latest: Some(version.version),
                        status: if available {
                            "update available".into()
                        } else {
                            "up to date".into()
                        },
                        available,
                        url: Some(version.url),
                        new_file: available.then_some(target),
                    });
                }
                None => {
                    plan.mods.push(ModStatus {
                        file: mod_info.file,
                        name: mod_info.name,
                        installed: mod_info.version,
                        latest: None,
                        status: "no compatible version found".into(),
                        available: false,
                        url: None,
                        new_file: None,
                    });
                }
            },
            Err(e) => {
                consecutive_failures += 1;
                plan.mods.push(ModStatus {
                    file: mod_info.file,
                    name: mod_info.name,
                    installed: mod_info.version,
                    latest: None,
                    status: format!("check failed: {}", e),
                    available: false,
                    url: None,
                    new_file: None,
                });
            }
        }
    }
}

/// Check for server software and mod updates. Network errors are collected in
/// `plan.errors` instead of aborting the whole check.
pub fn check(cfg: &Config) -> UpdatePlan {
    let detected = import::detect(cfg);
    let mut plan = UpdatePlan {
        checked: Local::now().format("%Y-%m-%d %H:%M").to_string(),
        ..Default::default()
    };
    plan.server.software = if detected.software.is_empty() {
        "Unknown".into()
    } else {
        detected.software.clone()
    };
    plan.server.installed = detected
        .mc_version
        .clone()
        .unwrap_or_else(|| "unknown".into());
    let mut errors = Vec::new();
    match detected.software.as_str() {
        "Vanilla" => check_vanilla(&detected, &mut plan.server, &mut plan.changes, &mut errors),
        "Paper" => check_paper(
            cfg,
            &detected,
            &mut plan.server,
            &mut plan.changes,
            &mut errors,
        ),
        "Fabric" => check_fabric(&detected, &mut plan.server, &mut plan.changes, &mut errors),
        "Forge" => check_forge(cfg, &detected, &mut plan.server, &mut errors),
        "NeoForge" => check_neoforge(cfg, &detected, &mut plan.server, &mut errors),
        "Purpur" => {
            plan.server.status = "manual update needed".into();
            plan.server.note =
                "Purpur has no stable update API; download the latest build from purpurmc.org"
                    .into();
        }
        "Spigot" => {
            plan.server.status = "manual update needed".into();
            plan.server.note = "Spigot builds require BuildTools; update from spigotmc.org".into();
        }
        _ => {
            plan.server.status = "could not detect server software".into();
            errors.push(format!(
                "could not detect server software in {}",
                expand_home(&cfg.server_dir).display()
            ));
        }
    }
    check_mods(cfg, &mut plan, detected.mc_version.as_deref());
    if plan.mods.is_empty() && plan.server.status.is_empty() {
        plan.server.status = "checked".into();
    }
    plan.errors = errors;
    plan
}

// ---- safe apply, test copy and rollback ----

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize(path)
    } else {
        std::env::current_dir()
            .map(|cwd| normalize(&cwd.join(path)))
            .unwrap_or_else(|_| normalize(path))
    }
}

fn validate_rel(rel: &str) -> Result<(), String> {
    let trimmed = rel.trim();
    if trimmed.is_empty() {
        return Err("empty update path".into());
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(format!("unsafe update path: {}", trimmed));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            _ => return Err(format!("unsafe update path: {}", trimmed)),
        }
    }
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path, skip: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("create {}: {}", dst.display(), e))?;
    let entries =
        std::fs::read_dir(src).map_err(|e| format!("read folder {}: {}", src.display(), e))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read folder {}: {}", src.display(), e))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".mcctl-") || name.ends_with(".mcctl-update-test") {
            continue;
        }
        let abs = absolute(&path);
        if abs == skip || abs.starts_with(skip) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("inspect {}: {}", path.display(), e))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let dest = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_tree(&path, &dest, skip)?;
        } else if meta.is_file() {
            std::fs::copy(&path, &dest)
                .map_err(|e| format!("copy {} to {}: {}", path.display(), dest.display(), e))?;
        }
    }
    Ok(())
}

fn update_backups_dir(cfg: &Config) -> PathBuf {
    backups::root(cfg).join("updates")
}

fn changed_paths(changes: &[FileChange]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for change in changes {
        set.insert(change.target.clone());
        if let Some(remove) = &change.remove {
            set.insert(remove.clone());
        }
    }
    set.into_iter().collect()
}

fn create_instance_backup(cfg: &Config, changed: &[String]) -> Result<UpdateBackup, String> {
    let live = absolute(&expand_home(&cfg.server_dir));
    if !live.is_dir() {
        return Err(format!("server folder not found: {}", live.display()));
    }
    let root = absolute(&backups::root(cfg)).join("updates");
    std::fs::create_dir_all(&root).map_err(|e| format!("create {}: {}", root.display(), e))?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let base = format!("update-{}", stamp);
    let mut name = base.clone();
    let mut n = 2;
    while root.join(&name).exists() {
        name = format!("{}-{}", base, n);
        n += 1;
    }
    let tmp = root.join(format!(".{}.tmp-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let created = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let write = (|| -> Result<(), String> {
        std::fs::create_dir_all(&tmp).map_err(|e| format!("create {}: {}", tmp.display(), e))?;
        copy_tree(&live, &tmp.join("instance"), &absolute(&backups::root(cfg)))?;
        let meta = BackupMeta {
            created: created.clone(),
            changed: changed.to_vec(),
        };
        let text = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
        std::fs::write(tmp.join("meta.json"), text + "\n")
            .map_err(|e| format!("write backup metadata: {}", e))?;
        Ok(())
    })();
    if let Err(e) = write {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!("backup failed: {}", e));
    }
    if let Err(e) = std::fs::rename(&tmp, root.join(&name)) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!("publish backup {}: {}", name, e));
    }
    Ok(UpdateBackup {
        name,
        created,
        changed: changed.len(),
    })
}

/// Pre-update instance backups, newest first.
pub fn list_update_backups(cfg: &Config) -> Vec<UpdateBackup> {
    let root = update_backups_dir(cfg);
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<UpdateBackup> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let text = std::fs::read_to_string(e.path().join("meta.json")).ok()?;
            let meta: BackupMeta = serde_json::from_str(&text).ok()?;
            Some(UpdateBackup {
                name,
                created: meta.created,
                changed: meta.changed.len(),
            })
        })
        .collect();
    out.sort_by(|a, b| b.name.cmp(&a.name));
    out
}

fn curl_fetch(url: &str, dest: &Path) -> Result<(), String> {
    if let Some(path) = url.strip_prefix("file://") {
        return std::fs::copy(path, dest)
            .map(|_| ())
            .map_err(|e| format!("copy {}: {}", path, e));
    }
    let out = Command::new("curl")
        .args(["-fsSL", "--retry", "2", "-m", "300", "-o"])
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("curl is not available: {}", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("download failed: {}", url)
        } else {
            format!("download failed: {}", err)
        });
    }
    Ok(())
}

fn validate_download(path: &Path, change: &FileChange) -> Result<(), String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("downloaded {} is missing: {}", change.label, e))?;
    if meta.len() == 0 {
        return Err(format!("downloaded {} is empty", change.label));
    }
    if change.target.to_ascii_lowercase().ends_with(".jar") {
        let file = std::fs::File::open(path)
            .map_err(|e| format!("open downloaded {}: {}", change.label, e))?;
        zip::ZipArchive::new(file)
            .map_err(|e| format!("downloaded {} is not a valid jar: {}", change.label, e))?;
    }
    Ok(())
}

fn apply_to_dir(dir: &Path, staged: &[(FileChange, PathBuf)]) -> Result<(), String> {
    for (change, source) in staged {
        validate_rel(&change.target)?;
        if let Some(remove) = &change.remove {
            validate_rel(remove)?;
        }
        let dst = dir.join(&change.target);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {}", parent.display(), e))?;
        }
        let name = dst
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "update".into());
        let tmp = dst.with_file_name(format!(".{}.mcctl-new-{}", name, std::process::id()));
        std::fs::copy(source, &tmp).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("stage {}: {}", change.target, e)
        })?;
        if dst.exists() {
            let _ = std::fs::remove_file(&dst);
        }
        if let Err(e) = std::fs::rename(&tmp, &dst) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("replace {}: {}", change.target, e));
        }
        if let Some(remove) = &change.remove {
            let old = dir.join(remove);
            if old != dst && old.is_file() {
                let _ = std::fs::remove_file(&old);
            }
        }
    }
    Ok(())
}

fn verify_applied(dir: &Path, staged: &[(FileChange, PathBuf)]) -> Result<(), String> {
    for (change, source) in staged {
        let dst = dir.join(&change.target);
        let got = std::fs::metadata(&dst).map_err(|e| {
            format!(
                "missing updated {} at {}: {}",
                change.label,
                dst.display(),
                e
            )
        })?;
        let want = std::fs::metadata(source).map_err(|e| e.to_string())?;
        if got.len() != want.len() {
            return Err(format!(
                "{} size mismatch: {} != {}",
                change.label,
                got.len(),
                want.len()
            ));
        }
        if change.target.to_ascii_lowercase().ends_with(".jar") {
            let file = std::fs::File::open(&dst)
                .map_err(|e| format!("open updated {}: {}", change.label, e))?;
            zip::ZipArchive::new(file)
                .map_err(|e| format!("updated {} is not a valid jar: {}", change.label, e))?;
        }
        if let Some(remove) = &change.remove {
            let old = dir.join(remove);
            if old != dst && old.exists() {
                return Err(format!("old file was not removed: {}", remove));
            }
        }
    }
    Ok(())
}

fn test_copy_dir(live: &Path) -> Result<PathBuf, String> {
    let parent = live
        .parent()
        .ok_or_else(|| format!("server folder has no parent: {}", live.display()))?;
    let name = live
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "server".into());
    Ok(parent.join(format!(".{}.mcctl-update-test", name)))
}

fn scratch_dir(live: &Path) -> Result<PathBuf, String> {
    let parent = live
        .parent()
        .ok_or_else(|| format!("server folder has no parent: {}", live.display()))?;
    let name = live
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "server".into());
    Ok(parent.join(format!(
        ".{}.mcctl-update-files-{}",
        name,
        std::process::id()
    )))
}

fn apply_with<F>(
    cfg: &Config,
    plan: &UpdatePlan,
    test_only: bool,
    fetch: &F,
) -> Result<String, String>
where
    F: Fn(&str, &Path) -> Result<(), String>,
{
    if plan.changes.is_empty() {
        return Err("no updates available to apply".into());
    }
    let live = absolute(&expand_home(&cfg.server_dir));
    if !live.is_dir() {
        return Err(format!("server folder not found: {}", live.display()));
    }
    for change in &plan.changes {
        validate_rel(&change.target)?;
        if let Some(remove) = &change.remove {
            validate_rel(remove)?;
        }
    }
    let test_dir = test_copy_dir(&live)?;
    let scratch = scratch_dir(&live)?;
    let result = (|| -> Result<String, String> {
        let _ = std::fs::remove_dir_all(&test_dir);
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch)
            .map_err(|e| format!("create {}: {}", scratch.display(), e))?;
        copy_tree(&live, &test_dir, &absolute(&backups::root(cfg)))?;
        let mut staged: Vec<(FileChange, PathBuf)> = Vec::new();
        for (index, change) in plan.changes.iter().enumerate() {
            let filename = Path::new(&change.target)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "update".into());
            let path = scratch.join(format!("{}-{}", index, filename));
            fetch(&change.url, &path)?;
            validate_download(&path, change)?;
            staged.push((change.clone(), path));
        }
        apply_to_dir(&test_dir, &staged)?;
        verify_applied(&test_dir, &staged).map_err(|e| format!("test copy failed: {}", e))?;
        if test_only {
            return Ok(format!(
                "update test passed on a copy: {} change(s) verified; live server untouched",
                staged.len()
            ));
        }
        let backup = create_instance_backup(cfg, &changed_paths(&plan.changes))?;
        if let Err(e) = apply_to_dir(&live, &staged) {
            let _ = rollback_with_dir(cfg, &backup.name, &live);
            return Err(format!(
                "apply failed (rolled back from {}): {}",
                backup.name, e
            ));
        }
        if let Err(e) = verify_applied(&live, &staged) {
            let _ = rollback_with_dir(cfg, &backup.name, &live);
            return Err(format!(
                "verification failed (rolled back from {}): {}",
                backup.name, e
            ));
        }
        Ok(format!(
            "updated {} file(s); tested on a copy first; backup {} ready for rollback",
            staged.len(),
            backup.name
        ))
    })();
    let _ = std::fs::remove_dir_all(&test_dir);
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

/// Test the update on a copy without touching the live server.
pub fn test_on_copy(cfg: &Config, plan: &UpdatePlan) -> Result<String, String> {
    apply_with(cfg, plan, true, &curl_fetch)
}

/// Test on a copy, back up the instance, then apply the update to the live
/// server. A failed apply rolls back automatically from the backup.
pub fn apply(cfg: &Config, plan: &UpdatePlan) -> Result<String, String> {
    if !core::find_server_processes(cfg).is_empty() {
        return Err("stop the server before applying updates".into());
    }
    apply_with(cfg, plan, false, &curl_fetch)
}

fn rollback_with_dir(cfg: &Config, name: &str, live: &Path) -> Result<String, String> {
    let dir = update_backups_dir(cfg).join(name);
    let text = std::fs::read_to_string(dir.join("meta.json"))
        .map_err(|e| format!("read update backup {}: {}", name, e))?;
    let meta: BackupMeta =
        serde_json::from_str(&text).map_err(|e| format!("bad update backup metadata: {}", e))?;
    let instance = dir.join("instance");
    if !instance.is_dir() {
        return Err(format!("update backup {} has no instance copy", name));
    }
    for rel in &meta.changed {
        validate_rel(rel)?;
        let src = instance.join(rel);
        let dst = live.join(rel);
        if src.is_file() {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create {}: {}", parent.display(), e))?;
            }
            std::fs::copy(&src, &dst).map_err(|e| format!("restore {}: {}", rel, e))?;
        } else if dst.is_file() {
            std::fs::remove_file(&dst).map_err(|e| format!("remove {}: {}", rel, e))?;
        }
    }
    Ok(format!(
        "rolled back {} file(s) from {}",
        meta.changed.len(),
        name
    ))
}

/// Roll the live server back to an update backup.
pub fn rollback(cfg: &Config, name: &str) -> Result<String, String> {
    if !core::find_server_processes(cfg).is_empty() {
        return Err("stop the server before rolling back".into());
    }
    let live = absolute(&expand_home(&cfg.server_dir));
    rollback_with_dir(cfg, name, &live)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mcctl-server-update-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_jar(path: &Path, label: &str) {
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(label.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    fn server_fixture(root: &Path) -> Config {
        std::fs::create_dir_all(root.join("world/region")).unwrap();
        std::fs::create_dir_all(root.join("mods")).unwrap();
        std::fs::write(root.join("server.properties"), "level-name=world\n").unwrap();
        std::fs::write(root.join("eula.txt"), "eula=true\n").unwrap();
        std::fs::write(root.join("world/level.dat"), "level").unwrap();
        std::fs::write(root.join("world/region/r.0.0.mca"), "region").unwrap();
        fake_jar(&root.join("paper-1.20.4-497.jar"), "old server");
        fake_jar(&root.join("mods/sodium-0.5.12.jar"), "old mod");
        Config {
            server_dir: root.to_string_lossy().into_owned(),
            backup_dir: root.join("backups").to_string_lossy().into_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn parses_software_and_mod_update_payloads() {
        assert_eq!(
            parse_vanilla_latest_release(r#"{"latest":{"release":"1.21.4","snapshot":"25w01a"}}"#)
                .as_deref(),
            Some("1.21.4")
        );
        assert_eq!(
            parse_paper_latest_version(r#"{"versions":["1.20.4","1.21.1"]}"#).as_deref(),
            Some("1.21.1")
        );
        assert_eq!(
            parse_fabric_latest_game(
                r#"[{"version":"1.21.5-beta","stable":false},{"version":"1.21.4","stable":true}]"#
            )
            .as_deref(),
            Some("1.21.4")
        );
        assert_eq!(
            parse_modrinth_search_project(
                r#"{"hits":[{"project_id":"AANobbMI","title":"Sodium"}]}"#
            )
            .as_deref(),
            Some("AANobbMI")
        );
        let version = parse_modrinth_versions(
            r#"[{"version_number":"0.6.0","files":[{"primary":true,"url":"https://cdn/sodium.jar","filename":"sodium-0.6.0.jar"}]}]"#,
        )
        .unwrap();
        assert_eq!(version.version, "0.6.0");
        assert_eq!(version.filename, "sodium-0.6.0.jar");
        assert!(mod_update_available("0.6.0", "0.5.12"));
        assert!(!mod_update_available("0.5.12", "0.5.12"));
        assert!(!mod_update_available("0.5.1", "0.5.12"));
    }

    #[test]
    fn test_copy_and_apply_are_safe_and_rollback_restores_files() {
        let root = temp("apply");
        let server = root.join("server");
        let cfg = server_fixture(&server);
        let download_dir = root.join("downloads");
        std::fs::create_dir_all(&download_dir).unwrap();
        fake_jar(&download_dir.join("paper.jar"), "new server");
        let mod_jar = download_dir.join("sodium-0.6.0.jar");
        fake_jar(&mod_jar, "new mod");

        let plan = UpdatePlan {
            server: SoftwareStatus {
                software: "Paper".into(),
                installed: "1.20.4 (build 497)".into(),
                latest: "1.20.4 (build 500)".into(),
                status: "update available".into(),
                available: true,
                note: String::new(),
            },
            changes: vec![
                FileChange {
                    kind: "software".into(),
                    label: "Paper".into(),
                    target: "paper.jar".into(),
                    remove: Some("paper-1.20.4-497.jar".into()),
                    url: "file://server".into(),
                    from_version: "497".into(),
                    to_version: "500".into(),
                },
                FileChange {
                    kind: "mod".into(),
                    label: "Sodium".into(),
                    target: "mods/sodium-0.6.0.jar".into(),
                    remove: Some("mods/sodium-0.5.12.jar".into()),
                    url: "file://mod".into(),
                    from_version: "0.5.12".into(),
                    to_version: "0.6.0".into(),
                },
            ],
            ..Default::default()
        };
        let fetch = |url: &str, dest: &Path| -> Result<(), String> {
            let src = match url {
                "file://server" => download_dir.join("paper.jar"),
                "file://mod" => mod_jar.clone(),
                other => return Err(format!("unexpected url {}", other)),
            };
            std::fs::copy(src, dest)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };

        // Test on a copy leaves the live server untouched.
        let msg = apply_with(&cfg, &plan, true, &fetch).unwrap();
        assert!(msg.contains("test passed on a copy"), "{}", msg);
        assert!(server.join("paper-1.20.4-497.jar").is_file());
        assert!(!server.join("paper.jar").exists());
        assert!(!server.join("mods/sodium-0.6.0.jar").exists());
        assert!(!root.join(".server.mcctl-update-test").exists());

        // Applying backs up the instance, updates live files and records the backup.
        let msg = apply_with(&cfg, &plan, false, &fetch).unwrap();
        assert!(msg.contains("tested on a copy first"), "{}", msg);
        assert!(server.join("paper.jar").is_file());
        assert!(!server.join("paper-1.20.4-497.jar").exists());
        assert!(server.join("mods/sodium-0.6.0.jar").is_file());
        assert!(!server.join("mods/sodium-0.5.12.jar").exists());
        let backups = list_update_backups(&cfg);
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].changed, 4);

        // Rollback restores the old jars and removes the new ones.
        let msg = rollback(&cfg, &backups[0].name).unwrap();
        assert!(msg.contains("rolled back"), "{}", msg);
        assert!(server.join("paper-1.20.4-497.jar").is_file());
        assert!(!server.join("paper.jar").exists());
        assert!(server.join("mods/sodium-0.5.12.jar").is_file());
        assert!(!server.join("mods/sodium-0.6.0.jar").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_non_jar_downloads_and_unsafe_targets() {
        let root = temp("validate");
        let server = root.join("server");
        let cfg = server_fixture(&server);
        let bad = root.join("bad.jar");
        std::fs::write(&bad, "not a zip").unwrap();
        let plan = UpdatePlan {
            changes: vec![FileChange {
                kind: "software".into(),
                label: "Paper".into(),
                target: "paper.jar".into(),
                remove: None,
                url: "file://bad".into(),
                from_version: "1".into(),
                to_version: "2".into(),
            }],
            ..Default::default()
        };
        let fetch = |_url: &str, dest: &Path| {
            std::fs::copy(&bad, dest)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        let err = apply_with(&cfg, &plan, true, &fetch).unwrap_err();
        assert!(err.contains("not a valid jar"), "{}", err);
        assert!(server.join("paper-1.20.4-497.jar").is_file());
        assert!(!server.join("paper.jar").exists());

        let mut unsafe_plan = plan.clone();
        unsafe_plan.changes[0].target = "../escape.jar".into();
        let err = apply_with(&cfg, &unsafe_plan, true, &fetch).unwrap_err();
        assert!(err.contains("unsafe update path"), "{}", err);
        assert!(!root.join("escape.jar").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
