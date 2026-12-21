//! Command-line interface. Subcommands reuse the same core/backup/mod logic
//! as the TUI; nothing here duplicates server management.
use crate::backups;
use crate::config::Config;
use crate::core;
use crate::doctor;
use crate::mods;
use clap::{Parser, Subcommand};
use serde_json::json;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const EXAMPLES: &str = "\
Examples:
  mcctl                        Open the TUI
  mcctl status                 Show the active server
  mcctl start                  Start it and wait until ready
  mcctl start --no-wait        Launch without waiting
  mcctl stop                   Stop it gracefully
  mcctl restart                Restart it
  mcctl profile list           List server profiles
  mcctl profile use survival   Switch the active profile
  mcctl backup create          Back up the world
  mcctl mods list              List installed mods
  mcctl --server paper status  Target another profile once

TUI keys: 1-9/0/s views · Ctrl+T theme · Ctrl+S save · Ctrl+C quit
";

#[derive(Debug, Parser)]
#[command(
    name = "mcctl",
    version,
    about = "Manage a Minecraft server from the terminal",
    long_about = "Manage a Minecraft server from the terminal.\n\n\
        With no command, mcctl opens the TUI. When output is not a terminal \
        (or --json is given) it prints the server status instead.",
    after_help = EXAMPLES,
    disable_help_subcommand = true
)]
pub struct Cli {
    /// Server profile to target for this command (does not change the active profile).
    #[arg(long, short = 's', global = true, value_name = "NAME")]
    pub server: Option<String>,
    /// Machine-readable JSON output.
    #[arg(long, global = true)]
    pub json: bool,
    /// Config file to use instead of the default (or MCCTL_CONFIG).
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the active server and wait until it is ready.
    Start {
        /// Return as soon as the server process is launched.
        #[arg(long)]
        no_wait: bool,
    },
    /// Stop the active server gracefully.
    Stop {
        /// Kill the server if it does not stop on its own.
        #[arg(long)]
        force: bool,
    },
    /// Restart the active server and wait until it is ready.
    Restart,
    /// Show the active server's status.
    Status,
    /// Show or follow the server log.
    Logs {
        /// Number of lines to show.
        #[arg(short = 'n', long, default_value_t = 50, value_name = "N")]
        lines: usize,
        /// Keep printing new lines (Ctrl+C to stop).
        #[arg(short = 'f', long)]
        follow: bool,
        /// Only show lines with this level (INFO, WARN, ERROR, DEBUG).
        #[arg(long, value_name = "LEVEL")]
        level: Option<String>,
        /// Only show lines containing this text (case-insensitive).
        #[arg(long, value_name = "TEXT")]
        grep: Option<String>,
    },
    /// Send console commands, or read them from stdin.
    Console {
        /// Command to send once. Without it, lines are read from stdin.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Check the server setup and report problems.
    Doctor,
    /// Manage server profiles.
    Profile {
        #[command(subcommand)]
        action: ProfileCommand,
    },
    /// Create, list, restore or prune backups.
    Backup {
        #[command(subcommand)]
        action: BackupCommand,
    },
    /// List, enable or disable mods.
    Mods {
        #[command(subcommand)]
        action: ModsCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum BackupCommand {
    /// Back up the world and important config files.
    Create {
        /// Optional label for the backup name.
        #[arg(long, default_value = "")]
        label: String,
        /// Include mods/ and config/ as well.
        #[arg(long)]
        full: bool,
    },
    /// List existing backups.
    List,
    /// Restore a backup (the current world is moved aside).
    Restore {
        id: String,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Delete old backups, keeping the newest N.
    Prune {
        /// Number of backups to keep (defaults to backup_keep).
        #[arg(long, value_name = "N")]
        keep: Option<usize>,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModsCommand {
    /// List installed mods and their state.
    List,
    /// Enable a mod by id, name or file name.
    Enable { spec: String },
    /// Disable a mod by id, name or file name.
    Disable { spec: String },
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// List profiles and the active one.
    List,
    /// Create a profile: duplicate the active settings, or point at --dir.
    Create {
        name: String,
        /// Server folder for the new profile (defaults to the active one).
        #[arg(long, value_name = "PATH")]
        dir: Option<PathBuf>,
    },
    /// Switch the active profile.
    Use { name: String },
    /// Remove a profile and its settings (server files are kept).
    Remove {
        name: String,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
}

/// A failure with the process exit code it should produce.
#[derive(Debug)]
pub struct CliError {
    pub code: u8,
    pub message: String,
}

impl CliError {
    pub fn new(message: impl Into<String>) -> Self {
        Self::with_code(1, message)
    }

    pub fn with_code(code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

pub type CliResult = Result<(), CliError>;

/// Parse arguments and run the selected command (or open the TUI).
pub fn run() -> CliResult {
    let cli = Cli::parse();
    // One path for loading and for the doctor's config check.
    let config_path = cli.config.clone().unwrap_or_else(Config::path);
    let cfg = match &cli.config {
        Some(path) => Config::load_from(path),
        None => Config::load(),
    };
    match cli.command {
        None => {
            if cli.server.is_some() {
                return Err(CliError::new(
                    "--server needs a command, e.g. `mcctl --server NAME status`",
                ));
            }
            if cli.json || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                status(&cfg, cli.json)
            } else {
                crate::run_tui(cfg).map_err(|e| CliError::new(e.to_string()))
            }
        }
        Some(command) => {
            // Profile commands change the active profile themselves, so a
            // one-shot target would be ambiguous.
            if cli.server.is_some() && matches!(&command, Command::Profile { .. }) {
                return Err(CliError::new(
                    "--server cannot be combined with profile commands",
                ));
            }
            // A snapshot leaves the active profile (and config.json) alone.
            let cfg = match &cli.server {
                Some(name) => cfg.snapshot_for(name).ok_or_else(|| {
                    CliError::new(format!(
                        "unknown server profile '{}' (active: {})",
                        name,
                        cfg.profile_name()
                    ))
                })?,
                None => cfg,
            };
            match command {
                Command::Status => status(&cfg, cli.json),
                Command::Start { no_wait } => launch(&cfg, no_wait, cli.json, "server ready"),
                Command::Stop { force } => stop(&cfg, force, cli.json),
                Command::Restart => restart(&cfg, cli.json),
                Command::Logs {
                    lines,
                    follow,
                    level,
                    grep,
                } => logs(
                    &cfg,
                    lines,
                    follow,
                    level.as_deref(),
                    grep.as_deref(),
                    cli.json,
                ),
                Command::Console { command } => console(&cfg, command, cli.json),
                Command::Doctor => doctor_cmd(&cfg, &config_path, cli.json),
                Command::Profile { action } => profile(&cfg, &config_path, action, cli.json),
                Command::Backup { action } => backup_cmd(&cfg, action, cli.json),
                Command::Mods { action } => mods_cmd(&cfg, action, cli.json),
            }
        }
    }
}

fn report(json_out: bool, ok: bool, message: &str) {
    if json_out {
        println!("{}", json!({ "ok": ok, "message": message }));
    } else {
        println!("{}", message);
    }
}

// ---------- lifecycle ----------

/// Shared by `start` and `restart`: preflight, launch, optionally wait.
fn launch(cfg: &Config, no_wait: bool, json_out: bool, ready: &str) -> CliResult {
    let dir = cfg.sp(&[]);
    if !dir.is_dir() {
        return Err(CliError::new(format!(
            "server folder not found: {}",
            dir.display()
        )));
    }
    if !core::find_server_processes(cfg).is_empty() {
        return Err(CliError::new(format!(
            "server '{}' is already running",
            cfg.profile_name()
        )));
    }
    let message = core::start_server(cfg).map_err(CliError::new)?;
    if !json_out {
        println!("{}: {}", cfg.profile_name(), message);
    }
    if no_wait {
        report(json_out, true, &message);
        return Ok(());
    }
    if !json_out {
        println!("Waiting for the server to become ready (up to 90s)...");
    }
    let (ok, detail) = core::wait_ready(cfg, 90);
    if !ok {
        return Err(CliError::new(format!(
            "server did not become ready: {}",
            detail
        )));
    }
    report(json_out, true, ready);
    Ok(())
}

fn stop(cfg: &Config, force: bool, json_out: bool) -> CliResult {
    let message = core::stop_server_checked(cfg, force).map_err(CliError::new)?;
    report(json_out, true, &message);
    Ok(())
}

fn restart(cfg: &Config, json_out: bool) -> CliResult {
    let stopped = core::stop_server_checked(cfg, false).map_err(CliError::new)?;
    if !json_out {
        println!("{}", stopped);
    }
    launch(cfg, false, json_out, "server restarted and ready")
}

// ---------- logs ----------

fn line_matches(line: &str, level: Option<&str>, grep: Option<&str>) -> bool {
    if let Some(level) = level {
        // Minecraft lines look like "[12:00:00] [Server thread/INFO]: ...".
        let tag = format!("{}]", level.to_ascii_uppercase());
        if !line.to_ascii_uppercase().contains(&tag) {
            return false;
        }
    }
    if let Some(grep) = grep
        && !line.to_lowercase().contains(&grep.to_lowercase())
    {
        return false;
    }
    true
}

/// The last `want` matching lines. Grows the tail window until it has enough
/// matches or the whole file has been seen.
fn tail_matching(path: &Path, want: usize, level: Option<&str>, grep: Option<&str>) -> Vec<String> {
    if want == 0 {
        return Vec::new();
    }
    let path = path.to_path_buf();
    let mut chunk = want.saturating_mul(10).max(200);
    loop {
        let tail = core::tail_lines(&path, chunk);
        let got = tail.len();
        let matched: Vec<String> = tail
            .into_iter()
            .filter(|line| line_matches(line, level, grep))
            .collect();
        if matched.len() >= want || got < chunk || chunk >= 100_000 {
            let skip = matched.len().saturating_sub(want);
            return matched.into_iter().skip(skip).collect();
        }
        chunk *= 4;
    }
}

fn emit_lines(lines: &[String], json_out: bool) {
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(lines).unwrap_or_default()
        );
    } else {
        for line in lines {
            println!("{}", line);
        }
    }
}

fn emit_line(line: &str, json_out: bool) {
    if json_out {
        println!("{}", json!(line));
    } else {
        println!("{}", line);
    }
}

type FileIdentity = Option<(u64, u64)>;

#[cfg(unix)]
fn file_identity(path: &Path) -> FileIdentity {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(windows)]
fn file_identity(path: &Path) -> FileIdentity {
    use std::os::windows::fs::MetadataExt;
    // A rotated log is a new file, so its creation time differs.
    std::fs::metadata(path).ok().map(|m| (m.creation_time(), 0))
}

/// Bytes kept from just before the read offset, to notice a rewritten file.
const ANCHOR: u64 = 64;

fn read_anchor(path: &Path, pos: u64) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let start = pos.saturating_sub(ANCHOR);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = vec![0u8; (pos - start) as usize];
    if file.read_exact(&mut buf).is_err() {
        return Vec::new();
    }
    buf
}

/// Follow position that survives truncation and rotation.
struct FollowState {
    pos: u64,
    identity: FileIdentity,
    /// Content just before `pos`; catches a same-size replacement where the
    /// platform file identity (creation time on Windows) does not change.
    anchor: Vec<u8>,
}

impl FollowState {
    fn new(path: &Path) -> Self {
        let pos = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        Self {
            pos,
            identity: file_identity(path),
            anchor: read_anchor(path, pos),
        }
    }

    /// New complete lines since the last poll. A renamed/recreated file is
    /// read from the start; a truncated or rewritten file is re-read from 0.
    fn poll(&mut self, path: &Path) -> Vec<String> {
        let identity = file_identity(path);
        let anchor_mismatch = self.pos > 0 && read_anchor(path, self.pos) != self.anchor;
        // Creation time on Windows can change without a rotation and can stay
        // the same across one, so only trust inode identity on Unix.
        let identity_rotation = cfg!(unix) && self.pos > 0 && identity != self.identity;
        if anchor_mismatch || identity_rotation {
            self.pos = 0;
            self.anchor.clear();
        }
        self.identity = identity;
        let file = path.to_path_buf();
        let (mut lines, mut pos) = core::read_from(&file, self.pos);
        if pos < self.pos {
            // Truncated in place: read_from reset the offset, so read again.
            let (more, next) = core::read_from(&file, pos);
            lines.extend(more);
            pos = next;
        }
        self.pos = pos;
        self.anchor = read_anchor(path, self.pos);
        lines
    }
}

fn logs(
    cfg: &Config,
    lines: usize,
    follow: bool,
    level: Option<&str>,
    grep: Option<&str>,
    json_out: bool,
) -> CliResult {
    let path = core::latest_log(cfg);
    // Capture the follow position before the tail read: a line written in
    // between may be shown twice, but is never lost.
    let mut state = follow.then(|| FollowState::new(&path));
    emit_lines(&tail_matching(&path, lines, level, grep), json_out);
    let Some(state) = state.as_mut() else {
        return Ok(());
    };
    loop {
        for line in state.poll(&path) {
            if line_matches(&line, level, grep) {
                emit_line(&line, json_out);
            }
        }
        let _ = std::io::stdout().flush();
        std::thread::sleep(Duration::from_millis(300));
    }
}

// ---------- console ----------

fn ensure_running(cfg: &Config) -> Result<(), CliError> {
    if core::find_server_processes(cfg).is_empty() {
        return Err(CliError::with_code(
            3,
            format!("server '{}' is not running", cfg.profile_name()),
        ));
    }
    Ok(())
}

fn console_error(message: String) -> CliError {
    if message.contains("not running") {
        CliError::with_code(3, message)
    } else {
        CliError::new(message)
    }
}

fn console(cfg: &Config, command: Vec<String>, json_out: bool) -> CliResult {
    ensure_running(cfg)?;
    if !command.is_empty() {
        let command = command.join(" ");
        let response = core::send_console(cfg, &command).map_err(console_error)?;
        if json_out {
            println!(
                "{}",
                json!({ "ok": true, "command": command, "response": response })
            );
        } else if !response.is_empty() {
            println!("{}", response);
        }
        return Ok(());
    }

    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let mut lines = stdin.lock().lines();
    loop {
        if interactive {
            print!("> ");
            let _ = std::io::stdout().flush();
        }
        let Some(line) = lines.next() else {
            break;
        };
        let line = line.map_err(|e| CliError::new(format!("read stdin: {}", e)))?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "exit" || line == "quit" {
            break;
        }
        match core::send_console(cfg, line) {
            Ok(response) => {
                if !response.is_empty() {
                    println!("{}", response);
                }
            }
            // Keep an interactive session open for a transient failure, but
            // stop once the server is gone.
            Err(e) if interactive => {
                eprintln!("error: {}", e);
                if core::find_server_processes(cfg).is_empty() {
                    break;
                }
            }
            Err(e) => return Err(console_error(e)),
        }
    }
    Ok(())
}

// ---------- doctor ----------

fn doctor_cmd(cfg: &Config, config_path: &Path, json_out: bool) -> CliResult {
    let checks = doctor::checks_with_config(cfg, config_path);
    let healthy = doctor::healthy(&checks);
    if json_out {
        let value = json!({
            "profile": cfg.profile_name(),
            "server_dir": cfg.sp(&[]).to_string_lossy(),
            "healthy": healthy,
            "checks": checks.iter().map(|(name, ok, detail)| json!({
                "check": name,
                "ok": ok,
                "detail": detail,
            })).collect::<Vec<_>>(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_default()
        );
    } else {
        println!(
            "Doctor   {}  ({})",
            cfg.profile_name(),
            cfg.sp(&[]).display()
        );
        for (name, ok, detail) in &checks {
            println!("{} {:<18} {}", if *ok { "✓" } else { "✗" }, name, detail);
        }
        println!("{}", if healthy { "healthy" } else { "problems found" });
    }
    if healthy {
        Ok(())
    } else {
        Err(CliError::new("doctor found problems"))
    }
}

// ---------- profiles ----------

fn profile(cfg: &Config, config_path: &Path, action: ProfileCommand, json_out: bool) -> CliResult {
    match action {
        ProfileCommand::List => profile_list(cfg, json_out),
        ProfileCommand::Create { name, dir } => {
            profile_create(cfg, config_path, &name, dir.as_deref(), json_out)
        }
        ProfileCommand::Use { name } => profile_use(cfg, config_path, &name, json_out),
        ProfileCommand::Remove { name, yes } => {
            profile_remove(cfg, config_path, &name, yes, json_out)
        }
    }
}

fn save_config(cfg: &Config, path: &Path) -> CliResult {
    cfg.save_to(path)
        .map_err(|e| CliError::new(format!("save {}: {}", path.display(), e)))
}

fn profile_list(cfg: &Config, json_out: bool) -> CliResult {
    let active = cfg.profile_name();
    if json_out {
        let items: Vec<_> = cfg
            .profiles
            .iter()
            .map(|(name, p)| {
                json!({
                    "name": name,
                    "active": name.as_str() == active.as_str(),
                    "server_dir": p.server_dir,
                    "tmux_session": p.tmux_session,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&items).unwrap_or_default()
        );
    } else {
        for (name, p) in &cfg.profiles {
            println!(
                "{} {:<16} {}  (tmux: {})",
                if name.as_str() == active.as_str() {
                    "*"
                } else {
                    " "
                },
                name,
                p.server_dir,
                p.tmux_session
            );
        }
    }
    Ok(())
}

fn profile_create(
    cfg: &Config,
    config_path: &Path,
    name: &str,
    dir: Option<&Path>,
    json_out: bool,
) -> CliResult {
    let mut cfg = cfg.clone();
    let created = match dir {
        Some(dir) => {
            let dir = crate::config::expand_home(&dir.to_string_lossy());
            cfg.add_profile_for(name, &dir.to_string_lossy())
        }
        None => cfg.add_profile(name),
    };
    save_config(&cfg, config_path)?;
    report(
        json_out,
        true,
        &format!(
            "created profile '{}' (active) · {}",
            created, cfg.server_dir
        ),
    );
    Ok(())
}

fn profile_use(cfg: &Config, config_path: &Path, name: &str, json_out: bool) -> CliResult {
    let mut cfg = cfg.clone();
    if !cfg.switch_profile(name) {
        return Err(CliError::new(format!("unknown profile '{}'", name)));
    }
    save_config(&cfg, config_path)?;
    report(
        json_out,
        true,
        &format!("active profile: {}", cfg.profile_name()),
    );
    Ok(())
}

fn profile_remove(
    cfg: &Config,
    config_path: &Path,
    name: &str,
    yes: bool,
    json_out: bool,
) -> CliResult {
    if cfg.profiles.len() < 2 {
        return Err(CliError::new("cannot remove the only profile"));
    }
    if !cfg.profiles.contains_key(name) {
        return Err(CliError::new(format!("unknown profile '{}'", name)));
    }
    let prompt = format!(
        "Remove profile '{}'? Its settings are removed (server files are kept).",
        name
    );
    match confirm(yes, json_out, &prompt, &[])? {
        Confirmed::Yes => {}
        Confirmed::Cancelled => return Ok(()),
    }
    let was_active = cfg.profile_name() == name;
    let mut cfg = cfg.clone();
    if !cfg.remove_profile(name) {
        return Err(CliError::new(format!(
            "could not remove profile '{}'",
            name
        )));
    }
    save_config(&cfg, config_path)?;
    let message = if was_active {
        format!(
            "removed profile '{}'; active profile is now '{}'",
            name,
            cfg.profile_name()
        )
    } else {
        format!(
            "removed profile '{}' (active: {})",
            name,
            cfg.profile_name()
        )
    };
    report(json_out, true, &message);
    Ok(())
}

// ---------- confirmation ----------

enum Confirmed {
    Yes,
    Cancelled,
}

/// Show what will happen, then ask. Non-interactive callers must pass
/// `--yes`; otherwise this returns exit code 4 instead of prompting.
fn confirm(
    yes: bool,
    json_out: bool,
    prompt: &str,
    details: &[String],
) -> Result<Confirmed, CliError> {
    if !json_out {
        for detail in details {
            println!("{}", detail);
        }
    }
    if yes {
        return Ok(Confirmed::Yes);
    }
    if json_out || !std::io::stdin().is_terminal() {
        return Err(CliError::with_code(
            4,
            "confirmation required; rerun with --yes",
        ));
    }
    print!("{} [y/N] ", prompt);
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| CliError::new(format!("read stdin: {}", e)))?;
    if matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        Ok(Confirmed::Yes)
    } else {
        println!("cancelled");
        Ok(Confirmed::Cancelled)
    }
}

// ---------- backups ----------

fn backup_cmd(cfg: &Config, action: BackupCommand, json_out: bool) -> CliResult {
    match action {
        BackupCommand::Create { label, full } => {
            let message = backups::create_backup(cfg, &label, full).map_err(CliError::new)?;
            report(json_out, true, &message);
            Ok(())
        }
        BackupCommand::List => backup_list(cfg, json_out),
        BackupCommand::Restore { id, yes } => backup_restore(cfg, &id, yes, json_out),
        BackupCommand::Prune { keep, yes } => backup_prune(cfg, keep, yes, json_out),
    }
}

fn backup_list(cfg: &Config, json_out: bool) -> CliResult {
    let items = backups::list_backups(cfg);
    if json_out {
        let rows: Vec<_> = items
            .iter()
            .map(|b| {
                json!({
                    "name": b.name,
                    "created": b.created,
                    "size": b.size,
                    "size_human": backups::human_size(b.size),
                    "full": b.full,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        );
    } else if items.is_empty() {
        println!("no backups yet - run `mcctl backup create`");
    } else {
        for b in &items {
            println!(
                "{}  {:>10}  {}  {}",
                b.name,
                backups::human_size(b.size),
                b.created,
                if b.full { "full" } else { "world+config" }
            );
        }
    }
    Ok(())
}

fn backup_restore(cfg: &Config, id: &str, yes: bool, json_out: bool) -> CliResult {
    // Same refusal as the backend, but before asking for confirmation.
    if !core::find_server_processes(cfg).is_empty() {
        return Err(CliError::new("stop the server first"));
    }
    let items = backups::list_backups(cfg);
    let Some(item) = items.iter().find(|b| b.name == id) else {
        return Err(CliError::new(format!(
            "backup '{}' not found (run `mcctl backup list`)",
            id
        )));
    };
    let details = vec![
        format!(
            "Backup    {}  ({}, {})",
            item.name,
            backups::human_size(item.size),
            item.created
        ),
        format!(
            "Contents  {}",
            if item.full {
                "world, config and mods"
            } else {
                "world and config"
            }
        ),
        "The current world is moved aside, not deleted.".to_string(),
    ];
    match confirm(
        yes,
        json_out,
        &format!("Restore '{}'?", item.name),
        &details,
    )? {
        Confirmed::Yes => {}
        Confirmed::Cancelled => return Ok(()),
    }
    let message = backups::restore_backup(cfg, id).map_err(CliError::new)?;
    report(json_out, true, &message);
    Ok(())
}

/// Lines shown before a prune: exactly what would be deleted and what stays.
fn prune_details(items: &[backups::BackupInfo], keep: usize) -> Vec<String> {
    let doomed = &items[keep.min(items.len())..];
    let mut details = vec![format!("Would delete {} backup(s):", doomed.len())];
    for b in doomed {
        details.push(format!(
            "  - {}  {:>10}  {}",
            b.name,
            backups::human_size(b.size),
            b.created
        ));
    }
    details.push(format!("Keeping the newest {}.", keep));
    details
}

fn backup_prune(cfg: &Config, keep: Option<usize>, yes: bool, json_out: bool) -> CliResult {
    let keep = keep.unwrap_or(cfg.backup_keep);
    if keep == 0 {
        return Err(CliError::new(
            "--keep must be at least 1 (prune would delete every backup)",
        ));
    }
    let items = backups::list_backups(cfg);
    if items.len() <= keep {
        report(
            json_out,
            true,
            &format!(
                "nothing to prune ({} backup(s), keeping {})",
                items.len(),
                keep
            ),
        );
        return Ok(());
    }
    let details = prune_details(&items, keep);
    match confirm(yes, json_out, "Delete these backups?", &details)? {
        Confirmed::Yes => {}
        Confirmed::Cancelled => return Ok(()),
    }
    let message = backups::prune_backups(cfg, keep).map_err(CliError::new)?;
    report(json_out, true, &message);
    Ok(())
}

// ---------- mods ----------

fn mods_cmd(cfg: &Config, action: ModsCommand, json_out: bool) -> CliResult {
    match action {
        ModsCommand::List => mods_list(cfg, json_out),
        ModsCommand::Enable { spec } => mods_set(cfg, &spec, true, json_out),
        ModsCommand::Disable { spec } => mods_set(cfg, &spec, false, json_out),
    }
}

fn mod_scan(cfg: &Config) -> Result<mods::ModScan, CliError> {
    let scan = mods::scan(cfg);
    if let Some(error) = &scan.error {
        return Err(CliError::new(error.clone()));
    }
    Ok(scan)
}

fn mods_list(cfg: &Config, json_out: bool) -> CliResult {
    let scan = mod_scan(cfg)?;
    if json_out {
        let rows: Vec<_> = scan
            .mods
            .iter()
            .map(|m| {
                json!({
                    "name": m.name,
                    "id": m.id,
                    "version": m.version,
                    "file": m.file,
                    "enabled": m.enabled,
                    "size": m.size,
                    "duplicates": m.duplicates,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        );
    } else if scan.mods.is_empty() {
        println!("no mods installed");
    } else {
        for m in &scan.mods {
            println!(
                "{} {:<24} {:<10} {:<16} {}",
                if m.enabled { "on " } else { "off" },
                m.name,
                m.version,
                m.id,
                m.file
            );
            if !m.duplicates.is_empty() {
                println!("    duplicate id also in: {}", m.duplicates.join(", "));
            }
        }
        println!("{} mods ({} enabled)", scan.mods.len(), scan.enabled());
    }
    Ok(())
}

/// File name without `.jar` / `.disabled`, used to match a bare mod name.
fn mod_stem(file: &str) -> &str {
    let file = file.strip_suffix(mods::DISABLED).unwrap_or(file);
    file.strip_suffix(".jar").unwrap_or(file)
}

/// Exact file name, then file stem, then id, then display name. The first
/// group with a match wins; more than one match in it is ambiguous.
fn resolve_mod<'a>(scan: &'a mods::ModScan, spec: &str) -> Result<&'a mods::ModInfo, CliError> {
    let groups: Vec<Vec<&mods::ModInfo>> = vec![
        scan.mods.iter().filter(|m| m.file == spec).collect(),
        scan.mods
            .iter()
            .filter(|m| mod_stem(&m.file) == spec)
            .collect(),
        scan.mods
            .iter()
            .filter(|m| m.id.eq_ignore_ascii_case(spec))
            .collect(),
        scan.mods
            .iter()
            .filter(|m| m.name.eq_ignore_ascii_case(spec))
            .collect(),
        scan.mods
            .iter()
            .filter(|m| m.file.eq_ignore_ascii_case(spec))
            .collect(),
    ];
    for group in groups {
        if group.is_empty() {
            continue;
        }
        if group.len() == 1 {
            return Ok(group[0]);
        }
        let mut message = format!("ambiguous mod '{}' matches:\n", spec);
        for m in group {
            message.push_str(&format!("  {}\n", m.file));
        }
        message.push_str("use the exact file name to choose one");
        return Err(CliError::new(message));
    }
    Err(CliError::new(format!(
        "no mod matches '{}' (run `mcctl mods list`)",
        spec
    )))
}

fn mods_set(cfg: &Config, spec: &str, enabled: bool, json_out: bool) -> CliResult {
    let scan = mod_scan(cfg)?;
    let m = resolve_mod(&scan, spec)?.clone();
    if m.enabled == enabled {
        return Err(CliError::new(format!(
            "'{}' is already {}",
            m.name,
            if enabled { "enabled" } else { "disabled" }
        )));
    }
    let file = mods::set_enabled(cfg, &m.file, enabled).map_err(CliError::new)?;
    report(
        json_out,
        true,
        &format!("{} {}", if enabled { "enabled" } else { "disabled" }, file),
    );
    Ok(())
}

// ---------- status ----------

struct StatusSnapshot {
    profile: String,
    server_dir: PathBuf,
    folder_exists: bool,
    processes: Vec<core::ProcInfo>,
    tmux_session: String,
    tmux_running: bool,
    rcon_configured: bool,
    ping_host: String,
    ping_port: u16,
    ping: core::Ping,
}

fn collect_status(cfg: &Config) -> StatusSnapshot {
    let server_dir = cfg.sp(&[]);
    let props = core::read_properties(cfg);
    let rcon_configured = props
        .get("enable-rcon")
        .map(|v| v == "true")
        .unwrap_or(false)
        && !cfg.rcon.password.is_empty();
    StatusSnapshot {
        profile: cfg.profile_name(),
        folder_exists: server_dir.is_dir(),
        server_dir,
        processes: core::find_server_processes(cfg),
        tmux_session: cfg.tmux_session.clone(),
        tmux_running: core::session_exists(cfg),
        rcon_configured,
        ping_host: cfg.ping_host.clone(),
        ping_port: cfg.ping_port,
        ping: core::slp_ping(&cfg.ping_host, cfg.ping_port, 800),
    }
}

fn console_label(s: &StatusSnapshot) -> String {
    if s.tmux_running {
        format!("tmux: {}", s.tmux_session)
    } else if s.rcon_configured {
        "RCON".into()
    } else {
        "unavailable".into()
    }
}

fn human_duration(secs: u64) -> String {
    let (d, h, m, s) = (
        secs / 86_400,
        (secs % 86_400) / 3_600,
        (secs % 3_600) / 60,
        secs % 60,
    );
    if d > 0 {
        format!("{}d {}h", d, h)
    } else if h > 0 {
        format!("{}h {}m", h, m)
    } else if m > 0 {
        format!("{}m {}s", m, s)
    } else {
        format!("{}s", s)
    }
}

fn status_text(s: &StatusSnapshot) -> Vec<String> {
    let mut lines = vec![format!(
        "Server   {}  ({})",
        s.profile,
        s.server_dir.display()
    )];
    if !s.folder_exists {
        lines.push("Warning  server folder not found".into());
    }
    if s.processes.is_empty() {
        lines.push("State    stopped".into());
    } else {
        lines.push("State    running".into());
        for p in &s.processes {
            lines.push(format!(
                "Process  pid {} · up {} · {} MB",
                p.pid,
                human_duration(p.uptime()),
                p.rss_kb / 1024
            ));
        }
    }
    lines.push(format!("Console  {}", console_label(s)));
    lines.push(format!("Address  {}:{}", s.ping_host, s.ping_port));
    if s.ping.ok {
        let names = if s.ping.players.is_empty() {
            String::new()
        } else {
            format!(" ({})", s.ping.players.join(", "))
        };
        lines.push(format!(
            "Players  {}/{}{}",
            s.ping.online, s.ping.max, names
        ));
        if !s.ping.version.is_empty() {
            lines.push(format!("Version  {}", s.ping.version));
        }
        lines.push(format!("Ping     {} ms", s.ping.latency_ms));
    } else {
        lines.push(format!("Players  offline ({})", s.ping.error));
    }
    lines
}

fn status_json(s: &StatusSnapshot) -> serde_json::Value {
    json!({
        "profile": s.profile,
        "server_dir": s.server_dir.to_string_lossy(),
        "server_dir_exists": s.folder_exists,
        "running": !s.processes.is_empty(),
        "processes": s.processes.iter().map(|p| json!({
            "pid": p.pid,
            "uptime_seconds": p.uptime(),
            "memory_mb": p.rss_kb / 1024,
        })).collect::<Vec<_>>(),
        "tmux_session": s.tmux_session,
        "tmux_running": s.tmux_running,
        "rcon_configured": s.rcon_configured,
        "address": format!("{}:{}", s.ping_host, s.ping_port),
        "ping": {
            "ok": s.ping.ok,
            "online": s.ping.online,
            "max": s.ping.max,
            "players": s.ping.players,
            "version": s.ping.version,
            "latency_ms": s.ping.latency_ms,
            "error": s.ping.error,
        },
    })
}

fn status(cfg: &Config, json_out: bool) -> CliResult {
    let snapshot = collect_status(cfg);
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&status_json(&snapshot)).unwrap_or_default()
        );
    } else {
        for line in status_text(&snapshot) {
            println!("{}", line);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn scratch_config(tag: &str) -> Config {
        let dir = std::env::temp_dir().join(format!("mcctl-cli-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Config {
            server_dir: dir.to_string_lossy().into_owned(),
            tmux_session: format!("mcctl-test-{}-{}", tag, std::process::id()),
            ..Default::default()
        }
    }

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_lifecycle_and_global_server() {
        let cli = Cli::try_parse_from(["mcctl", "--server", "paper", "status"]).unwrap();
        assert_eq!(cli.server.as_deref(), Some("paper"));
        assert!(matches!(cli.command, Some(Command::Status)));

        let cli = Cli::try_parse_from(["mcctl", "stop", "--force"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Stop { force: true })));

        let cli = Cli::try_parse_from(["mcctl"]).unwrap();
        assert!(cli.command.is_none());
    }

    #[test]
    fn parses_profile_commands() {
        let cli = Cli::try_parse_from([
            "mcctl",
            "profile",
            "create",
            "survival",
            "--dir",
            "/srv/survival",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Profile {
                action: ProfileCommand::Create { name, dir },
            }) => {
                assert_eq!(name, "survival");
                assert_eq!(dir.unwrap(), PathBuf::from("/srv/survival"));
            }
            other => panic!("unexpected: {:?}", other),
        }
        let cli = Cli::try_parse_from(["mcctl", "profile", "remove", "old", "--yes"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Profile {
                action: ProfileCommand::Remove { yes: true, .. }
            })
        ));
    }

    #[test]
    fn parses_backup_and_mods_commands() {
        let cli =
            Cli::try_parse_from(["mcctl", "backup", "prune", "--keep", "2", "--yes"]).unwrap();
        match cli.command {
            Some(Command::Backup {
                action: BackupCommand::Prune { keep, yes },
            }) => {
                assert_eq!(keep, Some(2));
                assert!(yes);
            }
            other => panic!("unexpected: {:?}", other),
        }
        let cli = Cli::try_parse_from(["mcctl", "mods", "disable", "sodium"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Mods {
                action: ModsCommand::Disable { .. }
            })
        ));
    }

    #[test]
    fn unknown_command_is_a_usage_error() {
        let err = Cli::try_parse_from(["mcctl", "nope"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidSubcommand);
    }

    #[test]
    fn human_duration_reads_naturally() {
        assert_eq!(human_duration(9), "9s");
        assert_eq!(human_duration(65), "1m 5s");
        assert_eq!(human_duration(3_725), "1h 2m");
        assert_eq!(human_duration(90_061), "1d 1h");
    }

    #[test]
    fn status_text_names_the_profile_and_reports_stopped() {
        let cfg = scratch_config("status");
        let text = status_text(&collect_status(&cfg)).join("\n");
        assert!(text.contains("Server   default"));
        assert!(text.contains("State    stopped"));
        assert!(text.contains(&cfg.ping_host));
    }

    #[test]
    fn status_json_has_stable_fields() {
        let cfg = scratch_config("json");
        let value = status_json(&collect_status(&cfg));
        assert_eq!(value["profile"], "default");
        assert_eq!(value["running"], false);
        assert_eq!(value["server_dir_exists"], true);
        assert!(value["processes"].as_array().unwrap().is_empty());
        assert!(value["ping"]["ok"].is_boolean());
    }

    #[test]
    fn start_refuses_a_missing_server_folder() {
        let cfg = Config {
            server_dir: std::env::temp_dir()
                .join("mcctl-does-not-exist")
                .to_string_lossy()
                .into_owned(),
            ..Default::default()
        };
        let err = launch(&cfg, true, false, "ready").unwrap_err();
        assert!(err.message.contains("server folder not found"));
        assert_eq!(err.code, 1);
    }

    fn scratch_log(tag: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mcctl-log-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("logs/latest.log"), text).unwrap();
        dir
    }

    #[test]
    fn log_filters_match_level_and_text() {
        let line = "[12:00:00] [Server thread/WARN]: Can't keep up";
        assert!(line_matches(line, Some("warn"), None));
        assert!(line_matches(line, None, Some("KEEP UP")));
        assert!(!line_matches(line, Some("ERROR"), None));
        assert!(!line_matches(line, None, Some("nope")));
    }

    #[test]
    fn tail_matching_reads_from_a_scratch_log() {
        let dir = scratch_log(
            "tail",
            "a\n[12:00:00] [Server thread/WARN]: one\nb\n[12:00:01] [Server thread/WARN]: two\n",
        );
        let path = dir.join("logs/latest.log");
        assert_eq!(
            tail_matching(&path, 2, None, None),
            vec!["b", "[12:00:01] [Server thread/WARN]: two"]
        );
        assert_eq!(
            tail_matching(&path, 5, Some("WARN"), None),
            vec![
                "[12:00:00] [Server thread/WARN]: one",
                "[12:00:01] [Server thread/WARN]: two"
            ]
        );
        assert!(tail_matching(&path, 0, None, None).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn follow_state_survives_truncation_and_rotation() {
        let dir = scratch_log("follow", "one\ntwo\n");
        let path = dir.join("logs/latest.log");
        let mut state = FollowState::new(&path);
        assert!(
            state.poll(&path).is_empty(),
            "existing lines are not repeated"
        );

        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        assert_eq!(state.poll(&path), vec!["three"]);

        // Truncated in place: the same poll already re-reads from the start.
        std::fs::write(&path, "four\n").unwrap();
        assert_eq!(state.poll(&path), vec!["four"]);

        // Rotated: the old file is renamed and a new one takes its place.
        std::fs::rename(&path, dir.join("logs/latest.log.1")).unwrap();
        std::fs::write(&path, "five\n").unwrap();
        assert_eq!(state.poll(&path), vec!["five"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn console_reports_a_stopped_server_with_exit_code_3() {
        let cfg = scratch_config("console-stopped");
        let err = console(&cfg, vec!["say".into(), "hi".into()], false).unwrap_err();
        assert_eq!(err.code, 3);
        assert!(err.message.contains("not running"));
        let _ = std::fs::remove_dir_all(cfg.sp(&[]));
    }

    #[test]
    fn profile_commands_update_only_the_given_config() {
        let dir = std::env::temp_dir().join(format!("mcctl-cli-profile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        let path = dir.join("config.json");
        let cfg = Config {
            server_dir: dir.join("a").to_string_lossy().into_owned(),
            tmux_session: "mcctl-test".into(),
            ..Default::default()
        };
        cfg.save_to(&path).unwrap();
        let cfg = Config::load_from(&path);

        profile_create(&cfg, &path, "second", Some(&dir.join("b")), false).unwrap();
        let loaded = Config::load_from(&path);
        assert_eq!(loaded.profile_name(), "second");
        assert_eq!(
            loaded.server_dir,
            dir.join("b").to_string_lossy().to_string()
        );
        assert_ne!(
            loaded.tmux_session, cfg.tmux_session,
            "sessions must differ"
        );

        profile_use(&loaded, &path, "default", false).unwrap();
        assert_eq!(Config::load_from(&path).profile_name(), "default");

        // Removing the active profile switches to the remaining one.
        let loaded = Config::load_from(&path);
        profile_remove(&loaded, &path, "default", true, false).unwrap();
        let loaded = Config::load_from(&path);
        assert_eq!(loaded.profile_name(), "second");

        // The last profile is protected.
        let err = profile_remove(&loaded, &path, "second", true, false).unwrap_err();
        assert!(err.message.contains("only profile"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn scratch_mods(tag: &str) -> Config {
        let dir =
            std::env::temp_dir().join(format!("mcctl-cli-mods-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        }
    }

    fn mod_files(cfg: &Config) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(cfg.sp(&["mods"]))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn mods_toggle_by_name_and_file() {
        let cfg = scratch_mods("toggle");
        std::fs::write(cfg.sp(&["mods", "alpha-1.0.jar"]), "x").unwrap();

        mods_set(&cfg, "alpha", false, false).unwrap();
        assert_eq!(mod_files(&cfg), vec!["alpha-1.0.jar.disabled"]);

        mods_set(&cfg, "alpha-1.0.jar.disabled", true, false).unwrap();
        assert_eq!(mod_files(&cfg), vec!["alpha-1.0.jar"]);

        let err = mods_set(&cfg, "alpha", true, false).unwrap_err();
        assert!(err.message.contains("already enabled"));
        let _ = std::fs::remove_dir_all(cfg.sp(&[]));
    }

    #[test]
    fn ambiguous_mod_match_changes_nothing() {
        let cfg = scratch_mods("ambiguous");
        std::fs::write(cfg.sp(&["mods", "alpha-1.0.jar"]), "x").unwrap();
        std::fs::write(cfg.sp(&["mods", "alpha-2.0.jar"]), "x").unwrap();
        let before = mod_files(&cfg);

        let err = mods_set(&cfg, "alpha", false, false).unwrap_err();
        assert!(err.message.contains("ambiguous"), "{}", err.message);
        assert_eq!(mod_files(&cfg), before, "a rejected match must not rename");
        let _ = std::fs::remove_dir_all(cfg.sp(&[]));
    }

    fn scratch_backup(tag: &str) -> Config {
        let dir =
            std::env::temp_dir().join(format!("mcctl-cli-bak-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("server/world")).unwrap();
        std::fs::write(dir.join("server/world/level.dat"), "original").unwrap();
        std::fs::write(dir.join("server/server.properties"), "level-name=world\n").unwrap();
        Config {
            server_dir: dir.join("server").to_string_lossy().into_owned(),
            backup_dir: dir.join("server/backups").to_string_lossy().into_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn backup_create_restore_and_prune() {
        let cfg = scratch_backup("flow");
        for label in ["a", "b"] {
            backup_cmd(
                &cfg,
                BackupCommand::Create {
                    label: label.into(),
                    full: false,
                },
                false,
            )
            .unwrap();
        }
        let items = backups::list_backups(&cfg);
        assert_eq!(items.len(), 2);

        let details = prune_details(&items, 1);
        assert!(
            details.iter().any(|d| d.contains("Would delete 1")),
            "{:?}",
            details
        );
        assert!(
            details.iter().any(|d| d.contains(&items[1].name)),
            "{:?}",
            details
        );

        // Invalid retention is rejected before touching anything.
        let err = backup_prune(&cfg, Some(0), true, false).unwrap_err();
        assert!(err.message.contains("at least 1"));
        assert_eq!(backups::list_backups(&cfg).len(), 2);

        // Restore brings the world back and keeps the old one aside.
        std::fs::write(cfg.sp(&["world/level.dat"]), "changed").unwrap();
        backup_restore(&cfg, &items[0].name, true, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(cfg.sp(&["world/level.dat"])).unwrap(),
            "original"
        );

        backup_prune(&cfg, Some(1), true, false).unwrap();
        assert_eq!(backups::list_backups(&cfg).len(), 1);
        let _ = std::fs::remove_dir_all(cfg.sp(&[]));
    }

    #[test]
    fn restore_unknown_backup_is_rejected() {
        let cfg = scratch_backup("missing");
        let err = backup_restore(&cfg, "nope", true, false).unwrap_err();
        assert!(err.message.contains("not found"));
        let _ = std::fs::remove_dir_all(cfg.sp(&[]));
    }

    #[test]
    fn doctor_fails_on_an_empty_scratch_server() {
        let cfg = scratch_config("doctor");
        let config_path =
            std::env::temp_dir().join(format!("mcctl-doctor-missing-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&config_path);
        let err = doctor_cmd(&cfg, &config_path, false).unwrap_err();
        assert_eq!(err.code, 1);
        let _ = std::fs::remove_dir_all(cfg.sp(&[]));
    }
}
