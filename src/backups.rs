//! World/config backups — same directory layout as the Python mcctl.
use crate::config::Config;
use crate::core::read_properties;
use chrono::Local;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const SKIP: &[&str] = &["session.lock", "cache", ".mixin.out", "latest.log"];

#[derive(Debug, Clone)]
pub struct BackupInfo {
    pub name: String,
    pub created: String,
    pub size: u64,
    pub path: PathBuf,
    pub full: bool,
}

pub fn human_size(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut n = bytes as f64;
    let mut i = 0;
    while n >= 1024.0 && i < units.len() - 1 {
        n /= 1024.0;
        i += 1;
    }
    format!("{:.1} {}", n, units[i])
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if SKIP.contains(&name.as_str()) {
            continue;
        }
        let path = entry.path();
        let dest = to.join(&name);
        if path.is_dir() {
            copy_dir(&path, &dest)?;
        } else {
            std::fs::copy(&path, &dest)?;
        }
    }
    Ok(())
}

fn level_name(cfg: &Config) -> String {
    read_properties(cfg)
        .get("level-name")
        .cloned()
        .unwrap_or_else(|| "world".into())
}

/// Relative path + byte size of every file under `dir`, for the backup
/// manifest that restore verification checks against.
fn collect_files(base: &Path, dir: &Path, out: &mut Vec<(String, u64)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if SKIP.contains(&name.as_str()) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_files(base, &path, out)?;
        } else {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, entry.metadata()?.len()));
        }
    }
    Ok(())
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if SKIP.contains(&name.as_str()) {
                continue;
            }
            let p = entry.path();
            if p.is_dir() {
                total += dir_size(&p);
            } else if let Ok(m) = std::fs::metadata(p) {
                total += m.len();
            }
        }
    }
    total
}

/// `dir_size` walks the whole tree; the worker calls `list_backups` every few
/// seconds, so cache sizes keyed on the directory mtime. Backups are immutable
/// once written, which makes the mtime a good invalidation stamp.
fn dir_size_cached(path: &Path) -> u64 {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (u64, u64)>>> = OnceLock::new();
    let stamp = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = match cache.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if let Some((cached_stamp, size)) = guard.get(path)
        && *cached_stamp == stamp
    {
        return *size;
    }
    let size = dir_size(path);
    guard.insert(path.to_path_buf(), (stamp, size));
    size
}

pub fn root(cfg: &Config) -> PathBuf {
    if !cfg.backup_dir.is_empty() {
        crate::config::expand_home(&cfg.backup_dir)
    } else {
        cfg.sp(&["backups"])
    }
}

pub fn create_backup(cfg: &Config, label: &str, full: bool) -> Result<String, String> {
    let level = level_name(cfg);
    let world = cfg.sp(&[&level]);
    if !world.is_dir() {
        return Err(format!("world directory not found: {}", world.display()));
    }
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let safe: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    let base = if safe.is_empty() {
        stamp.clone()
    } else {
        format!("{}-{}", stamp, safe)
    };
    let root = root(cfg);
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("create backup folder {}: {}", root.display(), e))?;
    // Two backups started in the same second must not merge into one folder.
    let mut name = base.clone();
    let mut dest = root.join(&name);
    let mut n = 2;
    while dest.exists() {
        name = format!("{}-{}", base, n);
        dest = root.join(&name);
        n += 1;
    }
    // Build in a hidden sibling folder and rename when complete: a failed
    // copy can never leave a half-written backup visible or restorable.
    let tmp = root.join(format!(".{}.tmp-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let write = (|| -> Result<(), String> {
        std::fs::create_dir_all(&tmp).map_err(|e| format!("create {}: {}", tmp.display(), e))?;
        copy_dir(&world, &tmp.join(&level)).map_err(|e| {
            format!(
                "copy world {} -> {}: {}",
                world.display(),
                tmp.join(&level).display(),
                e
            )
        })?;
        for file in [
            "server.properties",
            "whitelist.json",
            "ops.json",
            "banned-players.json",
            "banned-ips.json",
            "usercache.json",
            "eula.txt",
        ] {
            let src = cfg.sp(&[file]);
            if src.is_file() {
                std::fs::copy(&src, tmp.join(file)).map_err(|e| format!("copy {}: {}", file, e))?;
            }
        }
        if full {
            for dir in ["mods", "config", "defaultconfigs"] {
                let src = cfg.sp(&[dir]);
                if src.is_dir() {
                    copy_dir(&src, &tmp.join(dir)).map_err(|e| format!("copy {}: {}", dir, e))?;
                }
            }
        }
        let mut files = Vec::new();
        collect_files(&tmp, &tmp, &mut files).map_err(|e| format!("scan backup: {}", e))?;
        files.sort();
        let info = serde_json::json!({
            "version": 1,
            "created": stamp,
            "label": label,
            "full": full,
            "files": files
                .iter()
                .map(|(path, size)| serde_json::json!({ "path": path, "size": size }))
                .collect::<Vec<_>>(),
        });
        std::fs::write(tmp.join("backup-info.json"), info.to_string() + "\n")
            .map_err(|e| format!("write backup info: {}", e))?;
        Ok(())
    })();
    if let Err(e) = write {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, &dest) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!("publish backup {}: {}", dest.display(), e));
    }
    Ok(format!(
        "created {} ({})",
        name,
        human_size(dir_size(&dest))
    ))
}

