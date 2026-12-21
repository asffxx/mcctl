//! World inspection: disk usage by dimension/folder, missing-file checks,
//! cleanup suggestions (never deleting anything) and Chunky integration.
use crate::config::Config;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct FolderUsage {
    pub path: String,
    pub bytes: u64,
    pub files: usize,
}

#[derive(Debug, Clone)]
pub struct DimensionUsage {
    pub name: String,
    pub exists: bool,
    pub bytes: u64,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct CleanupItem {
    pub what: String,
    pub detail: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct WorldReport {
    pub level: String,
    pub world_exists: bool,
    pub total_bytes: u64,
    pub folders: Vec<FolderUsage>,
    pub dimensions: Vec<DimensionUsage>,
    pub checks: Vec<Check>,
    pub warnings: Vec<String>,
    pub cleanup: Vec<CleanupItem>,
}

#[derive(Debug, Clone, Default)]
pub struct ChunkyInfo {
    pub installed: bool,
    pub jar: Option<String>,
    pub progress: Option<f32>,
}

fn walk(dir: &Path) -> (u64, usize) {
    let mut bytes = 0u64;
    let mut files = 0usize;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let (b, f) = walk(&path);
            bytes += b;
            files += f;
        } else if let Ok(meta) = std::fs::metadata(&path) {
            bytes += meta.len();
            files += 1;
        }
    }
    (bytes, files)
}

fn level_name(cfg: &Config) -> String {
    crate::core::read_properties(cfg)
        .get("level-name")
        .cloned()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "world".into())
}

