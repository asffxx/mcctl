//! Scheduled maintenance: backups, restarts and cleanup on a timer, with
//! restart warnings, an online-player skip/defer policy and run history.
use crate::backups;
use crate::config::{Config, expand_home};
use crate::core;
use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum OnlinePolicy {
    #[default]
    Defer,
    Skip,
    Run,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Backup,
    Restart,
    Cleanup,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Backup, Kind::Restart, Kind::Cleanup];

    pub fn id(self) -> &'static str {
        match self {
            Self::Backup => "backup",
            Self::Restart => "restart",
            Self::Cleanup => "cleanup",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "backup" => Some(Self::Backup),
            "restart" => Some(Self::Restart),
            "cleanup" => Some(Self::Cleanup),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Backup => "Backups",
            Self::Restart => "Restarts",
            Self::Cleanup => "Cleanup",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub enabled: bool,
    pub every_minutes: u64,
    #[serde(default)]
    pub warn_seconds: u64,
    /// Unix seconds; 0 means "not scheduled yet".
    #[serde(default)]
    pub next_run: u64,
    #[serde(default)]
    pub last_run: u64,
    #[serde(default)]
    pub last_result: String,
    /// ok, failed, skipped, deferred, warning sent
    #[serde(default)]
    pub last_status: String,
    #[serde(default)]
    pub warned: bool,
}

