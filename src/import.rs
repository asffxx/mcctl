//! World import and migration: inspect an existing server folder or ZIP
//! archive, preview detected worlds/software/mods and compatibility warnings,
//! then copy it into a new instance without modifying the original.
use crate::config::{Config, expand_home};
use crate::install;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DimensionInfo {
    pub name: String,
    pub exists: bool,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPlan {
    pub source: String,
    pub is_archive: bool,
    pub target: String,
    /// Top-level wrapper folder stripped from archive entries, if any.
    pub root_prefix: Option<String>,
    pub software: String,
    pub mc_version: Option<String>,
    pub java_required: Option<u32>,
    pub java_detected: Option<u32>,
    pub level: String,
    pub dimensions: Vec<DimensionInfo>,
    pub mods: usize,
    pub plugins: usize,
    pub missing: Vec<String>,
    pub warnings: Vec<String>,
    pub blocking: Vec<String>,
    pub total_files: usize,
    pub total_bytes: u64,
    pub unsafe_entries: usize,
    pub can_import: bool,
}

fn expand(path: &str) -> PathBuf {
    expand_home(path.trim())
}

fn norm_path(path: &Path) -> PathBuf {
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

/// Comparable text form of a path. Windows canonicalize returns a verbatim
/// path (`\\?\C:\...`) while plain joins do not, and Windows paths are
/// case-insensitive.
fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        let text = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{}", rest)
        } else if let Some(rest) = text.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            text
        };
        text.replace('/', "\\").to_lowercase()
    }
    #[cfg(not(windows))]
    {
        text
    }
}

/// True when `target` is `source` or lives below it.
fn is_within(target: &Path, source: &Path) -> bool {
    let target = path_key(target);
    let source = path_key(source);
    let source = source.trim_end_matches(std::path::MAIN_SEPARATOR);
    target == source || target.starts_with(&format!("{}{}", source, std::path::MAIN_SEPARATOR))
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        norm_path(path)
    } else {
        std::env::current_dir()
            .map(|cwd| norm_path(&cwd.join(path)))
            .unwrap_or_else(|_| norm_path(path))
    }
}

/// Absolute path with the deepest existing ancestor canonicalized.
/// Windows canonicalize can return a different form (verbatim prefix, short
/// names) than a plain join, so both sides of a containment check must be
/// resolved the same way.
fn absolute_existing(path: &Path) -> PathBuf {
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(base) = std::fs::canonicalize(cur) {
            let mut out = base;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                cur = parent;
            }
            _ => return absolute(path),
        }
    }
}

/// Turn an archive entry name into a safe relative path. `None` means the
/// entry is absolute, escapes its root, or is otherwise unsafe to extract.
pub fn sanitize_entry(name: &str) -> Option<String> {
    let unified = name.replace('\\', "/");
    if unified.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in unified.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        if parts.is_empty() && part.contains(':') {
            return None;
        }
        parts.push(part);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn is_junk(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with("__macosx/")
        || lower
            .rsplit('/')
            .next()
            .is_some_and(|name| name == ".ds_store" || name == "thumbs.db")
}

fn common_root(paths: &[String]) -> Option<String> {
    let mut root: Option<&str> = None;
    for path in paths {
        let mut parts = path.split('/');
        let first = parts.next()?;
        parts.next()?;
        match root {
            Some(existing) if existing != first => return None,
            Some(_) => {}
            None => root = Some(first),
        }
    }
    root.map(|r| format!("{}/", r))
}

fn strip_prefix<'a>(path: &'a str, prefix: Option<&str>) -> &'a str {
    match prefix {
        Some(p) => path.strip_prefix(p).unwrap_or(path),
        None => path,
    }
}

struct Scan {
    is_archive: bool,
    root_prefix: Option<String>,
    files: Vec<(String, u64)>,
    props: Option<String>,
    log: Option<String>,
    unsafe_entries: usize,
    skipped_links: usize,
}