/// Inspect the active world without modifying anything.
pub fn inspect(cfg: &Config) -> WorldReport {
    let level = level_name(cfg);
    let world = cfg.sp(&[&level]);
    let mut report = WorldReport {
        level: level.clone(),
        world_exists: world.is_dir(),
        ..Default::default()
    };
    if !report.world_exists {
        report.checks.push(Check {
            name: "world folder".into(),
            ok: false,
            detail: format!("missing: {}", world.display()),
        });
        report
            .warnings
            .push(format!("World folder '{}' does not exist.", level));
        return report;
    }

    // Per top-level entry usage, largest first.
    if let Ok(entries) = std::fs::read_dir(&world) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let (bytes, files) = if path.is_dir() {
                walk(&path)
            } else {
                (std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0), 1)
            };
            report.total_bytes += bytes;
            report.folders.push(FolderUsage {
                path: name,
                bytes,
                files,
            });
        }
    }
    report
        .folders
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));

    // Dimensions: modern layout nests DIM-1 / DIM1 inside the world folder;
    // older servers used sibling world_nether / world_the_end folders.
    let dims = [
        ("Overworld", world.clone(), level.clone()),
        (
            "Nether",
            if world.join("DIM-1").is_dir() {
                world.join("DIM-1")
            } else {
                cfg.sp(&[&format!("{}_nether", level)])
            },
            "DIM-1".to_string(),
        ),
        (
            "End",
            if world.join("DIM1").is_dir() {
                world.join("DIM1")
            } else {
                cfg.sp(&[&format!("{}_the_end", level)])
            },
            "DIM1".to_string(),
        ),
    ];
    let dim_nether = world
        .join("DIM-1")
        .is_dir()
        .then(|| walk(&world.join("DIM-1")).0);
    let dim_end = world
        .join("DIM1")
        .is_dir()
        .then(|| walk(&world.join("DIM1")).0);
    for (i, (name, path, _)) in dims.iter().enumerate() {
        let exists = path.is_dir();
        let bytes = if !exists {
            0
        } else if i == 0 {
            report
                .total_bytes
                .saturating_sub(dim_nether.unwrap_or(0))
                .saturating_sub(dim_end.unwrap_or(0))
        } else if i == 1 {
            dim_nether.unwrap_or(0)
        } else {
            dim_end.unwrap_or(0)
        };
        report.dimensions.push(DimensionUsage {
            name: name.to_string(),
            exists,
            bytes,
        });
    }

    // Checks for missing / incomplete worlds.
    let level_dat = world.join("level.dat");
    let level_ok = level_dat.is_file()
        && std::fs::metadata(&level_dat)
            .map(|m| m.len() > 0)
            .unwrap_or(false);
    report.checks.push(Check {
        name: "level.dat".into(),
        ok: level_ok,
        detail: if level_ok {
            "present".into()
        } else if level_dat.exists() {
            "empty or unreadable".into()
        } else {
            "missing".into()
        },
    });
    if !level_ok {
        report
            .warnings
            .push("level.dat is missing or empty - the world may be incomplete.".into());
    }

    let region = world.join("region");
    let mut mca = 0usize;
    let mut empty_mca = 0usize;
    if let Ok(entries) = std::fs::read_dir(&region) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "mca") {
                mca += 1;
                if std::fs::metadata(&path)
                    .map(|m| m.len() == 0)
                    .unwrap_or(true)
                {
                    empty_mca += 1;
                }
            }
        }
    }
    report.checks.push(Check {
        name: "region files".into(),
        ok: mca > 0 && empty_mca == 0,
        detail: if mca == 0 {
            "no .mca files in region/".into()
        } else if empty_mca > 0 {
            format!("{} region file(s) are 0 bytes", empty_mca)
        } else {
            format!("{} region file(s)", mca)
        },
    });
    if empty_mca > 0 {
        report.warnings.push(format!(
            "{} zero-byte region file(s) found - an interrupted save or import may be incomplete.",
            empty_mca
        ));
    }

    // Interrupted/partial files anywhere in the world tree.
    let mut partial: Vec<PathBuf> = Vec::new();
    collect_partial(&world, &mut partial);
    report.checks.push(Check {
        name: "partial files".into(),
        ok: partial.is_empty(),
        detail: if partial.is_empty() {
            "none".into()
        } else {
            format!("{} leftover .part/.tmp file(s)", partial.len())
        },
    });
    if !partial.is_empty() {
        report
            .warnings
            .push("Leftover .part/.tmp files suggest an interrupted copy or import.".into());
    }

    // Cleanup suggestions only: nothing is removed by inspect().
    let partial_bytes: u64 = partial
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
        .sum();
    if !partial.is_empty() {
        report.cleanup.push(CleanupItem {
            what: "partial files".into(),
            detail: format!("{} .part/.tmp leftovers", partial.len()),
            bytes: partial_bytes,
        });
    }
    let crash_dir = cfg.sp(&["crash-reports"]);
    let (crash_bytes, crash_files) = walk(&crash_dir);
    if crash_files > 0 {
        report.cleanup.push(CleanupItem {
            what: "crash reports".into(),
            detail: format!("{} file(s) in crash-reports/", crash_files),
            bytes: crash_bytes,
        });
    }
    let logs_dir = cfg.sp(&["logs"]);
    let mut old_logs = 0usize;
    let mut old_log_bytes = 0u64;
    if let Ok(entries) = std::fs::read_dir(&logs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(".log.gz"))
            {
                old_logs += 1;
                old_log_bytes += std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    if old_logs > 0 {
        report.cleanup.push(CleanupItem {
            what: "compressed logs".into(),
            detail: format!("{} archived .log.gz file(s)", old_logs),
            bytes: old_log_bytes,
        });
    }
    // Leftover "moved aside" folders from backup restores.
    if let Ok(entries) = std::fs::read_dir(cfg.sp(&[])) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if path.is_dir() && name.contains(".pre-restore-") {
                let (bytes, files) = walk(&path);
                report.cleanup.push(CleanupItem {
                    what: "old restore copy".into(),
                    detail: format!("{} ({} file(s))", name, files),
                    bytes,
                });
            }
        }
    }
    report
}

fn collect_partial(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_partial(&path, out);
            if out.len() > 200 {
                return;
            }
        } else if path
            .extension()
            .is_some_and(|e| e == "part" || e == "tmp" || e == "temp")
        {
            out.push(path);
        }
    }
}

/// Locate a Chunky jar in the server folder or plugins/.
pub fn chunky_info(cfg: &Config, log_lines: &[String]) -> ChunkyInfo {
    let mut jar = None;
    for dir in [cfg.sp(&[]), cfg.sp(&["plugins"])] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("chunky"))
            })
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jar")))
            .collect();
        names.sort();
        if let Some(first) = names.into_iter().next() {
            jar = Some(first);
            break;
        }
    }
    let progress = chunky_progress(log_lines);
    ChunkyInfo {
        installed: jar.is_some(),
        jar: jar.map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        }),
        progress,
    }
}