impl Task {
    fn new(enabled: bool, every_minutes: u64, warn_seconds: u64) -> Self {
        Self {
            enabled,
            every_minutes,
            warn_seconds,
            next_run: 0,
            last_run: 0,
            last_result: String::new(),
            last_status: String::new(),
            warned: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerSchedule {
    pub backups: Task,
    pub restarts: Task,
    pub cleanup: Task,
    /// Minutes to defer a due task when players are online.
    #[serde(default = "default_defer_minutes")]
    pub defer_minutes: u64,
    #[serde(default)]
    pub policy: OnlinePolicy,
}

fn default_defer_minutes() -> u64 {
    10
}

impl Default for ServerSchedule {
    fn default() -> Self {
        Self {
            backups: Task::new(true, 360, 0),
            restarts: Task::new(false, 1440, 300),
            cleanup: Task::new(true, 1440, 0),
            defer_minutes: default_defer_minutes(),
            policy: OnlinePolicy::Defer,
        }
    }
}

impl ServerSchedule {
    pub fn task(&self, kind: Kind) -> &Task {
        match kind {
            Kind::Backup => &self.backups,
            Kind::Restart => &self.restarts,
            Kind::Cleanup => &self.cleanup,
        }
    }

    pub fn task_mut(&mut self, kind: Kind) -> &mut Task {
        match kind {
            Kind::Backup => &mut self.backups,
            Kind::Restart => &mut self.restarts,
            Kind::Cleanup => &mut self.cleanup,
        }
    }

    pub fn next_task(&self) -> Option<(Kind, u64)> {
        Kind::ALL
            .iter()
            .filter_map(|&kind| {
                let task = self.task(kind);
                (task.enabled && task.next_run > 0).then_some((kind, task.next_run))
            })
            .min_by_key(|(_, at)| *at)
    }

    pub fn pause_all(&mut self) {
        for kind in Kind::ALL {
            let task = self.task_mut(kind);
            task.enabled = false;
            task.next_run = 0;
            task.warned = false;
        }
    }

    pub fn resume_all(&mut self) {
        let now = now_secs();
        let defaults = ServerSchedule::default();
        for kind in Kind::ALL {
            let every = {
                let current = self.task(kind).every_minutes;
                if current > 0 {
                    current
                } else {
                    defaults.task(kind).every_minutes
                }
            };
            let task = self.task_mut(kind);
            task.every_minutes = every;
            task.enabled = true;
            task.next_run = now + every * 60;
            task.warned = false;
        }
    }

    pub fn any_enabled(&self) -> bool {
        Kind::ALL.iter().any(|&k| self.task(k).enabled)
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn schedule_path() -> PathBuf {
    Config::path().with_file_name("schedule.json")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ScheduleFile {
    #[serde(default)]
    servers: BTreeMap<String, ServerSchedule>,
}

fn server_key(cfg: &Config) -> String {
    let path = expand_home(cfg.server_dir.trim());
    let text = path.to_string_lossy().replace('\\', "/");
    text.trim_end_matches('/').to_string()
}

fn load_file() -> ScheduleFile {
    std::fs::read_to_string(schedule_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_file(file: &ScheduleFile) -> Result<(), String> {
    let path = schedule_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create {}: {}", parent.display(), e))?;
    }
    let text = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    let tmp = path.with_file_name("schedule.json.tmp");
    std::fs::write(&tmp, text + "\n").map_err(|e| format!("save schedule: {}", e))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("save schedule: {}", e))?;
    Ok(())
}

/// Load the schedule for the active server, initializing due times.
pub fn load(cfg: &Config) -> ServerSchedule {
    let file = load_file();
    let mut schedule = file
        .servers
        .get(&server_key(cfg))
        .cloned()
        .unwrap_or_default();
    let now = now_secs();
    for kind in Kind::ALL {
        let default_every = ServerSchedule::default().task(kind).every_minutes;
        let task = schedule.task_mut(kind);
        if task.every_minutes == 0 {
            task.every_minutes = default_every;
        }
        if task.enabled && task.next_run == 0 {
            task.next_run = now + task.every_minutes * 60;
        }
        if !task.enabled {
            task.next_run = 0;
            task.warned = false;
        }
    }
    schedule
}

pub fn save(cfg: &Config, schedule: &ServerSchedule) -> Result<(), String> {
    let mut file = load_file();
    file.servers.insert(server_key(cfg), schedule.clone());
    save_file(&file)
}

/// Apply a schedule change and persist it.
pub fn update_active(
    cfg: &Config,
    schedule: &mut ServerSchedule,
    change: impl FnOnce(&mut ServerSchedule),
) {
    let now = now_secs();
    change(schedule);
    for kind in Kind::ALL {
        let default_every = ServerSchedule::default().task(kind).every_minutes;
        let task = schedule.task_mut(kind);
        if task.every_minutes == 0 {
            task.every_minutes = default_every;
        }
        if task.enabled && task.next_run == 0 {
            task.next_run = now + task.every_minutes * 60;
            task.warned = false;
        }
        if !task.enabled {
            task.next_run = 0;
            task.warned = false;
        }
    }
    let _ = save(cfg, schedule);
}

// ---- display helpers ----

pub fn format_interval(minutes: u64, enabled: bool) -> String {
    if !enabled {
        return "off".into();
    }
    if minutes == 0 {
        return "every hour".into();
    }
    if minutes.is_multiple_of(1440) {
        let days = minutes / 1440;
        if days == 1 {
            "every day".into()
        } else {
            format!("every {} days", days)
        }
    } else if minutes.is_multiple_of(60) {
        let hours = minutes / 60;
        if hours == 1 {
            "every 1 h".into()
        } else {
            format!("every {} h", hours)
        }
    } else {
        format!("every {} min", minutes)
    }
}

pub fn parse_interval(label: &str) -> Option<(bool, u64)> {
    let label = label.trim().to_ascii_lowercase();
    if label == "off" {
        return Some((false, 0));
    }
    let rest = label.strip_prefix("every ")?;
    let (value, unit) = match rest.split_once(' ') {
        Some((number, unit)) => (number.parse::<u64>().ok()?, unit.trim()),
        None => match rest {
            "hour" => (1, "hour"),
            "day" => (1, "day"),
            _ => return None,
        },
    };
    let minutes = match unit {
        "min" | "mins" | "minutes" => value,
        "h" | "hour" | "hours" => value.checked_mul(60)?,
        "day" | "days" => value.checked_mul(1440)?,
        _ => return None,
    };
    if minutes == 0 {
        return None;
    }
    Some((true, minutes))
}

pub fn format_in(seconds: u64) -> String {
    if seconds == 0 {
        return "due now".into();
    }
    if seconds < 60 {
        return format!("in {}s", seconds);
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        let secs = seconds % 60;
        return if secs == 0 {
            format!("in {}m", minutes)
        } else {
            format!("in {}m {:02}s", minutes, secs)
        };
    }
    let hours = minutes / 60;
    if hours < 24 {
        let mins = minutes % 60;
        return if mins == 0 {
            format!("in {}h", hours)
        } else {
            format!("in {}h {}m", hours, mins)
        };
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    if rem_hours == 0 {
        format!("in {}d", days)
    } else {
        format!("in {}d {}h", days, rem_hours)
    }
}

pub fn format_time(unix: u64) -> String {
    Local
        .timestamp_opt(unix as i64, 0)
        .single()
        .map(|dt| dt.format("%a %H:%M").to_string())
        .unwrap_or_else(|| "unknown".into())
}

pub fn format_epoch(unix: u64) -> String {
    if unix == 0 {
        return "never".into();
    }
    Local
        .timestamp_opt(unix as i64, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "unknown".into())
}

pub fn warn_label(seconds: u64) -> String {
    if seconds == 0 {
        "no warning".into()
    } else if seconds < 60 {
        format!("{} sec before", seconds)
    } else {
        format!("{} min before", seconds / 60)
    }
}

pub fn policy_label(policy: OnlinePolicy, defer_minutes: u64) -> String {
    match policy {
        OnlinePolicy::Defer => format!("defer {} min", defer_minutes.max(1)),
        OnlinePolicy::Skip => "skip".into(),
        OnlinePolicy::Run => "run anyway".into(),
    }
}

// ---- cleanup ----

fn dir_stats(path: &Path) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let (f, b) = dir_stats(&p);
                files += f;
                bytes += b;
            } else if let Ok(meta) = std::fs::metadata(&p) {
                files += 1;
                bytes += meta.len();
            }
        }
    }
    (files, bytes)
}

fn older_than(meta: &std::fs::Metadata, now: SystemTime, secs: u64) -> bool {
    meta.modified()
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age.as_secs() >= secs)
}

fn collect_partials(dir: &Path, cutoff: SystemTime, out: &mut Vec<(PathBuf, u64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_partials(&path, cutoff, out);
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !(name.ends_with(".part") || name.ends_with(".tmp") || name.ends_with(".temp")) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if older_than(&meta, cutoff, 24 * 3600) {
            out.push((path, meta.len()));
        }
    }
}

/// Remove old compressed logs, old crash reports, stale partial files and
/// old restore leftovers. Files newer than the generous safety windows are
/// left alone; returns a summary of what was deleted.
pub fn cleanup(cfg: &Config) -> Result<String, String> {
    let now = SystemTime::now();
    let mut removed = 0usize;
    let mut bytes = 0u64;
    let remove_file = |path: &Path, out_removed: &mut usize, out_bytes: &mut u64| {
        if let Ok(meta) = std::fs::metadata(path)
            && std::fs::remove_file(path).is_ok()
        {
            *out_removed += 1;
            *out_bytes += meta.len();
        }
    };

    // Compressed logs older than 14 days.
    let logs = cfg.sp(&["logs"]);
    if let Ok(entries) = std::fs::read_dir(&logs) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !name.ends_with(".log.gz") {
                continue;
            }
            if let Ok(meta) = entry.metadata()
                && older_than(&meta, now, 14 * 24 * 3600)
            {
                remove_file(&path, &mut removed, &mut bytes);
            }
        }
    }