fn read_limited(path: &Path, max: usize) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max as u64).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn collect_folder(root: &Path, rel: &Path, out: &mut Vec<(String, u64)>, links: &mut usize) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel_path = if rel.as_os_str().is_empty() {
            PathBuf::from(&name)
        } else {
            rel.join(&name)
        };
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            *links += 1;
            continue;
        }
        if meta.is_dir() {
            collect_folder(&path, &rel_path, out, links);
        } else if meta.is_file() {
            let key = rel_path
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((key, meta.len()));
        }
    }
}

fn scan_folder(root: &Path) -> Scan {
    let mut files = Vec::new();
    let mut links = 0usize;
    collect_folder(root, Path::new(""), &mut files, &mut links);
    let props = std::fs::read_to_string(root.join("server.properties")).ok();
    let log = read_limited(&root.join("logs/latest.log"), 512 * 1024);
    Scan {
        is_archive: false,
        root_prefix: None,
        files,
        props,
        log,
        unsafe_entries: 0,
        skipped_links: links,
    }
}

fn scan_archive(path: &Path) -> Result<Scan, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("open archive {}: {}", path.display(), e))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("not a readable ZIP archive: {}", e))?;
    let mut raw: Vec<(String, usize, u64, bool)> = Vec::new();
    let mut unsafe_entries = 0usize;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("read archive entry: {}", e))?;
        let name = match entry.name() {
            Ok(name) => name.into_owned(),
            Err(_) => {
                unsafe_entries += 1;
                continue;
            }
        };
        let size = entry.size();
        let is_dir = entry.is_dir();
        let Some(sanitized) = sanitize_entry(&name) else {
            unsafe_entries += 1;
            continue;
        };
        if is_junk(&sanitized) {
            continue;
        }
        if !is_dir {
            raw.push((sanitized, i, size, false));
        } else {
            raw.push((sanitized, i, size, true));
        }
    }
    let file_paths: Vec<String> = raw
        .iter()
        .filter(|(_, _, _, is_dir)| !*is_dir)
        .map(|(p, _, _, _)| p.clone())
        .collect();
    let root_prefix = common_root(&file_paths);
    let mut files: Vec<(String, u64)> = Vec::new();
    let mut props_index = None;
    let mut log_index = None;
    for (path, index, size, is_dir) in &raw {
        if *is_dir {
            continue;
        }
        let rel = strip_prefix(path, root_prefix.as_deref()).to_string();
        if rel.is_empty() || is_junk(&rel) {
            continue;
        }
        if rel == "server.properties" {
            props_index = Some(*index);
        } else if rel.eq_ignore_ascii_case("logs/latest.log") {
            log_index = Some(*index);
        }
        files.push((rel, *size));
    }
    let read_entry = |archive: &mut zip::ZipArchive<std::fs::File>, index: usize| {
        let mut entry = archive.by_index(index).ok()?;
        let mut buf = Vec::new();
        entry.by_ref().take(512 * 1024).read_to_end(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf).into_owned())
    };
    let props = props_index.and_then(|i| read_entry(&mut archive, i));
    let log = log_index.and_then(|i| read_entry(&mut archive, i));
    Ok(Scan {
        is_archive: true,
        root_prefix,
        files,
        props,
        log,
        unsafe_entries,
        skipped_links: 0,
    })
}

fn level_from_props(props: Option<&str>) -> Option<String> {
    let text = props?;
    for line in text.lines() {
        let line = line.trim();
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "level-name"
            && !value.trim().is_empty()
        {
            return Some(value.trim().to_string());
        }
    }
    None
}

/// Parse the Minecraft version from a server log.
pub fn parse_mc_version(text: &str) -> Option<String> {
    for line in text.lines() {
        let low = line.to_ascii_lowercase();
        for needle in ["minecraft server version ", "loading minecraft "] {
            let Some(pos) = low.find(needle) else {
                continue;
            };
            let rest = &line[pos + needle.len()..];
            let token = rest
                .split(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | ';' | ')' | '(' | '"' | '\'')
                })
                .next()?
                .trim()
                .trim_start_matches('v')
                .trim_end_matches(['.', ':']);
            if token.chars().next().is_some_and(|c| c.is_ascii_digit()) && token.contains('.') {
                return Some(token.to_string());
            }
        }
    }
    None
}

