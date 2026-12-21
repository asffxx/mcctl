//! Setup diagnostics shared by the Doctor view and `mcctl doctor`.
use crate::config::Config;
use crate::core;
use std::path::Path;

/// One check: label, whether it passed, and a short detail.
pub type Check = (String, bool, String);

pub fn checks(cfg: &Config) -> Vec<Check> {
    checks_with_config(cfg, &Config::path())
}

/// Like `checks`, but reports the config file the caller actually loaded
/// (the CLI's `--config`).
pub fn checks_with_config(cfg: &Config, config_path: &Path) -> Vec<Check> {
    let props = core::read_properties(cfg);
    let eula = std::fs::read_to_string(cfg.sp(&["eula.txt"]))
        .unwrap_or_default()
        .contains("eula=true");
    let world = cfg
        .sp(&[props
            .get("level-name")
            .map(String::as_str)
            .unwrap_or("world")])
        .is_dir();
    let java = java_available(&cfg.java);
    #[cfg(unix)]
    let console = {
        let tmux = std::process::Command::new("tmux")
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        ("tmux".to_string(), tmux, "installed".to_string())
    };
    #[cfg(windows)]
    let console = {
        let rcon = props
            .get("enable-rcon")
            .map(|v| v == "true")
            .unwrap_or(false)
            && !cfg.rcon.password.is_empty();
        ("RCON".to_string(), rcon, "configured".to_string())
    };
    vec![
        (
            "server.properties".into(),
            cfg.sp(&["server.properties"]).is_file(),
            "present".into(),
        ),
        ("EULA".into(), eula, "accepted".into()),
        ("World".into(), world, "found".into()),
        ("Java".into(), java, "available".into()),
        console,
        ("Config".into(), config_path.is_file(), "saved".into()),
    ]
}

pub fn healthy(checks: &[Check]) -> bool {
    checks.iter().all(|(_, ok, _)| *ok)
}

/// Run `java -version` with a short timeout: a broken or blocking binary must
/// not hang the Doctor view or `mcctl doctor`.
fn java_available(java: &str) -> bool {
    use std::time::{Duration, Instant};
    let mut child = match std::process::Command::new(java)
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_report_a_scratch_server() {
        let dir = std::env::temp_dir().join(format!("mcctl-doctor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("world")).unwrap();
        std::fs::write(dir.join("server.properties"), "level-name=world\n").unwrap();
        std::fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let first = checks(&cfg);
        let find = |name: &str| first.iter().find(|(n, _, _)| n == name).cloned().unwrap();
        assert!(find("server.properties").1);
        assert!(find("EULA").1);
        assert!(find("World").1);

        std::fs::remove_dir_all(dir.join("world")).unwrap();
        let after = checks(&cfg);
        assert!(!find_world(&after), "a missing world must not pass");
        assert!(!healthy(&after));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_java_is_not_available() {
        assert!(!java_available("/definitely/not/a/java"));
    }

    fn find_world(checks: &[Check]) -> bool {
        checks
            .iter()
            .find(|(n, _, _)| n == "World")
            .map(|(_, ok, _)| *ok)
            .unwrap_or(false)
    }
}
