//! Config stored at ~/.config/mcctl/config.json (or MCCTL_CONFIG).
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/home/neil"))
}

/// Expand a leading `~` to the user's home directory.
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

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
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

/// One named server instance. The top-level Config fields mirror the active
/// profile so the file always describes the active server.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Profile {
    #[serde(default)]
    pub server_dir: String,
    #[serde(default)]
    pub java: String,
    #[serde(default)]
    pub jvm_args: String,
    #[serde(default)]
    pub jar: String,
    #[serde(default)]
    pub console_mode: String,
    #[serde(default)]
    pub tmux_session: String,
    #[serde(default)]
    pub ping_host: String,
    #[serde(default)]
    pub ping_port: u16,
    #[serde(default)]
    pub backup_dir: String,
    #[serde(default)]
    pub rcon: Rcon,
}

impl Profile {
    fn from_config(cfg: &Config) -> Self {
        Self {
            server_dir: cfg.server_dir.clone(),
            java: cfg.java.clone(),
            jvm_args: cfg.jvm_args.clone(),
            jar: cfg.jar.clone(),
            console_mode: cfg.console_mode.clone(),
            tmux_session: cfg.tmux_session.clone(),
            ping_host: cfg.ping_host.clone(),
            ping_port: cfg.ping_port,
            backup_dir: cfg.backup_dir.clone(),
            rcon: cfg.rcon.clone(),
        }
    }

    fn apply_to(&self, cfg: &mut Config) {
        cfg.server_dir = self.server_dir.clone();
        cfg.java = self.java.clone();
        cfg.jvm_args = self.jvm_args.clone();
        cfg.jar = self.jar.clone();
        cfg.console_mode = self.console_mode.clone();
        cfg.tmux_session = self.tmux_session.clone();
        cfg.ping_host = self.ping_host.clone();
        cfg.ping_port = self.ping_port;
        cfg.backup_dir = self.backup_dir.clone();
        cfg.rcon = self.rcon.clone();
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
    /// Named server instances; the top-level fields mirror `active_profile`.
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
    #[serde(default)]
    pub active_profile: String,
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
            profiles: BTreeMap::new(),
            active_profile: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        // Lets a dev build test against a scratch config.
        if let Ok(path) = std::env::var("MCCTL_CONFIG")
            && !path.trim().is_empty()
        {
            return PathBuf::from(path);
        }
        let dir = dirs::config_dir().unwrap_or_else(|| home().join(".config"));
        dir.join("mcctl").join("config.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    /// Load from an explicit path (the CLI's `--config`).
    pub fn load_from(path: &Path) -> Self {
        let mut cfg = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Self::default(),
        };
        if cfg.backup_dir.is_empty() {
            // Derive the default from the configured server folder so both
            // can never point at different servers.
            cfg.backup_dir = Path::new(&cfg.server_dir)
                .join("backups")
                .to_string_lossy()
                .into_owned();
        }
        cfg.normalize_profiles();
        cfg
    }

    /// Materialize the implicit profile in memory. Read-only commands call
    /// this on load and never write the result back to disk.
    fn normalize_profiles(&mut self) {
        let name = self.profile_name();
        if !self.profiles.contains_key(&name) {
            // The top-level fields become this profile.
            self.profiles
                .insert(name.clone(), Profile::from_config(self));
        }
        self.active_profile = name;
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path())
    }