    // Crash reports older than 30 days.
    let crashes = cfg.sp(&["crash-reports"]);
    if let Ok(entries) = std::fs::read_dir(&crashes) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if let Ok(meta) = entry.metadata()
                && older_than(&meta, now, 30 * 24 * 3600)
            {
                remove_file(&path, &mut removed, &mut bytes);
            }
        }
    }

    // Partial files inside the world folder older than a day.
    let level = core::read_properties(cfg)
        .get("level-name")
        .cloned()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "world".into());
    let mut partials = Vec::new();
    collect_partials(&cfg.sp(&[&level]), now, &mut partials);
    for (path, _) in &partials {
        remove_file(path, &mut removed, &mut bytes);
    }

    // "Moved aside" leftovers from backup restores older than 7 days.
    if let Ok(entries) = std::fs::read_dir(cfg.sp(&[])) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !path.is_dir() || !name.contains(".pre-restore-") {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !older_than(&meta, now, 7 * 24 * 3600) {
                continue;
            }
            let (files, size) = dir_stats(&path);
            if std::fs::remove_dir_all(&path).is_ok() {
                removed += files.max(1);
                bytes += size;
            }
        }
    }

    if removed == 0 {
        Ok("nothing to clean".into())
    } else {
        Ok(format!(
            "removed {} item(s) ({})",
            removed,
            backups::human_size(bytes)
        ))
    }
}

// ---- execution ----

