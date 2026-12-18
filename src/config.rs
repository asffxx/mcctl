//! Config shared with the Python mcctl CLI (same ~/.config/mcctl/config.json).
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/home/neil"))
}

/// Expand a leading `~` the way the Python CLI does (`Path.expanduser`).
pub(crate) fn expand_home(value: &str) -> PathBuf {
    if value == "~" {
        home()
    } else if let Some(rest) = value.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(value)
    }
}

fn detect_server_dir() -> String {
    // Prefer the conventional names first, then scan common parents in a
    // stable order. Scanning first made detection depend on directory order.
    let candidates = [
        home().join("Minecraft Server"),
        home().join("minecraft-server"),
        home().join("mcserver"),
        home().join("server"),
        home().join("Projects").join("Minecraft Server"),
    ];
    for dir in &candidates {
        if dir.join("server.properties").is_file() {
            return dir.to_string_lossy().into_owned();
        }
    }
    for base in [home().join("Projects"), home().join("Desktop"), home()] {
        if let Ok(entries) = std::fs::read_dir(base) {
            let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            paths.sort();
            for p in paths {
                if p.is_dir() && p.join("server.properties").is_file() {
                    return p.to_string_lossy().into_owned();
                }
            }
        }
    }
    home()
        .join("Minecraft Server")
        .to_string_lossy()
        .into_owned()
}

fn d_server_dir() -> String {
    detect_server_dir()
}
fn d_true() -> bool {
    true
}
fn d_theme() -> String {
    "synthwave".into()
}
fn d_icons() -> String {
    detect_icon_style()
}