    /// Atomically write to an explicit path (the CLI's `--config`).
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self).unwrap_or_default();
        // Write to a sibling temp file then rename, so an interrupted save
        // cannot leave a truncated config.json behind.
        let tmp = path.with_file_name(format!(
            ".{}.tmp",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        std::fs::write(&tmp, text + "\n")?;
        std::fs::rename(&tmp, path)
    }

    pub fn sp(&self, parts: &[&str]) -> PathBuf {
        let mut p = expand_home(&self.server_dir);
        for part in parts {
            p.push(part);
        }
        p
    }

    /// Name of the active profile ("default" for configs that predate profiles).
    pub fn profile_name(&self) -> String {
        if self.active_profile.is_empty() {
            "default".into()
        } else {
            self.active_profile.clone()
        }
    }

    /// Store the current top-level server settings under the active profile.
    fn capture_active(&mut self) {
        let name = self.profile_name();
        let profile = Profile::from_config(self);
        self.profiles.insert(name.clone(), profile);
        self.active_profile = name;
    }

    /// Switch the active server. Returns false for an unknown name.
    pub fn switch_profile(&mut self, name: &str) -> bool {
        if !self.profiles.contains_key(name) {
            return false;
        }
        if self.profile_name() == name {
            return true;
        }
        self.capture_active();
        let Some(profile) = self.profiles.get(name).cloned() else {
            return false;
        };
        profile.apply_to(self);
        self.active_profile = name.to_string();
        true
    }

    /// The config as `name` would see it, without changing the active profile
    /// or writing anything. Returns `None` for an unknown name.
    pub fn snapshot_for(&self, name: &str) -> Option<Config> {
        let mut cfg = self.clone();
        // The top-level fields are authoritative for the active profile.
        if name != self.profile_name() {
            self.profiles.get(name)?.apply_to(&mut cfg);
        }
        cfg.active_profile = name.to_string();
        Some(cfg)
    }

    /// Save the current settings as a new profile and switch to it.
    pub fn add_profile(&mut self, name: &str) -> String {
        let name = self.unique_profile_name(name);
        self.capture_active();
        let session = self.unique_tmux_session(&name);
        let mut profile = Profile::from_config(self);
        profile.tmux_session = session.clone();
        self.profiles.insert(name.clone(), profile);
        self.active_profile = name.clone();
        self.tmux_session = session;
        name
    }

    /// Create a new profile for a server folder, reusing the current Java
    /// and JVM settings, and switch to it. The previous profile is untouched.
    pub fn add_profile_for(&mut self, base: &str, server_dir: &str) -> String {
        let name = self.unique_profile_name(base);
        self.capture_active();
        let session = self.unique_tmux_session(&name);
        let mut profile = Profile::from_config(self);
        profile.server_dir = server_dir.to_string();
        profile.jar = "auto".into();
        profile.tmux_session = session;
        profile.backup_dir = Path::new(server_dir)
            .join("backups")
            .to_string_lossy()
            .into_owned();
        self.profiles.insert(name.clone(), profile.clone());
        self.active_profile = name.clone();
        profile.apply_to(self);
        name
    }

    /// A tmux session name no other profile uses. New profiles must not
    /// inherit the active profile's session, or two servers would share one
    /// console (and stop/start would target the wrong one).
    fn unique_tmux_session(&self, name: &str) -> String {
        let clean = |s: &str| -> String {
            s.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect()
        };
        // Reuse the root session name: creating a profile while
        // "mcserver-survival" is active should yield "mcserver-paper", not
        // "mcserver-survival-paper".
        let active = clean(&self.profile_name());
        let mut base = self.tmux_session.trim().to_string();
        let stripped = base
            .strip_suffix(&format!("-{}", active))
            .map(str::to_string);
        if let Some(root) = stripped {
            base = root;
        }
        let base = clean(if base.is_empty() { "mcserver" } else { &base });
        let name = clean(name);
        let used: BTreeSet<String> = self
            .profiles
            .values()
            .map(|p| p.tmux_session.clone())
            .collect();
        let mut candidate = format!("{}-{}", base, name);
        let mut n = 2;
        while used.contains(&candidate) {
            candidate = format!("{}-{}", base, n);
            n += 1;
        }
        candidate
    }

    /// Remove a profile; if it was active, another one becomes active.
    pub fn remove_profile(&mut self, name: &str) -> bool {
        if self.profiles.len() < 2 || self.profiles.remove(name).is_none() {
            return false;
        }
        if self.profile_name() == name
            && let Some((next, profile)) = self
                .profiles
                .iter()
                .next()
                .map(|(k, v)| (k.clone(), v.clone()))
        {
            profile.apply_to(self);
            self.active_profile = next;
        }
        true
    }

    fn unique_profile_name(&self, base: &str) -> String {
        let base: String = base
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .take(32)
            .collect();
        let base = if base.is_empty() {
            "server".to_string()
        } else {
            base
        };
        let mut name = base.clone();
        let mut n = 2;
        while self.profiles.contains_key(&name) {
            name = format!("{}-{}", base, n);
            n += 1;
        }
        name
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
        // Edits belong to the active profile; keep its snapshot in sync so a
        // later switch cannot overwrite them with stale values.
        self.capture_active();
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
            "tilde must be expanded to the home directory"
        );
        assert!(path.ends_with("mc-test/world/level.dat"));
    }

    #[test]
    fn profiles_switch_and_keep_settings_per_server() {
        let mut cfg = Config {
            server_dir: "/srv/a".into(),
            java: "java17".into(),
            jvm_args: "-Xmx2G".into(),
            ..Default::default()
        };
        cfg.add_profile("a");
        cfg.set("server_dir", "/srv/b".into());
        cfg.set("java", "java21".into());
        cfg.set("jvm_args", "-Xmx8G".into());
        cfg.add_profile("b");
        cfg.set("server_dir", "/srv/c".into());

        assert_eq!(cfg.profile_name(), "b");
        assert!(cfg.switch_profile("a"));
        assert_eq!(cfg.server_dir, "/srv/b");
        assert_eq!(cfg.java, "java21");
        assert_eq!(cfg.jvm_args, "-Xmx8G");
        assert!(cfg.switch_profile("b"));
        assert_eq!(cfg.server_dir, "/srv/c");
        assert!(!cfg.switch_profile("missing"));

        // Round-trips through JSON like a real config file.
        let json = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.profiles.len(), 3);
        assert_eq!(back.profile_name(), "b");
        assert_eq!(back.profiles["a"].jvm_args, "-Xmx8G");
    }

    #[test]
    fn snapshot_for_targets_a_profile_without_switching() {
        let mut cfg = Config {
            server_dir: "/srv/a".into(),
            ..Default::default()
        };
        cfg.add_profile("a");
        cfg.set("server_dir", "/srv/b".into());
        cfg.add_profile("b");
        cfg.set("server_dir", "/srv/c".into());

        let snap = cfg.snapshot_for("a").expect("known profile");
        assert_eq!(snap.server_dir, "/srv/b");
        assert_eq!(snap.profile_name(), "a");
        // The real config is untouched.
        assert_eq!(cfg.profile_name(), "b");
        assert_eq!(cfg.server_dir, "/srv/c");
        // The active profile reads the live top-level fields.
        assert_eq!(cfg.snapshot_for("b").unwrap().server_dir, "/srv/c");
        assert!(cfg.snapshot_for("missing").is_none());
    }

    #[test]
    fn add_profile_for_leaves_the_previous_profile_untouched() {
        let mut cfg = Config {
            server_dir: "/srv/original".into(),
            java: "java21".into(),
            jvm_args: "-Xmx8G".into(),
            jar: "paper.jar".into(),
            ..Default::default()
        };
        let name = cfg.add_profile_for("paper-1.21", "/srv/new");
        assert_eq!(name, "paper-1-21");
        assert_eq!(cfg.profile_name(), "paper-1-21");
        assert_eq!(cfg.server_dir, "/srv/new");
        assert_eq!(cfg.jar, "auto");
        assert_eq!(cfg.java, "java21");
        assert_eq!(cfg.jvm_args, "-Xmx8G");
        assert_eq!(
            std::path::Path::new(&cfg.backup_dir),
            std::path::Path::new("/srv/new").join("backups")
        );
        assert!(cfg.switch_profile("default"));
        assert_eq!(cfg.server_dir, "/srv/original");
        assert_eq!(cfg.jar, "paper.jar");
    }

    #[test]
    fn removing_the_active_profile_switches_to_another() {
        let mut cfg = Config::default();
        cfg.add_profile("one");
        cfg.add_profile("two");
        assert!(cfg.remove_profile("two"));
        assert_eq!(cfg.profile_name(), "default");
        assert!(cfg.remove_profile("default"));
        assert_eq!(cfg.profile_name(), "one");
        assert!(!cfg.remove_profile("one"), "the last profile must stay");
    }

    #[test]
    fn old_config_without_profiles_still_loads() {
        let cfg: Config = serde_json::from_str(r#"{"server_dir":"/tmp/mc-test"}"#).unwrap();
        assert!(cfg.profiles.is_empty());
        assert_eq!(cfg.profile_name(), "default");
    }

    #[test]
    fn save_to_writes_only_the_given_path() {
        let dir = std::env::temp_dir().join(format!("mcctl-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = dir.join("a.json");
        let b = dir.join("b.json");
        let cfg = Config {
            server_dir: "/srv/a".into(),
            ..Default::default()
        };
        cfg.save_to(&a).unwrap();
        let before = std::fs::read(&a).unwrap();
        let mut other = cfg.clone();
        other.server_dir = "/srv/b".into();
        other.save_to(&b).unwrap();
        assert_eq!(
            std::fs::read(&a).unwrap(),
            before,
            "the other config must not change"
        );
        assert_eq!(Config::load_from(&b).server_dir, "/srv/b");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_from_missing_file_normalizes_without_writing() {
        let dir = std::env::temp_dir().join(format!("mcctl-normalize-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("missing.json");
        let cfg = Config::load_from(&path);
        assert_eq!(cfg.profile_name(), "default");
        assert!(cfg.profiles.contains_key("default"));
        assert!(!path.exists(), "loading must not write a config");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_profiles_get_unique_tmux_sessions() {
        let mut cfg = Config {
            tmux_session: "mcserver".into(),
            ..Default::default()
        };
        cfg.add_profile("one");
        assert_eq!(cfg.tmux_session, "mcserver-one");
        cfg.add_profile("two");
        assert_eq!(cfg.tmux_session, "mcserver-two", "names stay short");
        cfg.add_profile("two");
        let sessions: BTreeSet<String> = cfg
            .profiles
            .values()
            .map(|p| p.tmux_session.clone())
            .collect();
        assert_eq!(
            sessions.len(),
            cfg.profiles.len(),
            "every profile needs its own session: {:?}",
            sessions
        );
        assert!(sessions.iter().all(|s| !s.is_empty()));
        assert_ne!(
            cfg.profiles["two"].tmux_session,
            cfg.profiles["default"].tmux_session
        );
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