fn execute_task(cfg: &Config, kind: Kind) -> Result<String, String> {
    match kind {
        Kind::Backup => {
            let msg = backups::create_backup(cfg, "scheduled", false)?;
            let prune = backups::prune_backups(cfg, cfg.backup_keep).unwrap_or_default();
            if prune.trim().is_empty() {
                Ok(msg)
            } else {
                Ok(format!("{} · {}", msg, prune))
            }
        }
        Kind::Cleanup => cleanup(cfg),
        Kind::Restart => {
            core::stop_server(cfg, false)?;
            core::start_server(cfg)?;
            let (ok, detail) = core::wait_ready(cfg, 90);
            if ok {
                Ok("restart complete".into())
            } else {
                Ok(format!("restart started: {}", detail))
            }
        }
    }
}

/// Pure scheduling step so the policy can be unit-tested without touching a
/// real server. Returns human-readable messages for anything that happened.
pub fn tick_with(
    schedule: &mut ServerSchedule,
    now: u64,
    players_online: u32,
    server_running: bool,
    execute: &mut dyn FnMut(Kind) -> Result<String, String>,
    warn: &mut dyn FnMut(&str),
) -> Vec<String> {
    let mut messages = Vec::new();
    let policy = schedule.policy;
    let defer_minutes = schedule.defer_minutes.max(1);
    for kind in Kind::ALL {
        if !schedule.task(kind).enabled {
            continue;
        }
        let interval = schedule.task(kind).every_minutes.max(1) * 60;
        let next = schedule.task(kind).next_run;
        if next == 0 {
            schedule.task_mut(kind).next_run = now + interval;
            continue;
        }

        if kind == Kind::Restart && server_running {
            let warn_seconds = schedule.task(kind).warn_seconds;
            let warned = schedule.task(kind).warned;
            if warn_seconds > 0 && !warned && next > now {
                let warn_at = next.saturating_sub(warn_seconds);
                if now >= warn_at {
                    let remaining = next.saturating_sub(now);
                    let text = if remaining >= 60 {
                        format!(
                            "Server restarting in {} minute(s) for scheduled maintenance",
                            remaining.div_ceil(60)
                        )
                    } else {
                        format!(
                            "Server restarting in {} second(s) for scheduled maintenance",
                            remaining
                        )
                    };
                    warn(&text);
                    let task = schedule.task_mut(kind);
                    task.warned = true;
                    task.last_status = "warning sent".into();
                    messages.push(format!("restart warning sent: {}", text));
                }
            }
        }

        if now < next {
            continue;
        }

        schedule.task_mut(kind).warned = false;

        if kind == Kind::Restart && !server_running {
            let task = schedule.task_mut(kind);
            task.last_run = now;
            task.next_run = now + interval;
            task.last_status = "skipped".into();
            task.last_result = "server is not running".into();
            messages.push("scheduled restart skipped: server is not running".into());
            continue;
        }

        if players_online > 0 {
            match policy {
                OnlinePolicy::Skip => {
                    let task = schedule.task_mut(kind);
                    task.last_run = now;
                    task.next_run = now + interval;
                    task.last_status = "skipped".into();
                    task.last_result = format!("skipped: {} player(s) online", players_online);
                    messages.push(format!(
                        "scheduled {} skipped: {} player(s) online",
                        kind.id(),
                        players_online
                    ));
                    continue;
                }
                OnlinePolicy::Defer => {
                    let task = schedule.task_mut(kind);
                    task.next_run = now + defer_minutes * 60;
                    task.warned = false;
                    task.last_status = "deferred".into();
                    task.last_result = format!(
                        "deferred {} min: {} player(s) online",
                        defer_minutes, players_online
                    );
                    messages.push(format!(
                        "scheduled {} deferred {} min: {} player(s) online",
                        kind.id(),
                        defer_minutes,
                        players_online
                    ));
                    continue;
                }
                OnlinePolicy::Run => {}
            }
        }

        let result = execute(kind);
        let task = schedule.task_mut(kind);
        task.last_run = now;
        task.next_run = now + interval;
        match result {
            Ok(text) => {
                task.last_status = "ok".into();
                task.last_result = text.clone();
                messages.push(format!("scheduled {}: {}", kind.id(), text));
            }
            Err(e) => {
                task.last_status = "failed".into();
                task.last_result = format!("failed: {}", e);
                messages.push(format!("scheduled {} failed: {}", kind.id(), e));
            }
        }
    }
    messages
}