pub fn detect_icon_style() -> String {
    if let Ok(out) = std::process::Command::new("fc-list").output() {
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        if text.contains("nerd font") {
            return "nerd".into();
        }
    }
    "unicode".into()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Rcon {
    #[serde(default = "d_host")]
    pub host: String,
    #[serde(default = "d_rport")]
    pub port: u16,
    #[serde(default = "d_empty")]
    pub password: String,
}
fn d_host() -> String {
    "127.0.0.1".into()
}
fn d_rport() -> u16 {
    25575
}
fn d_empty() -> String {
    String::new()
}
impl Default for Rcon {
    fn default() -> Self {
        Self {
            host: d_host(),
            port: d_rport(),
            password: d_empty(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    #[serde(default = "d_server_dir")]
    pub server_dir: String,
    #[serde(default = "d_tmux")]
    pub tmux_session: String,
    #[serde(default = "d_java")]
    pub java: String,
    #[serde(default = "d_jvm")]
    pub jvm_args: String,
    #[serde(default = "d_auto")]
    pub jar: String,
    #[serde(default = "d_auto_mode")]
    pub console_mode: String,
    #[serde(default)]
    pub rcon: Rcon,
    #[serde(default = "d_host")]
    pub ping_host: String,
    #[serde(default = "d_pport")]
    pub ping_port: u16,
    #[serde(default)]
    pub backup_dir: String,
    #[serde(default = "d_keep")]
    pub backup_keep: usize,
    #[serde(default = "d_true")]
    pub color: bool,
    #[serde(default)]
    pub extra_commands: Vec<Value>,
    #[serde(default = "d_theme")]
    pub ui_theme: String,
    #[serde(default = "d_icons")]
    pub ui_icons: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
fn d_tmux() -> String {
    "mcserver".into()
}
fn d_java() -> String {
    "java".into()
}
fn d_jvm() -> String {
    "-Xms2G -Xmx4G".into()
}
fn d_auto() -> String {
    "auto".into()
}
fn d_auto_mode() -> String {
    "auto".into()
}
fn d_pport() -> u16 {
    25565
}
fn d_keep() -> usize {
    10
}

impl Default for Config {
    fn default() -> Self {
        let server_dir = d_server_dir();
        let backup_dir = Path::new(&server_dir)
            .join("backups")
            .to_string_lossy()
            .into_owned();
        Self {
            server_dir,
            tmux_session: d_tmux(),
            java: d_java(),
            jvm_args: d_jvm(),
            jar: d_auto(),
            console_mode: d_auto_mode(),
            rcon: Rcon::default(),
            ping_host: d_host(),
            ping_port: d_pport(),
            backup_dir,
            backup_keep: d_keep(),
            color: true,
            extra_commands: Vec::new(),
            ui_theme: d_theme(),
            ui_icons: d_icons(),
            extra: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        let dir = dirs::config_dir().unwrap_or_else(|| home().join(".config"));
        dir.join("mcctl").join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let mut cfg: Self = serde_json::from_str(&text).unwrap_or_default();
                if cfg.backup_dir.is_empty() {
                    // Derive the default from the configured server folder so
                    // both can never point at different servers.
                    cfg.backup_dir = Path::new(&cfg.server_dir)
                        .join("backups")
                        .to_string_lossy()
                        .into_owned();
                }
                cfg
            }
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self).unwrap_or_default();
        // Write to a sibling temp file then rename, so an interrupted save
        // cannot leave a truncated config.json behind.
        let tmp = path.with_file_name("config.json.tmp");
        std::fs::write(&tmp, text + "\n")?;
        std::fs::rename(&tmp, &path)
    }

    pub fn sp(&self, parts: &[&str]) -> PathBuf {
        let mut p = expand_home(&self.server_dir);
        for part in parts {
            p.push(part);
        }
        p
    }

    pub fn set(&mut self, key: &str, value: String) {
        match key {
            "server_dir" => {
                let old_default = Path::new(&self.server_dir)
                    .join("backups")
                    .to_string_lossy()
                    .into_owned();
                if self.backup_dir.is_empty() || self.backup_dir == old_default {
                    self.backup_dir = Path::new(&value)
                        .join("backups")
                        .to_string_lossy()
                        .into_owned();
                }
                self.server_dir = value;
            }
            "tmux_session" => self.tmux_session = value,
            "java" => self.java = value,
            "jvm_args" => self.jvm_args = value,
            "jar" => self.jar = value,
            "console_mode" => self.console_mode = value,
            "ping_host" => self.ping_host = value,
            "ping_port" => self.ping_port = value.parse().unwrap_or(self.ping_port),
            "backup_dir" => self.backup_dir = value,
            "backup_keep" => self.backup_keep = value.parse().unwrap_or(self.backup_keep),
            "ui_theme" => self.ui_theme = value,
            "ui_icons" => self.ui_icons = value,
            "rcon.password" => self.rcon.password = value,
            "rcon.host" => self.rcon.host = value,
            "rcon.port" => self.rcon.port = value.parse().unwrap_or(self.rcon.port),
            _ => {
                self.extra.insert(key.to_string(), Value::String(value));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sp_expands_tilde_and_joins_parts() {
        let cfg = Config {
            server_dir: "~/mc-test".into(),
            ..Default::default()
        };
        let path = cfg.sp(&["world", "level.dat"]);
        assert!(
            !path.to_string_lossy().starts_with('~'),
            "tilde must be expanded like the Python CLI"
        );
        assert!(path.ends_with("mc-test/world/level.dat"));
    }

    #[test]
    fn missing_backup_dir_falls_back_to_server_dir() {
        let json = r#"{"server_dir":"/tmp/mc-test"}"#;
        let mut cfg: Config = serde_json::from_str(json).unwrap();
        assert!(cfg.backup_dir.is_empty());
        // Mirror Config::load's derivation.
        if cfg.backup_dir.is_empty() {
            cfg.backup_dir = Path::new(&cfg.server_dir)
                .join("backups")
                .to_string_lossy()
                .into_owned();
        }
        assert_eq!(
            Path::new(&cfg.backup_dir),
            Path::new("/tmp/mc-test").join("backups")
        );
    }
}