pub fn list_backups(cfg: &Config) -> Vec<BackupInfo> {
    let mut out = Vec::new();
    let root = root(cfg);
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            // In-progress/leftover staging folders are hidden.
            if name.starts_with('.') {
                continue;
            }
            let created = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .map(|t| {
                    chrono::DateTime::<Local>::from(t)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_default();
            out.push(BackupInfo {
                name,
                created,
                size: dir_size_cached(&path),
                full: path.join("mods").is_dir(),
                path,
            });
        }
    }
    out.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.name.cmp(&a.name)));
    out
}

fn aside_path(cfg: &Config, base: &str) -> PathBuf {
    let mut path = cfg.sp(&[base]);
    let mut n = 2;
    while path.exists() {
        path = cfg.sp(&[&format!("{}-{}", base, n)]);
        n += 1;
    }
    path
}

/// Manifest entries (path relative to the backup root, byte size) written by
/// `create_backup`. Older backups have no manifest and return an empty list.
fn read_manifest(source: &Path) -> Vec<(String, u64)> {
    let Ok(text) = std::fs::read_to_string(source.join("backup-info.json")) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    value
        .get("files")
        .and_then(|v| v.as_array())
        .map(|files| {
            files
                .iter()
                .filter_map(|f| {
                    let path = f.get("path")?.as_str()?.to_string();
                    let size = f.get("size")?.as_u64()?;
                    Some((path, size))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Refuse to restore a backup that lost its world or whose files no longer
/// match the manifest (truncated, deleted, half-copied).
fn verify_backup(source: &Path, level: &str) -> Result<Vec<(String, u64)>, String> {
    if !source.is_dir() {
        return Err(format!("backup not found: {}", source.display()));
    }
    let world = source.join(level);
    if !world.is_dir() {
        return Err(format!(
            "backup {} has no '{}' world folder",
            source.display(),
            level
        ));
    }
    if !world.join("level.dat").is_file() {
        return Err(format!(
            "backup {} is missing {}/level.dat - refusing to restore",
            source.display(),
            level
        ));
    }
    let manifest = read_manifest(source);
    let mut problems: Vec<String> = Vec::new();
    for (rel, size) in &manifest {
        match std::fs::metadata(source.join(rel)) {
            Ok(m) if m.len() == *size => {}
            Ok(m) => problems.push(format!("{}: {} bytes, expected {}", rel, m.len(), size)),
            Err(_) => problems.push(format!("{}: missing", rel)),
        }
        if problems.len() >= 5 {
            problems.push("…".into());
            break;
        }
    }
    if !problems.is_empty() {
        return Err(format!(
            "backup verification failed for {}: {}",
            source.display(),
            problems.join(", ")
        ));
    }
    Ok(manifest)
}

fn stage_dir(from: &Path, to: &Path, what: &str) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(to);
    copy_dir(from, to).map_err(|e| {
        format!(
            "copy {} {} -> {}: {}",
            what,
            from.display(),
            to.display(),
            e
        )
    })
}

/// Check the staged world copy against the manifest before it replaces the
/// live world (manifest paths are relative to the backup root).
fn verify_world_copy(staged: &Path, level: &str, manifest: &[(String, u64)]) -> Result<(), String> {
    if !staged.join("level.dat").is_file() {
        return Err(format!(
            "staged world {} is missing level.dat",
            staged.display()
        ));
    }
    let prefix = format!("{}/", level);
    let mut problems: Vec<String> = Vec::new();
    for (rel, size) in manifest {
        let Some(inner) = rel.strip_prefix(&prefix) else {
            continue;
        };
        match std::fs::metadata(staged.join(inner)) {
            Ok(m) if m.len() == *size => {}
            Ok(m) => problems.push(format!("{}: {} bytes, expected {}", inner, m.len(), size)),
            Err(_) => problems.push(format!("{}: missing", inner)),
        }
        if problems.len() >= 5 {
            problems.push("…".into());
            break;
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "restore verification failed: {}",
            problems.join(", ")
        ))
    }
}

pub fn restore_backup(cfg: &Config, name: &str) -> Result<String, String> {
    if !crate::core::find_server_processes(cfg).is_empty() {
        return Err("stop the server first".into());
    }
    let source = root(cfg).join(name);
    let level = level_name(cfg);
    let manifest = verify_backup(&source, &level)?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let world = cfg.sp(&[&level]);
    let staging = cfg.sp(&[&format!(".{}.restore-{}", level, stamp)]);

    // Stage and verify the world first; the live world is only swapped once
    // the copy is known to be complete.
    if let Err(e) = stage_dir(&source.join(&level), &staging, "world")
        .and_then(|_| verify_world_copy(&staging, &level, &manifest))
    {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }

    // Full backups also captured mods/config; swap them with rollback.
    let mut swapped: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for dir in ["mods", "config", "defaultconfigs"] {
        let src = source.join(dir);
        if !src.is_dir() {
            continue;
        }
        let dest = cfg.sp(&[dir]);
        let staged = cfg.sp(&[&format!(".{}.restore-{}", dir, stamp)]);
        let swap = stage_dir(&src, &staged, dir).and_then(|_| {
            let aside = if dest.exists() {
                let aside = aside_path(cfg, &format!("{}.pre-restore-{}", dir, stamp));
                std::fs::rename(&dest, &aside).map_err(|e| format!("move {} aside: {}", dir, e))?;
                Some(aside)
            } else {
                None
            };
            if let Err(e) = std::fs::rename(&staged, &dest) {
                if let Some(aside) = &aside {
                    let _ = std::fs::rename(aside, &dest);
                }
                return Err(format!("swap in {}: {}", dir, e));
            }
            swapped.push((dest, aside));
            Ok(())
        });
        if let Err(e) = swap {
            let _ = std::fs::remove_dir_all(&staged);
            for (dest, aside) in swapped.iter().rev() {
                let _ = std::fs::remove_dir_all(dest);
                if let Some(aside) = aside {
                    let _ = std::fs::rename(aside, dest);
                }
            }
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    }

    // Swap the world in last; the previous one stays on disk.
    let aside = aside_path(cfg, &format!("{}.pre-restore-{}", level, stamp));
    if world.exists() {
        std::fs::rename(&world, &aside).map_err(|e| format!("move current world aside: {}", e))?;
    }
    if let Err(e) = std::fs::rename(&staging, &world) {
        let _ = std::fs::remove_dir_all(&staging);
        if aside.exists() {
            let _ = std::fs::rename(&aside, &world);
        }
        return Err(format!("swap in restored world: {}", e));
    }

    // Plain config files last: small, and a failure names the file.
    let mut copied = 0;
    for file in [
        "server.properties",
        "whitelist.json",
        "ops.json",
        "banned-players.json",
        "banned-ips.json",
        "usercache.json",
        "eula.txt",
    ] {
        let src = source.join(file);
        if src.is_file() {
            std::fs::copy(&src, cfg.sp(&[file]))
                .map_err(|e| format!("copy {} back: {}", file, e))?;
            copied += 1;
        }
    }
    let world_files = manifest
        .iter()
        .filter(|(p, _)| p.starts_with(&format!("{}/", level)))
        .count();
    Ok(format!(
        "restored {} ({} world files verified, {} config files, previous world: {})",
        name,
        world_files,
        copied,
        aside.display()
    ))
}

pub fn prune_backups(cfg: &Config, keep: usize) -> Result<String, String> {
    let items = list_backups(cfg);
    let mut removed = 0;
    let mut errors: Vec<String> = Vec::new();
    for item in items.iter().skip(keep) {
        match std::fs::remove_dir_all(&item.path) {
            Ok(()) => removed += 1,
            Err(e) => errors.push(format!("{}: {}", item.name, e)),
        }
    }
    if errors.is_empty() {
        Ok(format!("removed {} old backup(s)", removed))
    } else {
        Err(format!(
            "removed {} backup(s), failed to remove: {}",
            removed,
            errors.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config(tag: &str) -> Config {
        let dir = std::env::temp_dir().join(format!("mcctl-backup-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("world")).unwrap();
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        std::fs::write(dir.join("world/level.dat"), "original").unwrap();
        std::fs::write(dir.join("mods/test.jar"), "jar").unwrap();
        std::fs::write(dir.join("server.properties"), "level-name=world\n").unwrap();
        Config {
            server_dir: dir.to_string_lossy().into_owned(),
            backup_dir: dir.join("backups").to_string_lossy().into_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn full_backup_restores_world_and_mods() {
        let cfg = temp_config("full");
        let msg = create_backup(&cfg, "full", true).unwrap();
        assert!(msg.contains("created"));
        let backups = list_backups(&cfg);
        assert_eq!(backups.len(), 1);
        assert!(backups[0].full);

        // Change both the world and the mods after the backup.
        std::fs::write(cfg.sp(&["world/level.dat"]), "changed").unwrap();
        std::fs::write(cfg.sp(&["mods/test.jar"]), "changed").unwrap();
        std::fs::write(cfg.sp(&["mods/extra.jar"]), "extra").unwrap();

        restore_backup(&cfg, &backups[0].name).unwrap();
        assert_eq!(
            std::fs::read_to_string(cfg.sp(&["world/level.dat"])).unwrap(),
            "original"
        );
        assert_eq!(
            std::fs::read_to_string(cfg.sp(&["mods/test.jar"])).unwrap(),
            "jar"
        );
        assert!(
            !cfg.sp(&["mods/extra.jar"]).exists(),
            "restored mods must replace the live set"
        );
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn rapid_backups_get_unique_directories() {
        let cfg = temp_config("rapid");
        create_backup(&cfg, "x", false).unwrap();
        create_backup(&cfg, "x", false).unwrap();
        let backups = list_backups(&cfg);
        assert_eq!(backups.len(), 2, "same-second backups must not merge");
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[cfg(unix)]
    #[test]
    fn failed_backup_leaves_no_partial_directory() {
        use std::os::unix::fs::PermissionsExt;
        let cfg = temp_config("atomic");
        let bad = cfg.sp(&["world", "secret.dat"]);
        std::fs::write(&bad, "data").unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).unwrap();
        let Err(err) = create_backup(&cfg, "", false) else {
            // Running as root cannot be denied by permissions.
            let _ = std::fs::remove_dir_all(&cfg.server_dir);
            return;
        };
        assert!(err.contains("copy world"), "{}", err);
        let entries: Vec<String> = std::fs::read_dir(root(&cfg))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            entries.is_empty(),
            "a failed backup must not leave anything behind: {:?}",
            entries
        );
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn restore_rejects_corrupt_backup_and_keeps_world() {
        let cfg = temp_config("corrupt");
        create_backup(&cfg, "", false).unwrap();
        let backup = list_backups(&cfg).remove(0);
        // Truncate a file the manifest recorded.
        std::fs::write(backup.path.join("world/level.dat"), "x").unwrap();
        std::fs::write(cfg.sp(&["world/level.dat"]), "changed").unwrap();
        let err = restore_backup(&cfg, &backup.name).unwrap_err();
        assert!(err.contains("verification failed"), "{}", err);
        assert_eq!(
            std::fs::read_to_string(cfg.sp(&["world/level.dat"])).unwrap(),
            "changed",
            "a rejected restore must not touch the live world"
        );
        let leftovers: Vec<String> = std::fs::read_dir(&cfg.server_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("restore-"))
            .collect();
        assert!(leftovers.is_empty(), "staging left behind: {:?}", leftovers);
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn restore_rejects_backup_without_world() {
        let cfg = temp_config("noworld");
        create_backup(&cfg, "", false).unwrap();
        let backup = list_backups(&cfg).remove(0);
        std::fs::remove_file(backup.path.join("world/level.dat")).unwrap();
        let err = restore_backup(&cfg, &backup.name).unwrap_err();
        assert!(err.contains("level.dat"), "{}", err);
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn backup_restores_nested_and_config_files() {
        let cfg = temp_config("nested");
        std::fs::create_dir_all(cfg.sp(&["world/region"])).unwrap();
        std::fs::write(cfg.sp(&["world/region/r.0.0.mca"]), "region").unwrap();
        std::fs::write(cfg.sp(&["ops.json"]), "[{\"name\":\"Steve\"}]").unwrap();
        create_backup(&cfg, "", false).unwrap();
        let backup = list_backups(&cfg).remove(0);
        std::fs::remove_dir_all(cfg.sp(&["world/region"])).unwrap();
        std::fs::write(cfg.sp(&["ops.json"]), "[]").unwrap();
        let msg = restore_backup(&cfg, &backup.name).unwrap();
        assert!(msg.contains("verified"), "{}", msg);
        assert_eq!(
            std::fs::read_to_string(cfg.sp(&["world/region/r.0.0.mca"])).unwrap(),
            "region"
        );
        assert_eq!(
            std::fs::read_to_string(cfg.sp(&["ops.json"])).unwrap(),
            "[{\"name\":\"Steve\"}]"
        );
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn legacy_backup_without_manifest_restores() {
        let cfg = temp_config("legacy");
        create_backup(&cfg, "", false).unwrap();
        let backup = list_backups(&cfg).remove(0);
        // Older backups only carried the summary info.
        std::fs::write(
            backup.path.join("backup-info.json"),
            "{\"created\":\"x\",\"full\":false}\n",
        )
        .unwrap();
        std::fs::write(cfg.sp(&["world/level.dat"]), "changed").unwrap();
        restore_backup(&cfg, &backup.name).unwrap();
        assert_eq!(
            std::fs::read_to_string(cfg.sp(&["world/level.dat"])).unwrap(),
            "original"
        );
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn prune_keeps_newest_backups() {
        let cfg = temp_config("prune");
        create_backup(&cfg, "a", false).unwrap();
        create_backup(&cfg, "b", false).unwrap();
        create_backup(&cfg, "c", false).unwrap();
        assert_eq!(list_backups(&cfg).len(), 3);
        let msg = prune_backups(&cfg, 1).unwrap();
        assert!(msg.contains("removed 2"), "{}", msg);
        assert_eq!(list_backups(&cfg).len(), 1);
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn world_backup_does_not_touch_mods() {
        let cfg = temp_config("world");
        let msg = create_backup(&cfg, "world", false).unwrap();
        assert!(msg.contains("created"));
        let backups = list_backups(&cfg);
        assert!(!backups[0].full);
        std::fs::write(cfg.sp(&["mods/test.jar"]), "changed").unwrap();
        restore_backup(&cfg, &backups[0].name).unwrap();
        assert_eq!(
            std::fs::read_to_string(cfg.sp(&["mods/test.jar"])).unwrap(),
            "changed",
            "world backups must leave mods alone"
        );
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }
}