/// Advance the active server's schedule by one step, running anything due.
/// Returns a summary when work was done so the UI can refresh and toast.
pub fn tick(cfg: &Config) -> Option<String> {
    let mut schedule = load(cfg);
    let before = serde_json::to_string(&schedule).ok();
    let now = now_secs();
    let running = !core::find_server_processes(cfg).is_empty();
    let players = if running {
        let ping = core::slp_ping(&cfg.ping_host, cfg.ping_port, 250);
        if ping.ok { ping.online } else { 0 }
    } else {
        0
    };
    let mut messages = tick_with(
        &mut schedule,
        now,
        players,
        running,
        &mut |kind| execute_task(cfg, kind),
        &mut |text| {
            let _ = core::send_console(cfg, &format!("say {}", text));
        },
    );
    let after = serde_json::to_string(&schedule).ok();
    // Also save when next_run was initialized for a fresh schedule.
    if before != after {
        let _ = save(cfg, &schedule);
    }
    if messages.is_empty() {
        None
    } else {
        messages.retain(|m| !m.is_empty());
        Some(messages.join(" · "))
    }
}

/// Run a task immediately (outside its timer) and record the result.
pub fn run_now(cfg: &Config, kind: Kind) -> Result<String, String> {
    let mut schedule = load(cfg);
    let result = execute_task(cfg, kind);
    let now = now_secs();
    let interval = schedule.task(kind).every_minutes.max(1) * 60;
    let task = schedule.task_mut(kind);
    task.last_run = now;
    task.next_run = now + interval;
    task.warned = false;
    match &result {
        Ok(text) => {
            task.last_status = "ok".into();
            task.last_result = text.clone();
        }
        Err(e) => {
            task.last_status = "failed".into();
            task.last_result = format!("failed: {}", e);
        }
    }
    let _ = save(cfg, &schedule);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parses_intervals_and_formats_countdowns() {
        assert_eq!(parse_interval("off"), Some((false, 0)));
        assert_eq!(parse_interval("every 30 min"), Some((true, 30)));
        assert_eq!(parse_interval("every 6 h"), Some((true, 360)));
        assert_eq!(parse_interval("every 2 days"), Some((true, 2880)));
        assert_eq!(parse_interval("every day"), Some((true, 1440)));
        assert_eq!(parse_interval("every hour"), Some((true, 60)));
        assert_eq!(parse_interval("nonsense"), None);
        assert_eq!(format_interval(360, true), "every 6 h");
        assert_eq!(format_interval(60, true), "every 1 h");
        assert_eq!(format_interval(1440, true), "every day");
        assert_eq!(format_interval(30, true), "every 30 min");
        assert_eq!(format_interval(60, false), "off");
        assert_eq!(format_in(0), "due now");
        assert_eq!(format_in(45), "in 45s");
        assert_eq!(format_in(125), "in 2m 05s");
        assert_eq!(format_in(3600), "in 1h");
        assert_eq!(format_in(3600 * 26), "in 1d 2h");
    }

    #[test]
    fn due_tasks_respect_online_policy_and_skip_or_defer() {
        let mut schedule = ServerSchedule::default();
        schedule.backups.enabled = true;
        schedule.backups.every_minutes = 60;
        schedule.backups.next_run = 1000;
        schedule.restarts.enabled = false;
        schedule.cleanup.enabled = false;
        schedule.policy = OnlinePolicy::Defer;
        schedule.defer_minutes = 5;
        let mut ran = Vec::new();
        let messages = tick_with(
            &mut schedule,
            1000,
            2,
            true,
            &mut |kind| {
                ran.push(kind);
                Ok("done".into())
            },
            &mut |_| {},
        );
        assert!(ran.is_empty(), "must not run while players are online");
        assert!(messages.iter().any(|m| m.contains("deferred 5 min")));
        assert_eq!(schedule.backups.next_run, 1000 + 300);
        assert_eq!(schedule.backups.last_status, "deferred");

        schedule.policy = OnlinePolicy::Skip;
        schedule.backups.next_run = 2000;
        let messages = tick_with(
            &mut schedule,
            2000,
            1,
            true,
            &mut |kind| {
                ran.push(kind);
                Ok("done".into())
            },
            &mut |_| {},
        );
        assert!(ran.is_empty());
        assert!(messages.iter().any(|m| m.contains("skipped")));
        assert_eq!(schedule.backups.next_run, 2000 + 3600);
        assert_eq!(schedule.backups.last_status, "skipped");

        // With nobody online, the task runs and records its result.
        let messages = tick_with(
            &mut schedule,
            2000 + 3600,
            0,
            true,
            &mut |kind| {
                ran.push(kind);
                Ok("created backup".into())
            },
            &mut |_| {},
        );
        assert_eq!(ran, vec![Kind::Backup]);
        assert_eq!(schedule.backups.last_status, "ok");
        assert_eq!(schedule.backups.last_result, "created backup");
        assert!(messages.iter().any(|m| m.contains("created backup")));
    }

    #[test]
    fn restart_warns_players_and_skips_when_server_is_stopped() {
        let mut schedule = ServerSchedule::default();
        schedule.backups.enabled = false;
        schedule.cleanup.enabled = false;
        schedule.restarts.enabled = true;
        schedule.restarts.every_minutes = 60;
        schedule.restarts.next_run = 10_000;
        schedule.restarts.warn_seconds = 300;
        let mut warnings = Vec::new();
        let mut ran = Vec::new();
        let messages = tick_with(
            &mut schedule,
            9_800,
            1,
            true,
            &mut |kind| {
                ran.push(kind);
                Ok("restarted".into())
            },
            &mut |text| warnings.push(text.to_string()),
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("restarting in 4 minute"))
        );
        assert!(schedule.restarts.warned);
        assert!(ran.is_empty());
        assert!(messages.iter().any(|m| m.contains("restart warning sent")));

        // At the due time with players online (Run policy) it restarts.
        schedule.policy = OnlinePolicy::Run;
        let _ = tick_with(
            &mut schedule,
            10_000,
            1,
            true,
            &mut |kind| {
                ran.push(kind);
                Ok("restarted".into())
            },
            &mut |_| {},
        );
        assert_eq!(ran, vec![Kind::Restart]);
        assert!(!schedule.restarts.warned);
        assert_eq!(schedule.restarts.last_status, "ok");

        // Stopped server: the restart is skipped rather than erroring.
        schedule.restarts.next_run = 20_000;
        let messages = tick_with(
            &mut schedule,
            20_000,
            0,
            false,
            &mut |kind| {
                ran.push(kind);
                Ok("restarted".into())
            },
            &mut |_| {},
        );
        assert_eq!(ran, vec![Kind::Restart]);
        assert!(messages.iter().any(|m| m.contains("not running")));
        assert_eq!(schedule.restarts.last_status, "skipped");
    }

    #[test]
    fn next_task_picks_the_earliest_enabled_schedule() {
        let mut schedule = ServerSchedule::default();
        schedule.backups.enabled = true;
        schedule.backups.next_run = 5000;
        schedule.restarts.enabled = false;
        schedule.restarts.next_run = 100;
        schedule.cleanup.enabled = true;
        schedule.cleanup.next_run = 3000;
        assert_eq!(schedule.next_task(), Some((Kind::Cleanup, 3000)));
        schedule.pause_all();
        assert!(!schedule.any_enabled());
        assert_eq!(schedule.next_task(), None);
        schedule.resume_all();
        assert!(schedule.any_enabled());
        assert!(schedule.next_task().is_some());
    }

    #[test]
    fn cleanup_removes_only_stale_files() {
        let root =
            std::env::temp_dir().join(format!("mcctl-schedule-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("world/region")).unwrap();
        std::fs::create_dir_all(root.join("logs")).unwrap();
        std::fs::create_dir_all(root.join("crash-reports")).unwrap();
        std::fs::write(root.join("server.properties"), "level-name=world\n").unwrap();
        let old_tmp = root.join("world/region/old.tmp");
        std::fs::write(&old_tmp, "partial").unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(2 * 24 * 3600);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&old_tmp)
            .unwrap();
        file.set_modified(old_time).unwrap();
        // Windows cannot remove a file that still has an open handle.
        drop(file);
        let fresh_tmp = root.join("world/region/fresh.tmp");
        std::fs::write(&fresh_tmp, "new").unwrap();
        let old_log = root.join("logs/2024-01-01-1.log.gz");
        std::fs::write(&old_log, "gz").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&old_log)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(30 * 24 * 3600))
            .unwrap();
        let fresh_log = root.join("logs/2026-01-01-1.log.gz");
        std::fs::write(&fresh_log, "gz").unwrap();
        let cfg = Config {
            server_dir: root.to_string_lossy().into_owned(),
            backup_dir: root.join("backups").to_string_lossy().into_owned(),
            ..Default::default()
        };
        let msg = cleanup(&cfg).unwrap();
        assert!(msg.contains("removed 2 item(s)"), "{}", msg);
        assert!(!old_tmp.exists());
        assert!(!old_log.exists());
        assert!(fresh_tmp.exists());
        assert!(fresh_log.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