fn version_from_filename(name: &str) -> Option<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let boundary = i == 0
            || !chars[i - 1].is_ascii_alphanumeric()
            || matches!(chars[i - 1], '-' | '_' | '.');
        let start = i;
        while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
            i += 1;
        }
        if !boundary {
            continue;
        }
        let token: String = chars[start..i].iter().collect();
        let token = token.trim_matches('.').to_string();
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() >= 2
            && parts[0] == "1"
            && parts.iter().take(3).all(|p| p.parse::<u32>().is_ok())
        {
            return Some(parts.iter().take(3).copied().collect::<Vec<_>>().join("."));
        }
    }
    None
}

fn detect_software(paths: &[String]) -> String {
    let roots: Vec<String> = paths
        .iter()
        .filter(|p| !p.contains('/'))
        .map(|p| p.to_ascii_lowercase())
        .collect();
    let any_prefix = |prefix: &str| {
        paths
            .iter()
            .any(|p| p.to_ascii_lowercase().starts_with(prefix))
    };
    if any_prefix("libraries/net/neoforged/")
        || any_prefix("libraries/net/neoforge/")
        || roots.iter().any(|n| n.contains("neoforge"))
    {
        return "NeoForge".into();
    }
    if any_prefix("libraries/net/minecraftforge/")
        || roots
            .iter()
            .any(|n| n.contains("forge") && n.ends_with(".jar"))
    {
        return "Forge".into();
    }
    if any_prefix(".fabric/") || roots.iter().any(|n| n.starts_with("fabric-server-launch")) {
        return "Fabric".into();
    }
    if roots.iter().any(|n| n.contains("purpur")) {
        return "Purpur".into();
    }
    if roots.iter().any(|n| n.contains("paper")) {
        return "Paper".into();
    }
    if roots.iter().any(|n| n.contains("spigot")) {
        return "Spigot".into();
    }
    if roots
        .iter()
        .any(|n| n == "server.jar" || n.starts_with("minecraft_server"))
    {
        return "Vanilla".into();
    }
    "Unknown".into()
}

fn prefix_stats(paths: &[(String, u64)], prefix: &str) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    for (path, size) in paths {
        if path.starts_with(prefix) {
            files += 1;
            bytes += *size;
        }
    }
    (files, bytes)
}

/// Detected server software and Minecraft version of an existing server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetectedServer {
    pub software: String,
    pub mc_version: Option<String>,
    /// Top-level files and folders, used to locate the server jar/scripts.
    pub root_files: Vec<String>,
}

fn detect_from_files(files: &[(String, u64)], log: Option<&str>) -> DetectedServer {
    let paths: Vec<String> = files.iter().map(|(p, _)| p.clone()).collect();
    let root_files: Vec<String> = paths.iter().filter(|p| !p.contains('/')).cloned().collect();
    let software = detect_software(&paths);
    let mc_version = log
        .and_then(parse_mc_version)
        .or_else(|| root_files.iter().find_map(|p| version_from_filename(p)))
        .or_else(|| paths.iter().find_map(|p| version_from_filename(p)));
    DetectedServer {
        software,
        mc_version,
        root_files,
    }
}

/// Inspect the active server folder (read-only) to identify its software.
pub fn detect(cfg: &Config) -> DetectedServer {
    let root = expand_home(&cfg.server_dir);
    if !root.is_dir() {
        return DetectedServer::default();
    }
    let scan = scan_folder(&root);
    detect_from_files(&scan.files, scan.log.as_deref())
}