/// Parse the most recent Chunky progress percentage from log/console lines.
pub fn chunky_progress(lines: &[String]) -> Option<f32> {
    for line in lines.iter().rev() {
        let low = line.to_lowercase();
        if !low.contains("chunky") {
            continue;
        }
        // Skip the command echo ("chunky start").
        if !low.contains('%') {
            continue;
        }
        // Find the last "NN.N%" token on the line.
        let mut found = None;
        for token in low.split(|c: char| c.is_whitespace() || c == '[' || c == ']' || c == ',') {
            if let Some(num) = token.strip_suffix('%')
                && let Ok(value) = num.parse::<f32>()
            {
                found = Some(value.clamp(0.0, 100.0));
            }
        }
        if found.is_some() {
            return found;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cfg(tag: &str) -> Config {
        let dir = std::env::temp_dir().join(format!("mcctl-world-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("world/region")).unwrap();
        std::fs::create_dir_all(dir.join("world/DIM-1/region")).unwrap();
        std::fs::create_dir_all(dir.join("world/DIM1/region")).unwrap();
        std::fs::create_dir_all(dir.join("crash-reports")).unwrap();
        std::fs::write(dir.join("server.properties"), "level-name=world\n").unwrap();
        std::fs::write(dir.join("world/level.dat"), b"level").unwrap();
        std::fs::write(dir.join("world/region/r.0.0.mca"), vec![1u8; 100]).unwrap();
        std::fs::write(dir.join("world/DIM-1/region/r.0.0.mca"), vec![1u8; 30]).unwrap();
        std::fs::write(dir.join("world/DIM1/region/r.0.0.mca"), vec![1u8; 20]).unwrap();
        Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn reports_usage_by_dimension_and_folder() {
        let cfg = temp_cfg("usage");
        let report = inspect(&cfg);
        assert!(report.world_exists);
        assert_eq!(report.level, "world");
        assert_eq!(report.dimensions.len(), 3);
        assert!(report.dimensions.iter().all(|d| d.exists));
        let nether = report
            .dimensions
            .iter()
            .find(|d| d.name == "Nether")
            .unwrap();
        assert_eq!(nether.bytes, 30);
        let end = report.dimensions.iter().find(|d| d.name == "End").unwrap();
        assert_eq!(end.bytes, 20);
        let region = report.folders.iter().find(|f| f.path == "region").unwrap();
        assert_eq!(region.files, 1);
        assert!(report.total_bytes >= 150);
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn warns_about_missing_world_and_incomplete_files() {
        let cfg = temp_cfg("missing");
        std::fs::write(cfg.sp(&["world/region/r.0.1.part"]), "partial").unwrap();
        std::fs::write(cfg.sp(&["world/region/r.0.2.mca"]), "").unwrap();
        let report = inspect(&cfg);
        assert!(report.warnings.iter().any(|w| w.contains("zero-byte")));
        assert!(report.warnings.iter().any(|w| w.contains(".part")));
        assert!(report.checks.iter().any(|c| c.name == "level.dat" && c.ok));
        let _ = std::fs::remove_dir_all(&cfg.server_dir);

        let empty = temp_cfg("missing-world");
        let _ = std::fs::remove_dir_all(empty.sp(&["world"]));
        let report = inspect(&empty);
        assert!(!report.world_exists);
        assert!(!report.checks.iter().all(|c| c.ok));
        let _ = std::fs::remove_dir_all(&empty.server_dir);
    }

    #[test]
    fn suggests_cleanup_without_deleting_anything() {
        let cfg = temp_cfg("cleanup");
        let crash = cfg.sp(&["crash-reports/crash-1.txt"]);
        std::fs::write(&crash, "boom").unwrap();
        std::fs::write(cfg.sp(&["world/leftover.tmp"]), "partial").unwrap();
        let report = inspect(&cfg);
        assert!(report.cleanup.iter().any(|c| c.what == "crash reports"));
        assert!(report.cleanup.iter().any(|c| c.what == "partial files"));
        assert!(crash.is_file());
        assert!(cfg.sp(&["world/leftover.tmp"]).is_file());
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn detects_chunky_and_parses_progress() {
        let cfg = temp_cfg("chunky");
        let with_chunky = chunky_info(&cfg, &[]);
        assert!(!with_chunky.installed);
        std::fs::create_dir_all(cfg.sp(&["plugins"])).unwrap();
        std::fs::write(cfg.sp(&["plugins/Chunky-1.4.16.jar"]), "jar").unwrap();
        let lines = vec![
            "Chunky: Starting task".to_string(),
            "[Chunky] Pregeneration 42.5% done".to_string(),
            "Chunky: 55%".to_string(),
            "other line 99%".to_string(),
        ];
        let info = chunky_info(&cfg, &lines);
        assert!(info.installed);
        assert_eq!(info.jar.as_deref(), Some("Chunky-1.4.16.jar"));
        assert_eq!(info.progress, Some(55.0));
        assert_eq!(chunky_progress(&["no tasks".into()]), None);
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }
}
