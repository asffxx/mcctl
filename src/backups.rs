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
    let level = read_properties(cfg)
        .get("level-name")
        .cloned()
        .unwrap_or_else(|| "world".into());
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
    // Two backups started in the same second must not merge into one folder.
    let mut name = base.clone();
    let mut dest = root(cfg).join(&name);
    let mut n = 2;
    while dest.exists() {
        name = format!("{}-{}", base, n);
        dest = root(cfg).join(&name);
        n += 1;
    }
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    copy_dir(&world, &dest.join(&level)).map_err(|e| e.to_string())?;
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
            let _ = std::fs::copy(src, dest.join(file));
        }
    }
    if full {
        for dir in ["mods", "config", "defaultconfigs"] {
            let src = cfg.sp(&[dir]);
            if src.is_dir() {
                let _ = copy_dir(&src, &dest.join(dir));
            }
        }
    }
    let _ = std::fs::write(
        dest.join("backup-info.json"),
        format!(
            "{{\"created\":{},\"label\":{},\"full\":{}}}\n",
            serde_json::to_string(&stamp).unwrap_or_else(|_| "\"\"".into()),
            serde_json::to_string(&label).unwrap_or_else(|_| "\"\"".into()),
            full
        ),
    );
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

pub fn restore_backup(cfg: &Config, name: &str) -> Result<String, String> {
    if !crate::core::find_server_processes(cfg).is_empty() {
        return Err("stop the server first".into());
    }
    let source = root(cfg).join(name);
    if !source.is_dir() {
        return Err(format!("backup not found: {}", name));
    }
    let level = read_properties(cfg)
        .get("level-name")
        .cloned()
        .unwrap_or_else(|| "world".into());
    let world = cfg.sp(&[&level]);
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let moved = if world.exists() {
        let aside = aside_path(cfg, &format!("{}.pre-restore-{}", level, stamp));
        std::fs::rename(&world, &aside).map_err(|e| e.to_string())?;
        aside
    } else {
        cfg.sp(&[&format!("{}.pre-restore-{}", level, stamp)])
    };
    if let Err(e) = copy_dir(&source.join(&level), &world) {
        // copy_dir may have left a partial world behind; clear it before
        // putting the original world back.
        if moved.exists() {
            let _ = std::fs::remove_dir_all(&world);
            let _ = std::fs::rename(&moved, &world);
        }
        return Err(e.to_string());
    }
    // Full backups also captured mods/config; restore them so the world and
    // its code/config stay in sync.
    for dir in ["mods", "config", "defaultconfigs"] {
        let src = source.join(dir);
        if !src.is_dir() {
            continue;
        }
        let dest = cfg.sp(&[dir]);
        let mut moved_aside = None;
        if dest.exists() {
            let aside = aside_path(cfg, &format!("{}.pre-restore-{}", dir, stamp));
            if std::fs::rename(&dest, &aside).is_ok() {
                moved_aside = Some(aside);
            }
        }
        if let Err(e) = copy_dir(&src, &dest) {
            let _ = std::fs::remove_dir_all(&dest);
            if let Some(aside) = moved_aside {
                let _ = std::fs::rename(&aside, &dest);
            }
            return Err(e.to_string());
        }
    }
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
            let _ = std::fs::copy(src, cfg.sp(&[file]));
        }
    }
    Ok(format!(
        "restored {} (previous world: {})",
        name,
        moved.display()
    ))
}

pub fn prune_backups(cfg: &Config, keep: usize) -> Result<String, String> {
    let items = list_backups(cfg);
    let mut removed = 0;
    for item in items.iter().skip(keep) {
        if std::fs::remove_dir_all(&item.path).is_ok() {
            removed += 1;
        }
    }
    Ok(format!("removed {} old backup(s)", removed))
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