/// Plan an import (read-only preview). Nothing is written to disk.
pub fn plan(cfg: &Config, source: &str, target: &str) -> Result<ImportPlan, String> {
    let source_trimmed = source.trim().to_string();
    let target_trimmed = target.trim().to_string();
    if source_trimmed.is_empty() {
        return Err("choose a server folder or ZIP archive to import".into());
    }
    let source_path = expand(&source_trimmed);
    if !source_path.exists() {
        return Err(format!("source not found: {}", source_path.display()));
    }
    let scan = if source_path.is_dir() {
        scan_folder(&source_path)
    } else {
        scan_archive(&source_path)?
    };

    let paths: Vec<String> = scan.files.iter().map(|(p, _)| p.clone()).collect();
    let total_files = scan.files.len();
    let total_bytes: u64 = scan.files.iter().map(|(_, s)| *s).sum();

    let level = {
        let props_level = level_from_props(scan.props.as_deref());
        let has_level = |name: &str| {
            let prefix = format!("{}/", name);
            paths.iter().any(|p| p.starts_with(&prefix))
        };
        if let Some(name) = props_level.as_deref()
            && has_level(name)
        {
            name.to_string()
        } else if has_level("world") {
            "world".into()
        } else if let Some(path) = paths.iter().find(|p| p.ends_with("/level.dat")) {
            path.trim_end_matches("/level.dat").to_string()
        } else {
            props_level.unwrap_or_else(|| "world".into())
        }
    };

    let level_prefix = format!("{}/", level);
    let dim_nested = |name: &str| format!("{}{}/", level_prefix, name);
    let nether_nested = dim_nested("DIM-1");
    let end_nested = dim_nested("DIM1");
    let nether_legacy = format!("{}_nether/", level);
    let end_legacy = format!("{}_the_end/", level);

    let (ow_files_all, ow_bytes_all) = prefix_stats(&scan.files, &level_prefix);
    let (nether_files, nether_bytes) = prefix_stats(&scan.files, &nether_nested);
    let (nether_legacy_files, nether_legacy_bytes) = prefix_stats(&scan.files, &nether_legacy);
    let (end_files, end_bytes) = prefix_stats(&scan.files, &end_nested);
    let (end_legacy_files, end_legacy_bytes) = prefix_stats(&scan.files, &end_legacy);
    let overworld_files = ow_files_all
        .saturating_sub(nether_files)
        .saturating_sub(end_files);
    let overworld_bytes = ow_bytes_all
        .saturating_sub(nether_bytes)
        .saturating_sub(end_bytes);
    let dimensions = vec![
        DimensionInfo {
            name: "Overworld".into(),
            exists: ow_files_all > 0,
            files: overworld_files,
            bytes: overworld_bytes,
        },
        DimensionInfo {
            name: "Nether".into(),
            exists: nether_files + nether_legacy_files > 0,
            files: nether_files + nether_legacy_files,
            bytes: nether_bytes + nether_legacy_bytes,
        },
        DimensionInfo {
            name: "End".into(),
            exists: end_files + end_legacy_files > 0,
            files: end_files + end_legacy_files,
            bytes: end_bytes + end_legacy_bytes,
        },
    ];

    let software = detect_software(&paths);
    let roots: Vec<String> = paths
        .iter()
        .filter(|p| !p.contains('/'))
        .map(|p| p.to_ascii_lowercase())
        .collect();
    let mods = paths
        .iter()
        .filter(|p| {
            p.starts_with("mods/")
                && !p["mods/".len()..].contains('/')
                && (p.ends_with(".jar") || p.ends_with(".jar.disabled"))
        })
        .count();
    let plugins = paths
        .iter()
        .filter(|p| {
            p.starts_with("plugins/")
                && !p["plugins/".len()..].contains('/')
                && (p.ends_with(".jar") || p.ends_with(".jar.disabled"))
        })
        .count();

    let mc_version = scan
        .log
        .as_deref()
        .and_then(parse_mc_version)
        .or_else(|| paths.iter().find_map(|p| version_from_filename(p)));
    let java_required = mc_version.as_deref().map(install::required_java);
    let java_detected = install::detect_java(&cfg.java);

    let mut missing: Vec<String> = Vec::new();
    if scan.props.is_none() {
        missing.push("server.properties".into());
    }
    if !paths.iter().any(|p| p == "eula.txt") {
        missing.push("eula.txt".into());
    }
    let has_level = ow_files_all > 0;
    if !has_level {
        missing.push(format!("{}/", level));
    } else if !paths.iter().any(|p| p == &format!("{}/level.dat", level)) {
        missing.push(format!("{}/level.dat", level));
    }
    let region_ok = paths
        .iter()
        .any(|p| p.starts_with(&format!("{}/region/", level)) && p.ends_with(".mca"));
    if has_level && !region_ok {
        missing.push(format!("{}/region/*.mca", level));
    }
    let has_root_jar = roots.iter().any(|n| n.ends_with(".jar"));
    if matches!(software.as_str(), "Forge" | "NeoForge") {
        if !roots
            .iter()
            .any(|n| n == "run.sh" || n == "run.bat" || n.ends_with(".jar"))
        {
            missing.push("run.sh / run.bat".into());
        }
    } else if !has_root_jar {
        missing.push("server jar".into());
    }

    let mut warnings: Vec<String> = Vec::new();
    if let (Some(required), detected) = (java_required, java_detected) {
        match detected {
            Some(found) if found < required => warnings.push(format!(
                "Minecraft {} needs Java {} (found Java {} at {}).",
                mc_version.as_deref().unwrap_or("?"),
                required,
                found,
                cfg.java
            )),
            None => warnings.push(format!(
                "Could not detect Java from '{}' (Minecraft {} needs Java {}).",
                cfg.java,
                mc_version.as_deref().unwrap_or("?"),
                required
            )),
            _ => {}
        }
    }
    if mods > 0 && matches!(software.as_str(), "Vanilla" | "Paper" | "Purpur" | "Spigot") {
        warnings.push(format!(
            "mods/ has {} jar(s) but {} does not load mods from mods/.",
            mods, software
        ));
    }
    if plugins > 0 && !matches!(software.as_str(), "Paper" | "Purpur" | "Spigot") {
        warnings.push(format!(
            "plugins/ has {} jar(s) but {} does not load Bukkit/Spigot plugins.",
            plugins, software
        ));
    }
    if has_level && !paths.iter().any(|p| p == &format!("{}/level.dat", level)) {
        warnings.push(format!(
            "World '{}' has no level.dat and may be incomplete.",
            level
        ));
    }
    let region_prefix = format!("{}/region/", level);
    let zero_regions = scan
        .files
        .iter()
        .filter(|(p, size)| p.starts_with(&region_prefix) && p.ends_with(".mca") && *size == 0)
        .count();
    if zero_regions > 0 {
        warnings.push(format!(
            "{} zero-byte region file(s) found - a save may have been interrupted.",
            zero_regions
        ));
    }
    let partials = scan
        .files
        .iter()
        .filter(|(p, _)| {
            p.starts_with(&level_prefix)
                && (p.ends_with(".part") || p.ends_with(".tmp") || p.ends_with(".temp"))
        })
        .count();
    if partials > 0 {
        warnings.push(format!(
            "{} leftover .part/.tmp file(s) inside the world folder.",
            partials
        ));
    }
    if scan.unsafe_entries > 0 {
        warnings.push(format!(
            "{} unsafe archive path(s) will be skipped.",
            scan.unsafe_entries
        ));
    }
    if scan.skipped_links > 0 {
        warnings.push(format!(
            "{} symbolic link(s) will be skipped (copied folders never follow links).",
            scan.skipped_links
        ));
    }
    if let Ok(active) = std::fs::canonicalize(expand(&cfg.server_dir))
        && std::fs::canonicalize(&source_path).ok().as_ref() == Some(&active)
    {
        warnings.push(
            "Source is the currently managed server folder; stop it for a consistent copy.".into(),
        );
    }

    let mut blocking: Vec<String> = Vec::new();
    if total_files == 0 {
        blocking.push("Source contains no files.".into());
    }
    if target_trimmed.is_empty() {
        blocking.push("Enter a destination folder.".into());
    } else {
        let target_path = expand(&target_trimmed);
        let source_abs =
            std::fs::canonicalize(&source_path).unwrap_or_else(|_| absolute(&source_path));
        let target_abs = absolute_existing(&target_path);
        if path_key(&target_abs) == path_key(&source_abs) {
            blocking.push("Destination is the same as the source.".into());
        } else if is_within(&target_abs, &source_abs) {
            blocking.push("Destination cannot be inside the source folder.".into());
        }
        if target_path.is_file() {
            blocking.push("Destination is an existing file.".into());
        } else if target_path.is_dir()
            && std::fs::read_dir(&target_path)
                .map(|mut d| d.next().is_some())
                .unwrap_or(false)
        {
            blocking.push("Destination folder is not empty.".into());
        }
    }

    let can_import = blocking.is_empty();
    Ok(ImportPlan {
        source: source_trimmed,
        is_archive: scan.is_archive,
        target: target_trimmed,
        root_prefix: scan.root_prefix,
        software,
        mc_version,
        java_required,
        java_detected,
        level,
        dimensions,
        mods,
        plugins,
        missing,
        warnings,
        blocking,
        total_files,
        total_bytes,
        unsafe_entries: scan.unsafe_entries,
        can_import,
    })
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("create {}: {}", to.display(), e))?;
    let entries =
        std::fs::read_dir(from).map_err(|e| format!("read folder {}: {}", from.display(), e))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read folder {}: {}", from.display(), e))?;
        let path = entry.path();
        let dest = to.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("inspect {}: {}", path.display(), e))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            copy_tree(&path, &dest)?;
        } else if meta.is_file() {
            std::fs::copy(&path, &dest)
                .map_err(|e| format!("copy {} to {}: {}", path.display(), dest.display(), e))?;
        }
    }
    Ok(())
}

fn extract_archive(
    archive_path: &Path,
    stage: &Path,
    root_prefix: Option<&str>,
) -> Result<(), String> {
    let file = std::fs::File::open(archive_path)
        .map_err(|e| format!("open archive {}: {}", archive_path.display(), e))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("not a readable ZIP archive: {}", e))?;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("read archive entry: {}", e))?;
        let Ok(raw_name) = entry.name() else {
            continue;
        };
        let Some(mut rel) = sanitize_entry(&raw_name) else {
            continue;
        };
        if is_junk(&rel) {
            continue;
        }
        if let Some(prefix) = root_prefix {
            if let Some(rest) = rel.strip_prefix(prefix) {
                rel = rest.to_string();
            } else {
                continue;
            }
        }
        if rel.is_empty() || is_junk(&rel) {
            continue;
        }
        let dest = stage.join(&rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&dest)
                .map_err(|e| format!("create {}: {}", dest.display(), e))?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {}", parent.display(), e))?;
        }
        let mut out = std::fs::File::create(&dest)
            .map_err(|e| format!("create {}: {}", dest.display(), e))?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|e| format!("extract {}: {}", dest.display(), e))?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

fn staging_dir(target: &Path) -> Result<PathBuf, String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("destination has no parent folder: {}", target.display()))?;
    let name = target
        .file_name()
        .ok_or_else(|| format!("invalid destination folder: {}", target.display()))?
        .to_string_lossy();
    Ok(parent.join(format!(".{}.mcctl-import-part", name)))
}

/// Copy/import the source into a new destination folder. The source is only
/// read; files are staged in a sibling folder and moved into place at the end.
pub fn execute(cfg: &Config, source: &str, target: &str) -> Result<String, String> {
    let plan = plan(cfg, source, target)?;
    if !plan.can_import {
        return Err(if plan.blocking.is_empty() {
            "cannot import this source".into()
        } else {
            plan.blocking.join("; ")
        });
    }
    let source_path = expand(&plan.source);
    let target_path = expand(&plan.target);
    let stage = staging_dir(&target_path)?;
    if let Some(parent) = stage.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create {}: {}", parent.display(), e))?;
    }
    if stage.exists() {
        let _ = std::fs::remove_dir_all(&stage);
    }
    std::fs::create_dir_all(&stage).map_err(|e| format!("create {}: {}", stage.display(), e))?;
    let result = if plan.is_archive {
        extract_archive(&source_path, &stage, plan.root_prefix.as_deref())
    } else {
        copy_tree(&source_path, &stage)
    };
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e);
    }
    if target_path.is_dir()
        && std::fs::read_dir(&target_path)
            .map(|mut d| d.next().is_none())
            .unwrap_or(false)
    {
        let _ = std::fs::remove_dir(&target_path);
    }
    std::fs::rename(&stage, &target_path).map_err(|e| {
        let _ = std::fs::remove_dir_all(&stage);
        format!("move import into {}: {}", target_path.display(), e)
    })?;
    Ok(format!(
        "imported {} file(s) ({}) from {} into {}",
        plan.total_files,
        crate::backups::human_size(plan.total_bytes),
        source_path.display(),
        target_path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mcctl-import-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn source_server(root: &Path) {
        std::fs::create_dir_all(root.join("world/region")).unwrap();
        std::fs::create_dir_all(root.join("world/DIM-1/region")).unwrap();
        std::fs::create_dir_all(root.join("mods")).unwrap();
        std::fs::create_dir_all(root.join("logs")).unwrap();
        std::fs::write(root.join("server.properties"), "level-name=world\n").unwrap();
        std::fs::write(root.join("eula.txt"), "eula=true\n").unwrap();
        std::fs::write(root.join("paper-1.20.4-497.jar"), "jar").unwrap();
        std::fs::write(root.join("world/level.dat"), "level").unwrap();
        std::fs::write(root.join("world/region/r.0.0.mca"), vec![1u8; 64]).unwrap();
        std::fs::write(root.join("world/DIM-1/region/r.0.0.mca"), vec![1u8; 12]).unwrap();
        std::fs::write(root.join("mods/foo.jar"), "mod").unwrap();
        std::fs::write(
            root.join("logs/latest.log"),
            "[12:00:00] [Server thread/INFO]: Starting minecraft server version 1.20.4\n",
        )
        .unwrap();
    }

    #[test]
    fn sanitizes_archive_paths_and_strips_wrapper_root() {
        assert_eq!(
            sanitize_entry("./server/world/level.dat").as_deref(),
            Some("server/world/level.dat")
        );
        assert_eq!(sanitize_entry("../evil"), None);
        assert_eq!(sanitize_entry("/etc/passwd"), None);
        assert_eq!(sanitize_entry("C:\\windows\\x"), None);
        let paths = vec![
            "server/server.properties".to_string(),
            "server/world/level.dat".to_string(),
        ];
        assert_eq!(common_root(&paths).as_deref(), Some("server/"));
        let flat = vec![
            "server.properties".to_string(),
            "world/level.dat".to_string(),
        ];
        assert_eq!(common_root(&flat), None);
    }

    #[test]
    fn plans_folder_import_detects_world_software_mods_and_missing_files() {
        let root = temp("plan");
        let src = root.join("existing");
        source_server(&src);
        std::fs::write(src.join("world/region/r.0.1.part"), "partial").unwrap();
        let cfg = Config::default();
        let target = root.join("copy");
        let plan = plan(&cfg, &src.to_string_lossy(), &target.to_string_lossy()).unwrap();
        assert_eq!(plan.software, "Paper");
        assert_eq!(plan.mc_version.as_deref(), Some("1.20.4"));
        assert_eq!(plan.java_required, Some(17));
        assert_eq!(plan.level, "world");
        assert_eq!(plan.mods, 1);
        assert_eq!(plan.plugins, 0);
        assert!(plan.can_import, "{:?}", plan.blocking);
        let nether = plan.dimensions.iter().find(|d| d.name == "Nether").unwrap();
        assert!(nether.exists);
        assert_eq!(nether.bytes, 12);
        assert!(
            !plan
                .dimensions
                .iter()
                .find(|d| d.name == "End")
                .unwrap()
                .exists
        );
        assert!(plan.missing.is_empty(), "{:?}", plan.missing);
        assert!(
            plan.warnings.iter().any(|w| w.contains("mods/")),
            "{:?}",
            plan.warnings
        );
        assert!(
            plan.warnings.iter().any(|w| w.contains(".part/.tmp")),
            "{:?}",
            plan.warnings
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn absolute_existing_resolves_a_missing_child_of_an_existing_folder() {
        let root = temp("abs");
        let base = std::fs::canonicalize(&root).unwrap();
        let got = absolute_existing(&root.join("missing").join("child"));
        assert_eq!(got, base.join("missing").join("child"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_import_copies_without_touching_original_and_blocks_nonempty_target() {
        let root = temp("copy");
        let src = root.join("existing");
        source_server(&src);
        let before: Vec<_> = walk_names(&src);
        let cfg = Config::default();
        let target = root.join("new-instance");
        let msg = execute(&cfg, &src.to_string_lossy(), &target.to_string_lossy()).unwrap();
        assert!(msg.contains("imported 8 file(s)"), "{}", msg);
        assert!(target.join("world/level.dat").is_file());
        assert!(target.join("mods/foo.jar").is_file());
        assert_eq!(before, walk_names(&src), "source must not be modified");
        // A non-empty destination is rejected by the preview.
        let again = plan(&cfg, &src.to_string_lossy(), &target.to_string_lossy()).unwrap();
        assert!(!again.can_import);
        assert!(again.blocking.iter().any(|b| b.contains("not empty")));
        // Destination inside the source is rejected too.
        let nested = src.join("copy");
        let blocked = plan(&cfg, &src.to_string_lossy(), &nested.to_string_lossy()).unwrap();
        assert!(!blocked.can_import);
        assert!(blocked.blocking.iter().any(|b| b.contains("inside")));
        // Existing empty folder is allowed.
        let empty = root.join("empty-target");
        std::fs::create_dir_all(&empty).unwrap();
        let ok = plan(&cfg, &src.to_string_lossy(), &empty.to_string_lossy()).unwrap();
        assert!(ok.can_import, "{:?}", ok.blocking);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn imports_zip_with_wrapper_folder_and_skips_unsafe_entries() {
        let root = temp("zip");
        let archive_path = root.join("server.zip");
        let file = std::fs::File::create(&archive_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        let files: &[(&str, &[u8])] = &[
            ("my-server/server.properties", b"level-name=world\n"),
            ("my-server/eula.txt", b"eula=true\n"),
            ("my-server/server.jar", b"jar"),
            ("my-server/world/level.dat", b"level"),
            ("my-server/world/region/r.0.0.mca", b"regiondata"),
            ("my-server/world/DIM1/region/r.0.0.mca", b"end"),
            ("my-server/plugins/plugin.jar", b"plugin"),
            ("my-server/__MACOSX/._junk", b"junk"),
            ("../escape.txt", b"evil"),
        ];
        for (name, data) in files {
            zip.start_file(*name, opts).unwrap();
            use std::io::Write;
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();

        let cfg = Config::default();
        let target = root.join("extracted");
        let preview = plan(
            &cfg,
            &archive_path.to_string_lossy(),
            &target.to_string_lossy(),
        )
        .unwrap();
        assert!(preview.is_archive);
        assert_eq!(preview.root_prefix.as_deref(), Some("my-server/"));
        assert_eq!(preview.software, "Vanilla");
        assert_eq!(preview.unsafe_entries, 1);
        assert_eq!(preview.plugins, 1);
        assert!(
            preview
                .dimensions
                .iter()
                .find(|d| d.name == "End")
                .unwrap()
                .exists
        );
        assert!(preview.warnings.iter().any(|w| w.contains("unsafe")));
        assert!(preview.warnings.iter().any(|w| w.contains("plugins/")));
        assert!(preview.blocking.is_empty(), "{:?}", preview.blocking);

        let msg = execute(
            &cfg,
            &archive_path.to_string_lossy(),
            &target.to_string_lossy(),
        )
        .unwrap();
        assert!(msg.contains("imported"), "{}", msg);
        assert!(target.join("world/level.dat").is_file());
        assert!(target.join("server.properties").is_file());
        assert!(!target.join("__MACOSX").exists());
        assert!(!root.join("escape.txt").exists());
        // Invalid archive is a clear error, not a panic.
        let bad = root.join("bad.zip");
        std::fs::write(&bad, "not a zip").unwrap();
        assert!(plan(&cfg, &bad.to_string_lossy(), &target.to_string_lossy()).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn walk_names(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(cur) = stack.pop() {
            for entry in std::fs::read_dir(&cur).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push(
                        path.strip_prefix(dir)
                            .unwrap()
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
        }
        out.sort();
        out
    }
}
