//! mcctl UI v2 — OpenCode-inspired shell: one scrollable column of labelled sections.
use crate::agents::{self, Agent};
use crate::backups::{self, BackupInfo};
use crate::config::Config;
use crate::core::{self, Ping, PlayerEvent, ProcInfo};
use crate::crash;
use crate::dialog::{self, FileFilter};
use crate::icons;
use crate::import;
use crate::install::{self, Software};
use crate::mods::{self, ModScan};
use crate::monitoring;
use crate::schedule::{self, OnlinePolicy};
use crate::server_update;
use crate::themes::{self, Palette};
use crate::update::{self, UpdateInfo};
use crate::world;
use chrono::Local;
use crossterm::clipboard::CopyToClipboard;
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use std::collections::{BTreeSet, VecDeque};
use std::io::Stdout;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

type Term = Terminal<CrosstermBackend<Stdout>>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum View {
    Dash,
    Console,
    Players,
    Agents,
    Logs,
    Backups,
    Mods,
    Props,
    Doctor,
    Crash,
    World,
    Install,
    Import,
    Updates,
    Maintenance,
    Settings,
    Setup,
}

const NAV: &[(View, &str, &str)] = &[
    // OPERATE — everyday server management
    (View::Dash, "Dashboard", "1"),
    (View::Console, "Console", "2"),
    (View::Players, "Players", "3"),
    (View::Logs, "Logs", "5"),
    (View::Agents, "Agents", "4"),
    // SERVER — configuration and data
    (View::Props, "Properties", "8"),
    (View::Backups, "Backups", "6"),
    (View::Mods, "Mods", "7"),
    (View::World, "World", "w"),
    // DIAGNOSTICS
    (View::Doctor, "Doctor", "9"),
    (View::Crash, "Crash", "c"),
    // LIFECYCLE — install, migrate, update, maintain
    (View::Install, "Install", "i"),
    (View::Import, "Import", "m"),
    (View::Updates, "Updates", "u"),
    (View::Maintenance, "Maintenance", "t"),
    // SYSTEM — app preferences and first-run setup
    (View::Settings, "App Settings", "0"),
    (View::Setup, "Setup", "s"),
];

/// Semantic tone of a row value, so every view shows states the same way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tone {
    Normal,
    /// The primary action of a page: drawn in accent, not just another chip.
    Primary,
    Muted,
    Ok,
    Warn,
    Error,
}

impl Tone {
    fn style(self, c: &Colors) -> Style {
        match self {
            Tone::Normal => style(c.foreground),
            Tone::Primary => bold(c.accent),
            Tone::Muted => style(c.muted).add_modifier(Modifier::ITALIC),
            Tone::Ok => style(c.success),
            Tone::Warn => style(c.warning),
            Tone::Error => style(c.error),
        }
    }
}

#[derive(Clone)]
struct Row {
    label: String,
    value: String,
    action: Option<String>,
    dropdown: bool,
    /// Identifier the action operates on (e.g. the exact property key).
    payload: Option<String>,
    tone: Tone,
}
impl Row {
    fn plain(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            action: None,
            dropdown: false,
            payload: None,
            tone: Tone::Normal,
        }
    }
    fn action(label: impl Into<String>, value: impl Into<String>, id: &str) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            action: Some(id.into()),
            dropdown: false,
            payload: None,
            tone: Tone::Normal,
        }
    }
    fn dropdown(label: impl Into<String>, value: impl Into<String>, id: &str) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            action: Some(id.into()),
            dropdown: true,
            payload: None,
            tone: Tone::Normal,
        }
    }
    /// A server.properties row that edits exactly `key`.
    fn prop(key: &str, value: impl Into<String>) -> Self {
        Self {
            label: key.to_string(),
            value: value.into(),
            action: Some("prop_row".into()),
            dropdown: true,
            payload: Some(key.to_string()),
            tone: Tone::Normal,
        }
    }
    /// Secondary information: quiet and italic.
    fn muted(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            tone: Tone::Muted,
            ..Self::plain(label, value)
        }
    }
    /// An action that cannot run yet; it stays visible but does nothing.
    fn disabled(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            action: None,
            tone: Tone::Muted,
            ..Self::plain(label, value)
        }
    }
    fn with_tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }
}

struct Section {
    title: &'static str,
    rows: Vec<Row>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum DropKind {
    None,
    Prop,
    Theme,
    Icons,
    Keep,
    LogLevel,
    Software,
    ScheduleInterval(schedule::Kind),
    ScheduleWarn,
    SchedulePolicy,
    Setting(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InputTarget {
    None,
    Console,
    Search,
    ModSearch,
    Field(String),
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
enum Msg {
    Snapshot(Snapshot),
    /// Agent scan result only (does not touch server state).
    Agents(Arc<Vec<Agent>>, Arc<Vec<String>>),
    LogLines(Vec<String>),
    Notify(String),
    /// Non-forced stop did not finish in time; offer a hard kill.
    StopTimeout,
    /// Update check finished (`None` means up to date).
    UpdateAvailable(Option<UpdateInfo>),
    /// Update check failed (no connection, missing gh/curl, bad response).
    UpdateCheckFailed(String),
    /// New CPU / memory / TPS sample from the worker.
    Sample(monitoring::Sample),
    /// Self-update finished.
    UpdateDone(Result<String, String>),
    /// An install/import worker updated the profile list and active server.
    ProfileReady(Result<String, String>),
    /// Server/mod update check finished.
    SrvUpdatePlan(Box<server_update::UpdatePlan>),
    /// Server update test/apply/rollback finished.
    SrvUpdateDone(Result<String, String>),
    /// Schedule changed (tick, manual run or UI edit).
    Schedule(Box<schedule::ServerSchedule>, Option<String>),
}

#[derive(Debug, Default, Clone)]
struct Snapshot {
    procs: Vec<ProcInfo>,
    ping: Ping,
    agents: Arc<Vec<Agent>>,
    urls: Arc<Vec<String>>,
    events: Vec<PlayerEvent>,
    mod_count: usize,
    backups: Arc<Vec<BackupInfo>>,
}

/// Scrollable release-notes dialog shown before installing an update (or
/// reopened from Settings after the user closed it unread).
struct NotesModal {
    version: String,
    notes: String,
    scroll: usize,
    /// True while the matching update is still installable.
    can_update: bool,
}

struct Colors {
    accent: Color,
    foreground: Color,
    background: Color,
    surface: Color,
    panel: Color,
    success: Color,
    warning: Color,
    error: Color,
    muted: Color,
}
impl Colors {
    fn new(p: &Palette) -> Self {
        Self {
            accent: hex(p.accent),
            foreground: hex(p.foreground),
            background: hex(p.background),
            surface: hex(p.surface),
            panel: hex(p.panel),
            success: hex(p.success),
            warning: hex(p.warning),
            error: hex(p.error),
            muted: dim(hex(p.foreground)),
        }
    }
}
fn hex(s: &str) -> Color {
    let s = s.trim_start_matches('#');
    if s.len() == 6 {
        Color::Rgb(
            u8::from_str_radix(&s[0..2], 16).unwrap_or(200),
            u8::from_str_radix(&s[2..4], 16).unwrap_or(200),
            u8::from_str_radix(&s[4..6], 16).unwrap_or(200),
        )
    } else {
        Color::Gray
    }
}
fn dim(c: Color) -> Color {
    match c {
        Color::Rgb(r, g, b) => Color::Rgb(r / 2 + 40, g / 2 + 40, b / 2 + 40),
        _ => Color::DarkGray,
    }
}
fn fit(value: impl Into<String>, max: usize) -> String {
    let text: String = value.into();
    if max == 0 {
        return String::new();
    }
    if text.chars().count() <= max {
        return text;
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}
fn contains_padded(rect: Rect, pos: Position) -> bool {
    pos.x >= rect.x.saturating_sub(1)
        && pos.x < rect.x.saturating_add(rect.width).saturating_add(1)
        && pos.y >= rect.y.saturating_sub(1)
        && pos.y < rect.y.saturating_add(rect.height).saturating_add(1)
}
fn closest<T>(items: &[(T, Rect)], pos: Position) -> Option<&(T, Rect)> {
    if let Some(exact) = items.iter().find(|(_, r)| r.contains(pos)) {
        return Some(exact);
    }
    let mut best = None;
    let mut best_dist = u64::MAX;
    for item in items {
        if !contains_padded(item.1, pos) {
            continue;
        }
        let dx = (pos.x as i32 - (item.1.x + item.1.width / 2) as i32).unsigned_abs() as u64;
        let dy = (pos.y as i32 - (item.1.y + item.1.height / 2) as i32).unsigned_abs() as u64;
        if dx + dy < best_dist {
            best_dist = dx + dy;
            best = Some(item);
        }
    }
    best
}

const COMMON_COMMANDS: &[&str] = &[
    "advancement",
    "ban",
    "ban-ip",
    "banlist",
    "bossbar",
    "clear",
    "clone",
    "data",
    "datapack",
    "deop",
    "difficulty",
    "effect",
    "enchant",
    "execute",
    "experience",
    "fill",
    "forceload",
    "function",
    "gamemode",
    "gamerule",
    "give",
    "help",
    "item",
    "kick",
    "kill",
    "list",
    "locate",
    "loot",
    "me",
    "msg",
    "op",
    "pardon",
    "particle",
    "perf",
    "recipe",
    "reload",
    "save-all",
    "say",
    "schedule",
    "scoreboard",
    "seed",
    "setblock",
    "setworldspawn",
    "spawnpoint",
    "stop",
    "summon",
    "tag",
    "team",
    "teleport",
    "time",
    "title",
    "tellraw",
    "trigger",
    "weather",
    "whitelist",
    "worldborder",
    "tp",
    "xp",
    "w",
    "chunky",
    "waystones",
    "warp",
    "home",
    "tpa",
    "afk",
    "back",
    "c2me",
    "dh",
];
const CHOICES: &[(&str, &[&str])] = &[
    (
        "gamemode",
        &["survival", "creative", "adventure", "spectator"],
    ),
    ("difficulty", &["peaceful", "easy", "normal", "hard"]),
    (
        "level-type",
        &[
            "minecraft:normal",
            "minecraft:flat",
            "minecraft:large_biomes",
            "wover:normal",
        ],
    ),
    ("chat-spam-threshold-seconds", &["0", "5", "10", "30"]),
];
const NUMERIC_KEYS: &[&str] = &[
    "server-port",
    "query.port",
    "rcon.port",
    "management-server-port",
    "max-players",
    "view-distance",
    "simulation-distance",
    "max-tick-time",
    "player-idle-timeout",
    "spawn-protection",
    "op-permission-level",
    "function-permission-level",
    "network-compression-threshold",
    "entity-broadcast-range-percentage",
    "rate-limit",
    "max-chained-neighbor-updates",
    "max-world-size",
    "status-heartbeat-interval",
    "pause-when-empty-seconds",
    "chat-spam-threshold-seconds",
    "command-spam-threshold-seconds",
];

/// Value type of a server.properties entry, decided by key first, then value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PropKind {
    Bool,
    Number,
    Choice,
    Text,
}

fn prop_kind(key: &str, value: &str) -> PropKind {
    // Decide known keys by name first, so a text property whose value happens
    // to be "true" or "123" (e.g. motd=true, level-seed=123) stays editable
    // as free text instead of being trapped in a bool/number dropdown.
    if BOOLEAN_KEYS.contains(&key) {
        return PropKind::Bool;
    }
    if CHOICES.iter().any(|(name, _)| *name == key) {
        return PropKind::Choice;
    }
    if NUMERIC_KEYS.contains(&key) {
        return PropKind::Number;
    }
    if TEXT_KEYS.contains(&key) {
        return PropKind::Text;
    }
    // Unknown/future keys: fall back to inferring from the current value.
    let lower = value.trim().to_lowercase();
    if lower == "true" || lower == "false" {
        return PropKind::Bool;
    }
    if lower.parse::<i64>().is_ok() {
        return PropKind::Number;
    }
    PropKind::Text
}

/// Keys whose values are always free text, never a bool/number by accident.
const TEXT_KEYS: &[&str] = &[
    "motd",
    "server-ip",
    "level-name",
    "level-seed",
    "generator-settings",
    "initial-enabled-packs",
    "initial-disabled-packs",
    "region-file-compression",
    "resource-pack",
    "resource-pack-id",
    "resource-pack-sha1",
    "resource-pack-prompt",
    "rcon.password",
    "management-server-host",
    "management-server-secret",
    "management-server-allowed-origins",
    "management-server-tls-keystore",
    "management-server-tls-keystore-password",
    "text-filtering-config",
    "text-filtering-version",
    "bug-report-link",
];

const BOOLEAN_KEYS: &[&str] = &[
    "accepts-transfers",
    "allow-flight",
    "broadcast-console-to-ops",
    "broadcast-rcon-to-ops",
    "enable-code-of-conduct",
    "enable-jmx-monitoring",
    "enable-query",
    "enable-rcon",
    "enable-status",
    "enforce-secure-profile",
    "enforce-whitelist",
    "force-gamemode",
    "generate-structures",
    "hardcore",
    "hide-online-players",
    "log-ips",
    "management-server-enabled",
    "management-server-tls-enabled",
    "online-mode",
    "prevent-proxy-connections",
    "pvp",
    "require-resource-pack",
    "sync-chunk-writes",
    "use-native-transport",
    "white-list",
];

fn prop_options(key: &str, value: &str) -> Vec<String> {
    match prop_kind(key, value) {
        PropKind::Bool => {
            let mut opts = vec!["true".into(), "false".into()];
            if !value.is_empty() && value != "true" && value != "false" {
                opts.push(value.to_string());
            }
            opts
        }
        PropKind::Choice => {
            let options = CHOICES
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, o)| *o)
                .unwrap_or(&[]);
            let mut opts: Vec<String> = options.iter().map(|s| s.to_string()).collect();
            if !opts.iter().any(|o| o == value) {
                opts.push(value.to_string());
            }
            opts
        }
        PropKind::Number => {
            let presets: &[&str] = match key {
                "max-players" => &["1", "2", "4", "8", "20", "40"],
                "view-distance" | "simulation-distance" => &["4", "6", "8", "10", "12", "16", "32"],
                "server-port" | "query.port" | "rcon.port" => &["25565", "25566", "25570"],
                "max-tick-time" => &["30000", "60000", "120000"],
                "op-permission-level" | "function-permission-level" => &["0", "1", "2", "3", "4"],
                "difficulty" => &["0", "1", "2", "3"],
                _ => &["1", "2", "4", "8", "16", "32", "64"],
            };
            let mut options = vec![value.to_string()];
            for p in presets {
                if !options.iter().any(|o| o == *p) {
                    options.push(p.to_string());
                }
            }
            options.push("Custom…".into());
            options
        }
        PropKind::Text => Vec::new(), // free text: inline edit instead of dropdown
    }
}

/// Every known server.properties key: (key, category, human-readable name).
/// Order inside a category is display priority. Keys not listed land in ADVANCED.
const PROP_META: &[(&str, &str, &str)] = &[
    // ---- SERVER ----
    ("motd", "SERVER", "Server name"),
    ("server-ip", "SERVER", "Bind IP"),
    ("server-port", "SERVER", "Port"),
    ("max-players", "SERVER", "Max players"),
    ("online-mode", "SERVER", "Mojang auth"),
    ("white-list", "SERVER", "Whitelist"),
    ("enforce-whitelist", "SERVER", "Enforce whitelist"),
    ("enable-status", "SERVER", "Status ping"),
    ("accepts-transfers", "SERVER", "Accept transfers"),
    ("hide-online-players", "SERVER", "Hide players"),
    ("log-ips", "SERVER", "Log player IPs"),
    // ---- PERFORMANCE ----
    ("view-distance", "PERFORMANCE", "View distance"),
    ("simulation-distance", "PERFORMANCE", "Simulation distance"),
    ("max-tick-time", "PERFORMANCE", "Max tick time"),
    (
        "entity-broadcast-range-percentage",
        "PERFORMANCE",
        "Entity range %",
    ),
    (
        "network-compression-threshold",
        "PERFORMANCE",
        "Compression",
    ),
    ("sync-chunk-writes", "PERFORMANCE", "Sync chunk writes"),
    ("use-native-transport", "PERFORMANCE", "Native transport"),
    (
        "pause-when-empty-seconds",
        "PERFORMANCE",
        "Pause when empty",
    ),
    (
        "max-chained-neighbor-updates",
        "PERFORMANCE",
        "Chain updates",
    ),
    ("rate-limit", "PERFORMANCE", "Rate limit"),
    ("player-idle-timeout", "PERFORMANCE", "Idle timeout"),
    // ---- GAMEPLAY ----
    ("gamemode", "GAMEPLAY", "Game mode"),
    ("difficulty", "GAMEPLAY", "Difficulty"),
    ("hardcore", "GAMEPLAY", "Hardcore"),
    ("force-gamemode", "GAMEPLAY", "Force game mode"),
    ("pvp", "GAMEPLAY", "PvP"),
    ("allow-flight", "GAMEPLAY", "Allow flight"),
    ("spawn-protection", "GAMEPLAY", "Spawn protection"),
    ("generate-structures", "GAMEPLAY", "Structures"),
    ("generator-settings", "GAMEPLAY", "Generator settings"),
    // ---- WORLD ----
    ("level-name", "WORLD", "World name"),
    ("level-type", "WORLD", "World type"),
    ("level-seed", "WORLD", "World seed"),
    ("max-world-size", "WORLD", "World size limit"),
    ("initial-enabled-packs", "WORLD", "Enabled packs"),
    ("initial-disabled-packs", "WORLD", "Disabled packs"),
    ("region-file-compression", "WORLD", "Region compression"),
    // ---- ACCESS & SECURITY ----
    ("op-permission-level", "ACCESS & SECURITY", "Op level"),
    (
        "function-permission-level",
        "ACCESS & SECURITY",
        "Function level",
    ),
    (
        "enforce-secure-profile",
        "ACCESS & SECURITY",
        "Secure profiles",
    ),
    (
        "prevent-proxy-connections",
        "ACCESS & SECURITY",
        "Block proxies",
    ),
    ("require-resource-pack", "ACCESS & SECURITY", "Require pack"),
    ("resource-pack", "ACCESS & SECURITY", "Resource pack URL"),
    ("resource-pack-id", "ACCESS & SECURITY", "Resource pack ID"),
    (
        "resource-pack-sha1",
        "ACCESS & SECURITY",
        "Resource pack hash",
    ),
    (
        "resource-pack-prompt",
        "ACCESS & SECURITY",
        "Resource pack prompt",
    ),
    (
        "enable-code-of-conduct",
        "ACCESS & SECURITY",
        "Code of conduct",
    ),
    // ---- REMOTE CONSOLE ----
    ("enable-rcon", "REMOTE CONSOLE", "RCON"),
    ("rcon.port", "REMOTE CONSOLE", "RCON port"),
    ("rcon.password", "REMOTE CONSOLE", "RCON password"),
    ("enable-query", "REMOTE CONSOLE", "Query"),
    ("query.port", "REMOTE CONSOLE", "Query port"),
    (
        "broadcast-console-to-ops",
        "REMOTE CONSOLE",
        "Broadcast console",
    ),
    ("broadcast-rcon-to-ops", "REMOTE CONSOLE", "Broadcast RCON"),
    (
        "status-heartbeat-interval",
        "REMOTE CONSOLE",
        "Status heartbeat",
    ),
    // ---- CHAT ----
    ("chat-spam-threshold-seconds", "CHAT", "Chat spam limit"),
    (
        "command-spam-threshold-seconds",
        "CHAT",
        "Command spam limit",
    ),
    ("text-filtering-config", "CHAT", "Text filtering config"),
    ("text-filtering-version", "CHAT", "Text filtering version"),
    // ---- MANAGEMENT ----
    (
        "management-server-enabled",
        "MANAGEMENT",
        "Management server",
    ),
    ("management-server-host", "MANAGEMENT", "Management host"),
    ("management-server-port", "MANAGEMENT", "Management port"),
    (
        "management-server-secret",
        "MANAGEMENT",
        "Management secret",
    ),
    (
        "management-server-allowed-origins",
        "MANAGEMENT",
        "Allowed origins",
    ),
    (
        "management-server-tls-enabled",
        "MANAGEMENT",
        "Management TLS",
    ),
    (
        "management-server-tls-keystore",
        "MANAGEMENT",
        "TLS keystore",
    ),
    (
        "management-server-tls-keystore-password",
        "MANAGEMENT",
        "TLS keystore password",
    ),
    // ---- ADVANCED ----
    ("enable-jmx-monitoring", "ADVANCED", "JMX monitoring"),
    ("bug-report-link", "ADVANCED", "Bug report link"),
];

/// Category order in the Properties view (most important first).
const CATEGORY_ORDER: &[&str] = &[
    "SERVER",
    "PERFORMANCE",
    "GAMEPLAY",
    "WORLD",
    "ACCESS & SECURITY",
    "REMOTE CONSOLE",
    "CHAT",
];

/// Less-known categories are hidden behind the ADVANCED toggle.
const ADVANCED_CATEGORIES: &[&str] = &["MANAGEMENT", "ADVANCED"];

/// Category, priority rank inside it, and display name for a property key.
fn prop_meta(key: &str) -> Option<(&'static str, usize, &'static str)> {
    for (i, (k, category, label)) in PROP_META.iter().enumerate() {
        if *k == key {
            let rank = PROP_META[..i]
                .iter()
                .filter(|(_, cat, _)| cat == category)
                .count();
            return Some((category, rank, label));
        }
    }
    None
}

fn prop_category(key: &str) -> (&'static str, usize) {
    match prop_meta(key) {
        Some((category, rank, _)) => (category, rank),
        None => ("ADVANCED", usize::MAX),
    }
}

/// Human-readable name for a property key (falls back to the key itself).
fn prop_label(key: &str) -> String {
    prop_meta(key)
        .map(|(_, _, label)| label.to_string())
        .unwrap_or_else(|| key.to_string())
}

#[derive(Clone)]
struct IconPreview {
    exists: bool,
    width: usize,
    height: usize,
    /// Row-major RGBA pixels, already scaled to the preview size.
    pixels: Vec<(u8, u8, u8, u8)>,
    source_size: Option<(u32, u32)>,
    error: Option<String>,
}

pub struct App {
    cfg: Arc<RwLock<Config>>,
    rx: Receiver<Msg>,
    tx: Sender<Msg>,
    view: View,
    running: bool,
    palette: String,
    snapshot: Snapshot,
    console_lines: VecDeque<String>,
    console_input: String,
    log_lines: VecDeque<String>,
    list_selected: usize,
    list_scroll: usize,
    row_count: usize,
    row_rects: Vec<(usize, Rect)>,
    dropdown: Option<Vec<String>>,
    dropdown_index: usize,
    dropdown_kind: DropKind,
    dropdown_key: Option<String>,
    dropdown_anchor: Option<Rect>,
    dropdown_option_rects: Vec<(String, Rect)>,
    input: InputTarget,
    edit_buffer: String,
    /// Byte cursor of the active input; `None` means "at the end".
    input_cursor: Option<usize>,
    log_pattern: String,
    log_level: usize,
    log_follow: bool,
    commands: Vec<String>,
    props: Vec<(String, String)>,
    doctor: Vec<(String, bool, String)>,
    hover: Option<String>,
    toast: String,
    toast_at: Instant,
    nav_rects: Vec<(View, Rect)>,
    confirm: Option<(String, String)>,
    confirm_rects: Vec<(&'static str, Rect)>,
    /// Views with their Basic/Advanced toggle turned on.
    advanced_views: BTreeSet<View>,
    advanced_rect: Option<Rect>,
    /// Last selected backup row, so the pinned "restore selected" action works
    /// even when the cursor has moved onto the action row.
    selected_backup: Option<String>,
    /// Newer release found by the update checker.
    update: Option<UpdateInfo>,
    /// A check is in flight; the action row shows it and ignores re-clicks.
    update_checking: bool,
    /// Last check error, so the row can offer a retry.
    update_error: Option<String>,
    /// Whether the in-flight check was user-triggered (toast on the result).
    update_manual: bool,
    /// What's-new dialog for a pending update or saved notes.
    update_notes: Option<NotesModal>,
    update_notes_rects: Vec<(&'static str, Rect)>,
    /// Last computed scroll limit of the notes dialog.
    notes_max: usize,
    /// Notes kept on disk after the dialog was closed unread.
    saved_notes: Option<(String, String)>,
    /// Version to toast after restarting into the updated binary.
    restart: Option<String>,
    /// Cached mods/ scan (metadata parsing is too slow per frame).
    mod_scan: ModScan,
    /// Modpack manifest found in the server folder, if any.
    modpack: Option<mods::Modpack>,
    /// Last selected mod file, so the pinned ACTIONS chips still apply after
    /// the cursor moved onto the chip row itself.
    selected_mod_file: Option<String>,
    /// Mods marked with Ctrl/Shift+click or Space, for bulk actions.
    mod_marks: std::collections::BTreeSet<String>,
    /// Row a Shift+click range starts from.
    mod_anchor: Option<usize>,
    /// Live search query over mods (name, id, version, file name).
    mod_search: String,
    /// Incremental filter keeping the matching mod indexes.
    mod_filter: mods::ModFilter,
    /// Clickable search chip pinned above the mods list.
    mod_search_rect: Option<Rect>,
    /// Recent CPU / memory / TPS samples (2 s cadence, capped).
    perf_history: VecDeque<monitoring::Sample>,
    /// Player joins/leaves accumulated beyond the 12-line log tail.
    player_history: VecDeque<PlayerEvent>,
    /// Last crash analyzer result for the Crash view.
    crash_findings: Vec<crash::Finding>,
    /// Last world inspection result for the World view.
    world_report: Option<world::WorldReport>,
    /// Server installer form and cached preview.
    install_software: Software,
    install_version: String,
    install_target: String,
    install_plan: Option<install::Plan>,
    /// World import form and cached preview.
    import_source: String,
    import_target: String,
    import_plan: Option<import::ImportPlan>,
    import_error: Option<String>,
    import_busy: bool,
    import_status: String,
    /// Server software and mod update plan for the Updates view.
    srv_update_plan: Option<server_update::UpdatePlan>,
    srv_update_checking: bool,
    srv_update_status: String,
    srv_update_backups: Vec<server_update::UpdateBackup>,
    /// Scheduled maintenance for the active server.
    schedule: schedule::ServerSchedule,
    /// Set while a start request is in flight, before the server process
    /// appears in the process scan. Cleared once online, stopped, or timed out.
    starting_since: Option<Instant>,
    icon_preview: Option<IconPreview>,
    icon_preview_rects: Vec<(&'static str, Rect)>,
    /// When true, the viewport follows the selected row. Wheel/touchpad
    /// scrolling turns this off so the list scrolls freely.
    follow_selection: bool,
    dirty: bool,
}

impl App {
    pub fn new(cfg: Config) -> Self {
        let mut cfg = cfg;
        if themes::by_name(&cfg.ui_theme).is_none() {
            cfg.ui_theme = "synthwave".into();
        }
        if !icons::STYLES.contains(&cfg.ui_icons.as_str()) {
            cfg.ui_icons = "unicode".into();
        }
        let shared = Arc::new(RwLock::new(cfg));
        let (tx, rx) = channel();
        let worker_cfg = shared.clone();
        let worker_tx = tx.clone();
        thread::spawn(move || worker_loop(worker_cfg, worker_tx));
        let palette = shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .ui_theme
            .clone();
        let snapshot = Snapshot {
            backups: Arc::new(backups::list_backups(
                &shared.read().unwrap_or_else(|e| e.into_inner()),
            )),
            ..Default::default()
        };
        let props = core::read_properties(&shared.read().unwrap_or_else(|e| e.into_inner()))
            .into_iter()
            .collect();
        let doctor = compute_doctor(&shared.read().unwrap_or_else(|e| e.into_inner()));
        let commands = {
            let mut c: Vec<String> = COMMON_COMMANDS.iter().map(|s| s.to_string()).collect();
            let cache = dirs::home_dir()
                .unwrap_or_default()
                .join(".config/mcctl/commands.json");
            if let Ok(text) = std::fs::read_to_string(cache)
                && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
                && let Some(map) = value.get("commands").and_then(serde_json::Value::as_object)
            {
                c.extend(map.keys().cloned());
            }
            c.sort();
            c.dedup();
            c
        };
        let mut app = Self {
            cfg: shared,
            rx,
            tx,
            view: View::Dash,
            running: true,
            palette,
            snapshot,
            console_lines: VecDeque::new(),
            console_input: String::new(),
            log_lines: VecDeque::new(),
            list_selected: 0,
            list_scroll: 0,
            row_count: 0,
            row_rects: Vec::new(),
            dropdown: None,
            dropdown_index: 0,
            dropdown_kind: DropKind::None,
            dropdown_key: None,
            dropdown_anchor: None,
            dropdown_option_rects: Vec::new(),
            input: InputTarget::None,
            edit_buffer: String::new(),
            input_cursor: None,
            log_pattern: String::new(),
            log_level: 0,
            log_follow: true,
            commands,
            props,
            doctor,
            hover: None,
            toast: String::new(),
            toast_at: Instant::now(),
            nav_rects: Vec::new(),
            confirm: None,
            confirm_rects: Vec::new(),
            advanced_views: BTreeSet::new(),
            advanced_rect: None,
            selected_backup: None,
            update: None,
            update_checking: false,
            update_error: None,
            update_manual: false,
            update_notes: None,
            update_notes_rects: Vec::new(),
            notes_max: 0,
            saved_notes: update::load_notes(),
            restart: None,
            mod_scan: ModScan::default(),
            modpack: None,
            selected_mod_file: None,
            mod_marks: std::collections::BTreeSet::new(),
            mod_anchor: None,
            mod_search: String::new(),
            mod_filter: mods::ModFilter::default(),
            mod_search_rect: None,
            perf_history: VecDeque::new(),
            player_history: VecDeque::new(),
            crash_findings: Vec::new(),
            world_report: None,
            install_software: Software::Paper,
            install_version: String::new(),
            install_target: String::new(),
            install_plan: None,
            import_source: String::new(),
            import_target: String::new(),
            import_plan: None,
            import_error: None,
            import_busy: false,
            import_status: String::new(),
            srv_update_plan: None,
            srv_update_checking: false,
            srv_update_status: String::new(),
            srv_update_backups: Vec::new(),
            schedule: schedule::ServerSchedule::default(),
            starting_since: None,
            icon_preview: None,
            icon_preview_rects: Vec::new(),
            follow_selection: true,
            dirty: true,
        };
        // The updater restarts the binary with this marker set.
        if let Ok(version) = std::env::var("MCCTL_UPDATED_TO") {
            app.notify(format!("updated to v{}", version));
        }
        app
    }

    fn cfg(&self) -> std::sync::RwLockReadGuard<'_, Config> {
        self.cfg.read().unwrap_or_else(|e| e.into_inner())
    }
    fn theme(&self) -> &'static Palette {
        themes::by_name(&self.palette)
            .or_else(|| themes::by_name("synthwave"))
            .unwrap()
    }
    /// Whether the page currently shows its Advanced section.
    fn is_advanced(&self, view: View) -> bool {
        self.advanced_views.contains(&view)
    }
    fn toggle_advanced(&mut self) {
        let view = self.view;
        if !supports_advanced(view) {
            return;
        }
        if !self.advanced_views.remove(&view) {
            self.advanced_views.insert(view);
        }
        self.notify(format!(
            "advanced  {}",
            if self.is_advanced(view) { "on" } else { "off" }
        ));
        self.dirty = true;
    }
    fn icon(&self, name: &str) -> &'static str {
        icons::glyph(name, &self.cfg().ui_icons)
    }
    fn is_starting(&self) -> bool {
        self.starting_since
            .is_some_and(|t| t.elapsed() < Duration::from_secs(20))
    }

    fn notify(&mut self, message: impl Into<String>) {
        self.toast = message.into();
        self.toast_at = Instant::now();
        self.dirty = true;
    }

    fn copy_url(&mut self, url: String) {
        let mut out = std::io::stdout();
        match crossterm::execute!(out, CopyToClipboard::to_clipboard_from(url.as_str())) {
            Ok(_) => self.notify(format!("copied  {}", url)),
            Err(e) => self.notify(format!("copy failed: {}", e)),
        }
    }

    fn goto(&mut self, view: View) {
        self.view = view;
        self.list_selected = 0;
        self.list_scroll = 0;
        self.follow_selection = true;
        self.dropdown = None;
        self.dropdown_kind = DropKind::None;
        self.input = InputTarget::None;
        self.hover = None;
        if view == View::Props {
            let props = core::read_properties(&self.cfg()).into_iter().collect();
            self.props = props;
        }
        if view == View::Mods {
            self.refresh_mods();
        }
        if view == View::Console {
            // Opening the console puts you straight at the prompt.
            self.input = InputTarget::Console;
            self.input_cursor = None;
            if self.console_lines.is_empty() {
                let cfg = self.cfg().clone();
                self.console_lines = core::tail_lines(&core::latest_log(&cfg), 200).into();
            }
        }
        if view == View::Logs {
            self.log_follow = true;
            if self.log_lines.is_empty() {
                // Seed with the tail of latest.log so the view isn't blank.
                let cfg = self.cfg().clone();
                self.log_lines = core::tail_lines(&core::latest_log(&cfg), 200).into();
            }
        }
        if view == View::Doctor {
            let checks = compute_doctor(&self.cfg());
            self.doctor = checks;
        }
        if view == View::Crash {
            let findings = crash::analyze(&self.cfg());
            self.crash_findings = findings;
        }
        if view == View::World {
            let report = world::inspect(&self.cfg());
            self.world_report = Some(report);
        }
        if view == View::Install {
            self.refresh_install_plan();
        }
        if view == View::Import {
            self.refresh_import_plan();
        }
        if view == View::Updates {
            self.refresh_srv_update_backups();
            self.refresh_mods();
        }
        if view == View::Maintenance {
            let cfg = self.cfg().clone();
            self.schedule = schedule::load(&cfg);
        }
        self.dirty = true;
    }

    fn set_theme(&mut self, name: String) {
        if themes::by_name(&name).is_none() {
            return;
        }
        self.palette = name.clone();
        {
            let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
            cfg.ui_theme = name.clone();
            let _ = cfg.save();
        }
        self.notify(format!("theme  {}", name));
    }
    fn cycle_theme(&mut self) {
        let names = themes::names();
        let i = names.iter().position(|n| *n == self.palette).unwrap_or(0);
        self.set_theme(names[(i + 1) % names.len()].to_string());
    }
    // ---------- data sections ----------

    fn sections(&self) -> Vec<Section> {
        match self.view {
            View::Dash => {
                let online = !self.snapshot.procs.is_empty();
                let starting = self.is_starting();
                let mut actions = Vec::new();
                if online {
                    actions.push(Row::action("stop", "stop server", "stop"));
                    actions.push(Row::action("restart", "restart", "restart"));
                } else if starting {
                    actions.push(Row::action("stop", "stop server", "stop"));
                } else {
                    actions.push(Row::action("start", "start server", "start"));
                }
                if !Path::new(&self.cfg().server_dir).is_dir() {
                    actions.insert(
                        0,
                        Row::action(
                            "server",
                            "server folder not found · open setup",
                            "setup_view",
                        ),
                    );
                }
                actions.push(Row::action("backup", "create backup", "backup_new"));
                actions.push(Row::action("console", "open console", "console"));
                if let Some(info) = &self.update {
                    actions.push(Row::action(
                        "update",
                        format!("update to v{}", info.version),
                        "update_apply",
                    ));
                }
                let recent: Vec<PlayerEvent> =
                    self.player_history.iter().rev().take(12).cloned().collect();
                let activity = if recent.is_empty() {
                    vec![Row::muted("activity", "no player events yet")]
                } else {
                    recent
                        .iter()
                        .map(|e| Row::plain(e.time.clone(), format!("{} {}", e.player, e.action)))
                        .collect()
                };
                vec![
                    Section {
                        title: "ACTIONS",
                        rows: actions,
                    },
                    Section {
                        title: "MONITORING",
                        rows: self.monitoring_rows(),
                    },
                    Section {
                        title: "ACTIVITY",
                        rows: activity,
                    },
                ]
            }
            View::Console => vec![Section {
                title: "CONSOLE",
                rows: vec![Row::action(
                    "input",
                    self.console_input.clone(),
                    "console_input",
                )],
            }],
            View::Players => {
                let online = !self.snapshot.procs.is_empty();
                let players: Vec<Row> = if self.snapshot.ping.players.is_empty() {
                    vec![Row::muted(
                        "",
                        if online {
                            "no players online"
                        } else {
                            "server is offline"
                        },
                    )]
                } else {
                    self.snapshot
                        .ping
                        .players
                        .iter()
                        .map(|n| Row::plain(n.clone(), "online"))
                        .collect()
                };
                let recent: Vec<PlayerEvent> =
                    self.player_history.iter().rev().take(20).cloned().collect();
                let activity: Vec<Row> = if recent.is_empty() {
                    vec![Row::muted("", "no player events yet")]
                } else {
                    recent
                        .iter()
                        .map(|e| Row::plain(e.time.clone(), format!("{} {}", e.player, e.action)))
                        .collect()
                };
                vec![
                    Section {
                        title: "ONLINE",
                        rows: players,
                    },
                    Section {
                        title: "ACTIVITY",
                        rows: activity,
                    },
                ]
            }
            View::Agents => {
                let detected: Vec<Row> = if self.snapshot.agents.is_empty() {
                    vec![Row::muted("", "no agents detected")]
                } else {
                    self.snapshot
                        .agents
                        .iter()
                        .map(|a| {
                            let ports = if a.ports.is_empty() {
                                "—".to_string()
                            } else {
                                a.ports
                                    .iter()
                                    .map(|p| format!(":{}", p))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            };
                            Row::plain(
                                a.name.clone(),
                                format!("{} · pid {} · {}", a.kind, a.pid, ports),
                            )
                        })
                        .collect()
                };
                let urls: Vec<Row> = if self.snapshot.urls.is_empty() {
                    vec![Row::muted("", "no public URLs")]
                } else {
                    self.snapshot
                        .urls
                        .iter()
                        .map(|u| Row {
                            label: String::new(),
                            value: u.clone(),
                            action: Some("url_copy".into()),
                            dropdown: false,
                            payload: Some(u.clone()),
                            tone: Tone::Normal,
                        })
                        .collect()
                };
                vec![
                    Section {
                        title: "DETECTED",
                        rows: detected,
                    },
                    Section {
                        title: "PUBLIC URLS",
                        rows: urls,
                    },
                    Section {
                        title: "ACTIONS",
                        rows: vec![Row::action("rescan", "scan again", "scan")],
                    },
                ]
            }
            View::Logs => vec![Section {
                title: "FILTER",
                rows: vec![
                    Row::dropdown(
                        "level",
                        ["ALL", "INFO", "WARN", "ERROR"][self.log_level].to_string(),
                        "log_level",
                    ),
                    Row::action(
                        "search",
                        if self.log_pattern.is_empty() {
                            "none".into()
                        } else {
                            self.log_pattern.clone()
                        },
                        "log_search",
                    ),
                    Row::action(
                        "follow",
                        if self.log_follow { "on" } else { "paused" }.to_string(),
                        "log_follow",
                    ),
                ],
            }],
            View::Backups => {
                let rows: Vec<Row> = self
                    .snapshot
                    .backups
                    .iter()
                    .map(|b| Row {
                        label: b.name.clone(),
                        value: format!(
                            "{} · {} · {}",
                            b.created,
                            backups::human_size(b.size),
                            if b.full { "full" } else { "world" }
                        ),
                        action: Some("restore".into()),
                        dropdown: false,
                        payload: Some(b.name.clone()),
                        tone: Tone::Normal,
                    })
                    .collect();
                let has_backups = !self.snapshot.backups.is_empty();
                let mut out = vec![
                    Section {
                        title: "ACTIONS",
                        rows: vec![
                            Row::action("create", "new backup", "backup_new"),
                            if has_backups {
                                Row::action("restore", "restore selected", "restore")
                            } else {
                                Row::disabled("restore", "no backups yet")
                            },
                            if has_backups {
                                Row::action("prune", "delete old backups", "prune")
                            } else {
                                Row::disabled("prune", "nothing to prune")
                            },
                        ],
                    },
                    Section {
                        title: "BACKUPS",
                        rows,
                    },
                ];
                if self.is_advanced(View::Backups) {
                    let cfg = self.cfg();
                    out.push(Section {
                        title: "STORAGE",
                        rows: vec![
                            Row::action("Backup folder", cfg.backup_dir.clone(), "set_backup_dir"),
                            Row::dropdown("Backups to keep", cfg.backup_keep.to_string(), "keep"),
                        ],
                    });
                }
                out
            }
            View::Mods => {
                let mut sections = Vec::new();
                let value = |m: &mods::ModInfo| -> String {
                    let mut bits = Vec::new();
                    if self.mod_marks.contains(&m.file) {
                        bits.push("● mods".to_string());
                    }
                    bits.push(m.version.clone());
                    if !m.enabled {
                        bits.push("disabled".into());
                    }
                    if !m.duplicates.is_empty() {
                        bits.push(format!("dup x{}", m.duplicates.len() + 1));
                    }
                    bits.join(" · ")
                };
                let mod_row = |m: &mods::ModInfo| {
                    Row::action(m.name.clone(), value(m), &format!("mod_select:{}", m.file))
                };
                let visible: Vec<&mods::ModInfo> = self
                    .mod_filter
                    .indices()
                    .iter()
                    .filter_map(|&i| self.mod_scan.mods.get(i))
                    .collect();
                if self.mod_scan.mods.is_empty() {
                    sections.push(Section {
                        title: "MODS",
                        rows: vec![Row::plain(
                            "",
                            self.mod_scan
                                .error
                                .clone()
                                .unwrap_or_else(|| "no mods found in mods/".into()),
                        )],
                    });
                } else if visible.is_empty() {
                    sections.push(Section {
                        title: "SEARCH",
                        rows: vec![Row::plain(
                            "",
                            format!("no mods match '{}'", self.mod_search.trim()),
                        )],
                    });
                } else {
                    // The scan lists enabled mods first, so the flat row index
                    // still maps onto the filtered list across both sections.
                    let enabled: Vec<&mods::ModInfo> =
                        visible.iter().copied().filter(|m| m.enabled).collect();
                    let disabled: Vec<&mods::ModInfo> =
                        visible.iter().copied().filter(|m| !m.enabled).collect();
                    if !enabled.is_empty() {
                        sections.push(Section {
                            title: "ENABLED MODS",
                            rows: enabled.iter().map(|m| mod_row(m)).collect(),
                        });
                    }
                    if !disabled.is_empty() {
                        sections.push(Section {
                            title: "DISABLED MODS",
                            rows: disabled.iter().map(|m| mod_row(m)).collect(),
                        });
                    }
                }
                let dupes = self.mod_scan.duplicate_groups();
                if !dupes.is_empty() {
                    sections.push(Section {
                        title: "DUPLICATES",
                        rows: dupes
                            .into_iter()
                            .map(|(id, files)| Row::plain(id, files.join(", ")))
                            .collect(),
                    });
                }
                // Chips name what they will act on, so a click is never a
                // surprise; the remembered selection survives the click.
                let marked = self.marked_mods();
                let current = self
                    .mod_filter
                    .indices()
                    .get(self.list_selected)
                    .and_then(|&i| self.mod_scan.mods.get(i))
                    .cloned()
                    .or_else(|| {
                        self.selected_mod_file
                            .as_ref()
                            .and_then(|f| self.mod_scan.mods.iter().find(|m| &m.file == f).cloned())
                    });
                if self.is_advanced(View::Mods) {
                    if let Some(m) = &current {
                        let mut rows = vec![
                            Row::plain("File", m.file.clone()),
                            Row::plain("Mod ID", m.id.clone()),
                            Row::plain("Version", m.version.clone()),
                            Row::plain("Size", backups::human_size(m.size)),
                            Row::plain("Status", if m.enabled { "enabled" } else { "disabled" }),
                        ];
                        if !m.duplicates.is_empty() {
                            rows.push(Row::plain("Duplicates", m.duplicates.join(", ")));
                        }
                        sections.push(Section {
                            title: "SELECTED MOD",
                            rows,
                        });
                    }
                    if let Some(pack) = &self.modpack {
                        let diff = mods::modpack_diff(&self.mod_scan, pack);
                        let mut rows = vec![
                            Row::plain(
                                pack.name.clone(),
                                if pack.version.is_empty() {
                                    pack.source.clone()
                                } else {
                                    format!("v{} · {}", pack.version, pack.source)
                                },
                            ),
                            Row::plain("missing", diff.missing.len().to_string()),
                            Row::plain("extra", diff.extra.len().to_string()),
                        ];
                        for file in diff.missing.iter().take(20) {
                            rows.push(Row::plain("", format!("  missing {}", file)));
                        }
                        for file in diff.extra.iter().take(20) {
                            rows.push(Row::plain("", format!("  extra {}", file)));
                        }
                        sections.push(Section {
                            title: "MODPACK",
                            rows,
                        });
                    }
                }
                let toggle = if !marked.is_empty() {
                    if marked.iter().all(|m| m.enabled) {
                        format!("disable {} mods", marked.len())
                    } else {
                        format!("enable {} mods", marked.len())
                    }
                } else {
                    match &current {
                        Some(m) if m.enabled => format!("disable {}", m.name),
                        Some(m) => format!("enable {}", m.name),
                        None => "enable/disable selected".to_string(),
                    }
                };
                let delete = if marked.len() > 1 {
                    format!("delete {} mods", marked.len())
                } else {
                    match &current {
                        Some(m) => format!("delete {}", m.name),
                        None => "delete selected".to_string(),
                    }
                };
                let mut actions = vec![Row::action("toggle", toggle, "mod_toggle")];
                if !marked.is_empty() {
                    actions.push(Row::action("clear", "clear selected", "mod_unmark"));
                }
                actions.push(Row::action("rescan", "rescan mods/", "mod_rescan"));
                // Destructive action always sits last.
                actions.push(Row::action("delete", delete, "mod_delete"));
                sections.push(Section {
                    title: "ACTIONS",
                    rows: actions,
                });
                sections
            }
            View::Props => {
                // Group by category, ordered by importance (see CATEGORY_ORDER).
                type RankedRows = Vec<(usize, String, Row)>;
                let show_advanced = self.is_advanced(View::Props);
                let mut categories: Vec<&'static str> = CATEGORY_ORDER.to_vec();
                if show_advanced {
                    categories.extend(ADVANCED_CATEGORIES.iter().copied());
                }
                let mut grouped: Vec<(&'static str, RankedRows)> = categories
                    .into_iter()
                    .map(|title| (title, Vec::new()))
                    .collect();
                for (key, value) in &self.props {
                    let (title, rank) = prop_category(key);
                    if !show_advanced && ADVANCED_CATEGORIES.contains(&title) {
                        continue;
                    }
                    let editing = matches!(&self.input,
                        InputTarget::Field(field) if field == &format!("prop:{}", key));
                    let shown = if editing {
                        cursor_text(&self.edit_buffer, self.input_cursor)
                    } else if key.contains("secret") || key.contains("password") {
                        "••••••".into()
                    } else {
                        value.clone()
                    };
                    let mut row = Row::prop(key, shown);
                    row.label = prop_label(key);
                    if editing {
                        row.dropdown = false; // typing: no chevron
                    }
                    if let Some((_, rows)) = grouped.iter_mut().find(|(t, _)| *t == title) {
                        rows.push((rank, key.clone(), row));
                    }
                }
                // Server icon is a file, not a property - show it under identity.
                let icon_exists = self.cfg().sp(&["server-icon.png"]).is_file();
                if let Some((_, rows)) = grouped.iter_mut().find(|(t, _)| *t == "SERVER") {
                    rows.push((
                        1,
                        "server-icon".into(),
                        Row::action(
                            "Server icon",
                            if icon_exists { "custom" } else { "default" },
                            "server_icon",
                        ),
                    ));
                }
                grouped
                    .into_iter()
                    .filter(|(_, rows)| !rows.is_empty())
                    .map(|(title, mut rows)| {
                        rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                        Section {
                            title,
                            rows: rows.into_iter().map(|(_, _, r)| r).collect(),
                        }
                    })
                    .collect()
            }
            View::Doctor => {
                let rows: Vec<Row> = self
                    .doctor
                    .iter()
                    .map(|(name, _, detail)| Row::plain(name.clone(), detail.clone()))
                    .collect();
                vec![
                    Section {
                        title: "CHECKS",
                        rows,
                    },
                    Section {
                        title: "ACTIONS",
                        rows: vec![Row::action("rerun", "run checks again", "doctor_rerun")],
                    },
                ]
            }
            View::Crash => {
                let mut rows: Vec<Row> = Vec::new();
                if self.crash_findings.is_empty() {
                    rows.push(Row::plain(
                        "analysis",
                        "no known crash causes found in logs",
                    ));
                } else {
                    for finding in &self.crash_findings {
                        rows.push(Row::plain(
                            format!("{} [{}]", finding.cause, finding.confidence.label()),
                            finding.detail.clone(),
                        ));
                        for line in &finding.evidence {
                            rows.push(Row::plain("evidence", line.clone()));
                        }
                        rows.push(Row::plain("try", finding.advice.clone()));
                    }
                }
                vec![
                    Section {
                        title: "FINDINGS",
                        rows,
                    },
                    Section {
                        title: "ACTIONS",
                        rows: vec![
                            Row::action("analyze", "analyze logs again", "crash_analyze"),
                            Row::action(
                                "export",
                                "export diagnostic report (redacted)",
                                "crash_export",
                            ),
                        ],
                    },
                ]
            }
            View::World => {
                let report = self
                    .world_report
                    .clone()
                    .unwrap_or_else(|| world::inspect(&self.cfg()));
                let recent: Vec<String> = if self.log_lines.is_empty() {
                    let cfg = self.cfg();
                    core::tail_lines(&core::latest_log(&cfg), 200)
                } else {
                    self.log_lines.iter().cloned().collect()
                };
                let chunky = world::chunky_info(&self.cfg(), &recent);
                let mut usage_rows: Vec<Row> = Vec::new();
                if !report.world_exists {
                    usage_rows.push(Row::plain(
                        "world",
                        format!("missing '{}' folder", report.level),
                    ));
                } else {
                    for dim in &report.dimensions {
                        usage_rows.push(Row::plain(
                            dim.name.to_lowercase(),
                            if dim.exists {
                                backups::human_size(dim.bytes)
                            } else {
                                "not present".into()
                            },
                        ));
                    }
                    let advanced = self.is_advanced(View::World);
                    if advanced {
                        for folder in &report.folders {
                            usage_rows.push(Row::plain(
                                folder.path.clone(),
                                format!(
                                    "{} · {} file(s)",
                                    backups::human_size(folder.bytes),
                                    folder.files
                                ),
                            ));
                        }
                    }
                    usage_rows.push(Row::plain("total", backups::human_size(report.total_bytes)));
                }
                let check_rows: Vec<Row> = report
                    .checks
                    .iter()
                    .map(|check| {
                        Row::plain(
                            check.name.clone(),
                            format!("{}  {}", if check.ok { "ok" } else { "!" }, check.detail),
                        )
                    })
                    .collect();
                let warning_rows: Vec<Row> = report
                    .warnings
                    .iter()
                    .map(|w| Row::plain("warning", w.clone()))
                    .collect();
                let cleanup_rows: Vec<Row> = if report.cleanup.is_empty() {
                    vec![Row::plain("", "nothing to clean up")]
                } else {
                    report
                        .cleanup
                        .iter()
                        .map(|item| {
                            Row::plain(
                                item.what.clone(),
                                format!("{} · {}", item.detail, backups::human_size(item.bytes)),
                            )
                        })
                        .collect()
                };
                let chunky_rows = if chunky.installed {
                    vec![Row::plain(
                        "chunky",
                        format!(
                            "{} · {}",
                            chunky.jar.clone().unwrap_or_default(),
                            chunky
                                .progress
                                .map(|p| format!("{:.1}%", p))
                                .unwrap_or_else(|| "idle".into())
                        ),
                    )]
                } else {
                    vec![Row::plain("chunky", "not installed in server/ or plugins/")]
                };
                let advanced = self.is_advanced(View::World);
                let mut action_rows = vec![Row::action("scan", "scan world again", "world_scan")];
                if advanced && chunky.installed {
                    action_rows.push(Row::action("chunky", "start pregeneration", "chunky_start"));
                    action_rows.push(Row::action(
                        "chunky",
                        "cancel pregeneration",
                        "chunky_cancel",
                    ));
                }
                let mut out = vec![
                    Section {
                        title: "USAGE",
                        rows: usage_rows,
                    },
                    Section {
                        title: "CHECKS",
                        rows: check_rows,
                    },
                ];
                if !warning_rows.is_empty() {
                    out.push(Section {
                        title: "WARNINGS",
                        rows: warning_rows,
                    });
                }
                if advanced {
                    out.push(Section {
                        title: "CLEANUP (REPORT ONLY)",
                        rows: cleanup_rows,
                    });
                    out.push(Section {
                        title: "CHUNKY",
                        rows: chunky_rows,
                    });
                }
                out.push(Section {
                    title: "ACTIONS",
                    rows: action_rows,
                });
                out
            }
            View::Install => {
                let editing_version = matches!(
                    &self.input,
                    InputTarget::Field(f) if f == "install:version"
                );
                let editing_target = matches!(
                    &self.input,
                    InputTarget::Field(f) if f == "install:target"
                );
                let version_shown = if editing_version {
                    cursor_text(&self.edit_buffer, self.input_cursor)
                } else if self.install_version.trim().is_empty() {
                    "(enter version, e.g. 1.21.4)".into()
                } else {
                    self.install_version.clone()
                };
                let target_shown = if editing_target {
                    cursor_text(&self.edit_buffer, self.input_cursor)
                } else if self.install_target.trim().is_empty() {
                    "(choose an empty or new folder)".into()
                } else {
                    self.install_target.clone()
                };
                let plan = self.install_plan.as_ref();
                let java_value = match plan {
                    Some(p) if p.java_required > 0 => match p.java_detected {
                        Some(det) if det >= p.java_required => {
                            format!("needs {} · found {} (ok)", p.java_required, det)
                        }
                        Some(det) => format!("needs {} · found {} (too old)", p.java_required, det),
                        None => format!(
                            "needs {} · not detected from {}",
                            p.java_required,
                            self.cfg().java
                        ),
                    },
                    _ => "enter a Minecraft version to check".into(),
                };
                let disk_value = match plan {
                    Some(p) => format!(
                        "need {} · free {}",
                        backups::human_size(p.disk_need),
                        p.disk_free
                            .map(backups::human_size)
                            .unwrap_or_else(|| "unknown".into())
                    ),
                    None => "unknown".into(),
                };
                let memory_value = plan
                    .map(|p| p.memory.clone())
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| "(default)".into());
                let advanced = self.is_advanced(View::Install);
                let mut installer_rows = vec![
                    Row::dropdown("Software", self.install_software.name(), "install_software"),
                    Row::action("Minecraft version", version_shown, "install_version"),
                    Row::action("Install folder", target_shown, "install_target"),
                ];
                if advanced {
                    installer_rows.push(Row::plain("Java", java_value));
                    installer_rows.push(Row::plain("Memory", memory_value));
                    installer_rows.push(Row::plain("Disk space", disk_value));
                }
                let step_rows = match plan {
                    Some(p) if !p.steps.is_empty() => p
                        .steps
                        .iter()
                        .enumerate()
                        .map(|(i, step)| {
                            Row::plain(format!("{}. {}", i + 1, step.title), step.detail.clone())
                        })
                        .collect(),
                    _ => vec![Row::plain("", "no preview yet")],
                };
                let warning_rows: Vec<Row> = plan
                    .map(|p| {
                        p.warnings
                            .iter()
                            .map(|w| Row::plain("warning", w.clone()).with_tone(Tone::Warn))
                            .collect()
                    })
                    .unwrap_or_default();
                let can_install = plan.is_some_and(|p| p.can_install);
                let resumable = plan.is_some_and(|p| p.resumable);
                let install_label = if !can_install {
                    "fix warnings to install"
                } else if resumable {
                    "resume download and install"
                } else {
                    "download and install"
                };
                let mut action_rows = vec![
                    Row::action("install", install_label, "install_run"),
                    Row::action("browse", "choose install folder", "install_pick_target"),
                ];
                if advanced {
                    action_rows.push(Row::action("preview", "refresh preview", "install_refresh"));
                    action_rows.push(Row::action(
                        "cleanup",
                        "clean up interrupted install",
                        "install_cleanup",
                    ));
                }
                let mut out = vec![Section {
                    title: "INSTALLER",
                    rows: installer_rows,
                }];
                if advanced {
                    out.push(Section {
                        title: "PREVIEW",
                        rows: step_rows,
                    });
                }
                if !warning_rows.is_empty() {
                    out.push(Section {
                        title: "WARNINGS",
                        rows: warning_rows,
                    });
                }
                out.push(Section {
                    title: "ACTIONS",
                    rows: action_rows,
                });
                out
            }
            View::Import => {
                let editing_target = matches!(
                    &self.input,
                    InputTarget::Field(f) if f == "import:target"
                );
                let target_shown = if editing_target {
                    cursor_text(&self.edit_buffer, self.input_cursor)
                } else if self.import_target.trim().is_empty() {
                    "(choose an empty or new folder)".into()
                } else {
                    self.import_target.clone()
                };
                let source_kind = self.import_source_kind();
                let source_shown = if self.import_source.trim().is_empty() {
                    "(nothing selected)".into()
                } else {
                    self.import_source.clone()
                };
                let plan = self.import_plan.as_ref();
                let advanced = self.is_advanced(View::Import);

                let mut source_rows = vec![
                    Row::plain("Type", source_kind),
                    Row::plain("Path", source_shown),
                ];
                if self.import_source.trim().is_empty() {
                    source_rows.push(Row::muted(
                        "tip",
                        "choose a server folder or ZIP archive to start",
                    ));
                    source_rows.push(Row::muted("note", "the source is never modified"));
                }
                let mut destination_rows =
                    vec![Row::action("Path", target_shown, "import_pick_target")];
                if self.import_target.trim().is_empty() {
                    destination_rows.push(Row::muted("tip", "an empty or new folder is required"));
                }

                let mut preview_rows: Vec<Row> = Vec::new();
                if let Some(p) = plan {
                    preview_rows.push(Row::plain(
                        "Software",
                        if p.software.is_empty() {
                            "unknown".into()
                        } else {
                            p.software.clone()
                        },
                    ));
                    preview_rows.push(Row::plain(
                        "Minecraft",
                        p.mc_version.clone().unwrap_or_else(|| "unknown".into()),
                    ));
                    let java = match p.java_required {
                        Some(required) => match p.java_detected {
                            Some(det) if det >= required => {
                                format!("needs {} · found {} (ok)", required, det)
                            }
                            Some(det) => {
                                format!("needs {} · found {} (too old)", required, det)
                            }
                            None => format!(
                                "needs {} · not detected from {}",
                                required,
                                self.cfg().java
                            ),
                        },
                        None => "version unknown".into(),
                    };
                    preview_rows.push(Row::plain("Java", java).with_tone(match p.java_required {
                        Some(required) if p.java_detected.is_some_and(|d| d < required) => {
                            Tone::Warn
                        }
                        _ => Tone::Normal,
                    }));
                    if advanced {
                        preview_rows.push(Row::plain("Mods", p.mods.to_string()));
                        preview_rows.push(Row::plain("Plugins", p.plugins.to_string()));
                    }
                    preview_rows.push(Row::plain(
                        "Size",
                        format!(
                            "{} file(s) · {}",
                            p.total_files,
                            backups::human_size(p.total_bytes)
                        ),
                    ));
                } else {
                    preview_rows.push(Row::muted(
                        "",
                        if self.import_source.trim().is_empty() {
                            "no source scanned yet"
                        } else {
                            "choose a destination to scan the source"
                        },
                    ));
                }

                let dim_rows: Vec<Row> = match plan {
                    Some(p) if !p.dimensions.is_empty() => p
                        .dimensions
                        .iter()
                        .map(|d| {
                            Row::plain(
                                d.name.clone(),
                                if d.exists {
                                    format!(
                                        "{} · {} file(s)",
                                        backups::human_size(d.bytes),
                                        d.files
                                    )
                                } else {
                                    "not present".into()
                                },
                            )
                            .with_tone(if d.exists {
                                Tone::Normal
                            } else {
                                Tone::Muted
                            })
                        })
                        .collect(),
                    Some(_) => vec![Row::muted("", "no world dimensions found")],
                    None => vec![Row::muted("", "scan the source to see dimensions")],
                };
                let missing_rows: Vec<Row> = match plan {
                    Some(p) if p.missing.is_empty() => vec![Row::plain("", "none")],
                    Some(p) => p
                        .missing
                        .iter()
                        .map(|m| Row::plain("missing", m.clone()).with_tone(Tone::Warn))
                        .collect(),
                    None => vec![Row::muted("", "not scanned yet")],
                };
                let mut warning_rows: Vec<Row> = Vec::new();
                if let Some(err) = &self.import_error {
                    warning_rows.push(Row::plain("error", err.clone()).with_tone(Tone::Error));
                }
                if let Some(p) = plan {
                    for b in &p.blocking {
                        warning_rows.push(Row::plain("blocked", b.clone()).with_tone(Tone::Error));
                    }
                    for w in &p.warnings {
                        warning_rows.push(Row::plain("warning", w.clone()).with_tone(Tone::Warn));
                    }
                }
                if warning_rows.is_empty() && plan.is_some() {
                    warning_rows.push(Row::muted("", "none"));
                }

                let mut status_rows: Vec<Row> = Vec::new();
                if self.import_busy {
                    status_rows.push(Row::plain("importing", "copying files in background…"));
                }
                if !self.import_status.is_empty() {
                    let tone = if self.import_status.starts_with("error") {
                        Tone::Error
                    } else {
                        Tone::Ok
                    };
                    status_rows.push(
                        Row::plain("last import", self.import_status.clone()).with_tone(tone),
                    );
                }

                let import_row = if self.import_busy {
                    Row::disabled("import", "importing…")
                } else {
                    match plan {
                        Some(p) if p.can_import => {
                            Row::action("import", "import copy", "import_run")
                                .with_tone(Tone::Primary)
                        }
                        Some(_) => Row::disabled("import", "unavailable · fix blockers first"),
                        None => Row::disabled("import", "choose source and destination first"),
                    }
                };
                let mut out = vec![
                    Section {
                        title: "SOURCE",
                        rows: source_rows,
                    },
                    Section {
                        title: "DESTINATION",
                        rows: destination_rows,
                    },
                    Section {
                        title: "PREVIEW",
                        rows: preview_rows,
                    },
                ];
                if advanced {
                    out.push(Section {
                        title: "DIMENSIONS",
                        rows: dim_rows,
                    });
                    out.push(Section {
                        title: "MISSING FILES",
                        rows: missing_rows,
                    });
                }
                if !warning_rows.is_empty() || plan.is_some() {
                    out.push(Section {
                        title: "WARNINGS",
                        rows: warning_rows,
                    });
                }
                if !status_rows.is_empty() {
                    out.push(Section {
                        title: "STATUS",
                        rows: status_rows,
                    });
                }
                let action_rows = vec![
                    import_row,
                    Row::action("folder", "choose server folder", "import_pick_folder"),
                    Row::action("archive", "choose ZIP archive", "import_pick_zip"),
                ];
                out.push(Section {
                    title: "ACTIONS",
                    rows: action_rows,
                });
                out
            }
            View::Updates => {
                let advanced = self.is_advanced(View::Updates);
                let mut status_rows: Vec<Row> = Vec::new();
                if self.srv_update_checking {
                    status_rows.push(Row::plain(
                        "checking",
                        "contacting software and mod sources…",
                    ));
                }
                if let Some(plan) = &self.srv_update_plan {
                    if advanced {
                        status_rows.push(Row::plain(
                            "checked",
                            if plan.checked.is_empty() {
                                "just now".into()
                            } else {
                                plan.checked.clone()
                            },
                        ));
                    }
                    status_rows.push(Row::plain("software", plan.server.software.clone()));
                    status_rows.push(Row::plain("installed", plan.server.installed.clone()));
                    status_rows.push(Row::plain(
                        "latest",
                        if plan.server.latest.is_empty() {
                            "unknown".into()
                        } else {
                            plan.server.latest.clone()
                        },
                    ));
                    status_rows.push(Row::plain("status", plan.server.status.clone()));
                    if advanced && !plan.server.note.is_empty() {
                        status_rows.push(Row::plain("note", plan.server.note.clone()));
                    }
                } else if !self.srv_update_checking {
                    status_rows.push(Row::plain(
                        "",
                        "no update check yet — run check to compare with official sources",
                    ));
                }
                if !self.srv_update_status.is_empty() {
                    status_rows.push(Row::plain("last action", self.srv_update_status.clone()));
                }
                if status_rows.is_empty() {
                    status_rows.push(Row::plain("status", "checking for updates…"));
                }

                let change_rows: Vec<Row> = match &self.srv_update_plan {
                    Some(plan) if !plan.changes.is_empty() => plan
                        .changes
                        .iter()
                        .map(|change| {
                            let mut value = format!(
                                "{} → {} · {}",
                                change.from_version, change.to_version, change.target
                            );
                            if let Some(old) = &change.remove {
                                value.push_str(&format!(" (removes {})", old));
                            }
                            Row::plain(format!("{} · {}", change.kind, change.label), value)
                        })
                        .collect(),
                    Some(_) => vec![Row::plain("", "no file changes needed")],
                    None => vec![Row::plain("", "check for updates first")],
                };

                let error_rows: Vec<Row> = match &self.srv_update_plan {
                    Some(plan) if !plan.errors.is_empty() => plan
                        .errors
                        .iter()
                        .map(|e| Row::plain("error", e.clone()))
                        .collect(),
                    _ => vec![Row::plain("", "none")],
                };

                let mod_rows: Vec<Row> = match &self.srv_update_plan {
                    Some(plan) if !plan.mods.is_empty() => plan
                        .mods
                        .iter()
                        .map(|m| {
                            let latest = m.latest.clone().unwrap_or_else(|| "?".into());
                            Row::plain(
                                m.name.clone(),
                                format!("{} → {} · {} · {}", m.installed, latest, m.status, m.file),
                            )
                        })
                        .collect(),
                    Some(_) => vec![Row::plain("", "no mods found")],
                    None => vec![Row::plain("", "check to inspect installed mods")],
                };

                let backup_rows: Vec<Row> = if self.srv_update_backups.is_empty() {
                    vec![Row::plain("", "no update backups yet")]
                } else {
                    self.srv_update_backups
                        .iter()
                        .map(|b| {
                            Row::action(
                                "rollback",
                                format!("{} · {} change(s) · {}", b.name, b.changed, b.created),
                                &format!("srv_update_rollback:{}", b.name),
                            )
                        })
                        .collect()
                };

                let mut action_rows = vec![
                    Row::action("check", "check for updates", "srv_update_check"),
                    Row::action("test", "test update on a copy", "srv_update_test"),
                    Row::action("apply", "apply update (backup first)", "srv_update_apply"),
                ];
                if advanced && self.srv_update_backups.is_empty() {
                    action_rows.push(Row::plain(
                        "rollback",
                        "apply an update first to create a rollback point",
                    ));
                }
                let has_errors = self
                    .srv_update_plan
                    .as_ref()
                    .is_some_and(|p| !p.errors.is_empty());
                let mut out = vec![Section {
                    title: "STATUS",
                    rows: status_rows,
                }];
                if self.srv_update_plan.is_some() {
                    out.push(Section {
                        title: "PLANNED CHANGES",
                        rows: change_rows,
                    });
                }
                // Mod-level detail is technical; Basic keeps the summary count
                // in the header and skips the long per-mod list.
                if advanced {
                    out.push(Section {
                        title: "MODS",
                        rows: mod_rows,
                    });
                }
                if has_errors {
                    out.push(Section {
                        title: "ISSUES",
                        rows: error_rows,
                    });
                }
                if !self.srv_update_backups.is_empty() {
                    out.push(Section {
                        title: "UPDATE BACKUPS",
                        rows: backup_rows,
                    });
                }
                out.push(Section {
                    title: "ACTIONS",
                    rows: action_rows,
                });
                out
            }
            View::Maintenance => {
                let now = schedule::now_secs();
                let advanced = self.is_advanced(View::Maintenance);
                let mut schedule_rows: Vec<Row> = Vec::new();
                for kind in schedule::Kind::ALL {
                    let task = self.schedule.task(kind);
                    schedule_rows.push(Row::dropdown(
                        kind.label(),
                        schedule::format_interval(task.every_minutes, task.enabled),
                        &format!("sched_interval:{}", kind.id()),
                    ));
                    let next = if task.enabled && task.next_run > 0 {
                        format!(
                            "{} ({})",
                            schedule::format_in(task.next_run.saturating_sub(now)),
                            schedule::format_time(task.next_run)
                        )
                    } else {
                        "paused".into()
                    };
                    schedule_rows.push(Row::plain(format!("{} · next", kind.label()), next));
                    if advanced {
                        let last = if task.last_run == 0 {
                            if task.last_status.is_empty() {
                                "never".into()
                            } else {
                                format!("{} · {}", task.last_status, task.last_result)
                            }
                        } else {
                            format!(
                                "{} · {} · {}",
                                schedule::format_epoch(task.last_run),
                                task.last_status,
                                task.last_result
                            )
                        };
                        schedule_rows.push(Row::plain(format!("{} · last", kind.label()), last));
                    }
                }
                if advanced {
                    schedule_rows.push(Row::dropdown(
                        "restart warning",
                        schedule::warn_label(self.schedule.restarts.warn_seconds),
                        "sched_warn",
                    ));
                    schedule_rows.push(Row::dropdown(
                        "players online",
                        schedule::policy_label(self.schedule.policy, self.schedule.defer_minutes),
                        "sched_policy",
                    ));
                }
                let next_summary = match self.schedule.next_task() {
                    Some((kind, at)) => format!(
                        "{} {} ({})",
                        kind.label(),
                        schedule::format_in(at.saturating_sub(now)),
                        schedule::format_time(at)
                    ),
                    None => "nothing scheduled".into(),
                };
                schedule_rows.push(Row::plain("next task", next_summary));
                let pause_row = if self.schedule.any_enabled() {
                    Row::action("pause", "pause all maintenance", "sched_pause")
                } else {
                    Row::action("resume", "resume all maintenance", "sched_resume")
                };
                let mut actions = vec![
                    Row::action("backup", "run backup now", "sched_run:backup"),
                    Row::action("restart", "run restart now", "sched_run:restart"),
                    Row::action("cleanup", "run cleanup now", "sched_run:cleanup"),
                    pause_row,
                ];
                if advanced {
                    actions.push(Row::action("reload", "reload schedule", "sched_reload"));
                }
                vec![
                    Section {
                        title: "SCHEDULE",
                        rows: schedule_rows,
                    },
                    Section {
                        title: "ACTIONS",
                        rows: actions,
                    },
                ]
            }
            View::Settings => {
                let advanced = self.is_advanced(View::Settings);
                let profile_rows = {
                    let (active, names): (String, Vec<String>) = {
                        let cfg = self.cfg();
                        (cfg.profile_name(), cfg.profiles.keys().cloned().collect())
                    };
                    let mut rows: Vec<Row> = names
                        .iter()
                        .map(|n| {
                            Row::action(
                                "profile",
                                if *n == active {
                                    format!("{}  (active)", n)
                                } else {
                                    n.clone()
                                },
                                &format!("profile:{}", n),
                            )
                        })
                        .collect();
                    rows.push(Row::action(
                        "new",
                        "duplicate current server",
                        "profile_new",
                    ));
                    if names.len() > 1 {
                        rows.push(Row::action(
                            "delete",
                            format!("profile {}", active),
                            "profile_delete",
                        ));
                    }
                    rows
                };
                let cfg = self.cfg();
                let mut server_rows = vec![
                    Row::action("Server folder", cfg.server_dir.clone(), "set_server_dir"),
                    Row::action("Java binary", cfg.java.clone(), "set_java"),
                ];
                if advanced {
                    server_rows.push(Row::action(
                        "JVM arguments",
                        cfg.jvm_args.clone(),
                        "set_jvm_args",
                    ));
                }
                server_rows.push(Row::dropdown("Server jar", cfg.jar.clone(), "set_jar"));
                let mut sections = vec![
                    Section {
                        title: "PROFILES",
                        rows: profile_rows,
                    },
                    Section {
                        title: "SERVER",
                        rows: server_rows,
                    },
                    Section {
                        title: "APPEARANCE",
                        rows: vec![
                            Row::dropdown("Theme", self.palette.clone(), "theme"),
                            Row::dropdown("Icons", cfg.ui_icons.clone(), "icons"),
                        ],
                    },
                ];
                if advanced {
                    sections.push(Section {
                        title: "SESSION",
                        rows: vec![
                            Row::action(
                                "tmux session",
                                cfg.tmux_session.clone(),
                                "set_tmux_session",
                            ),
                            Row::action("Ping host", cfg.ping_host.clone(), "set_ping_host"),
                            Row::action("Ping port", cfg.ping_port.to_string(), "set_ping_port"),
                            Row::dropdown("Console mode", cfg.console_mode.clone(), "set_mode"),
                        ],
                    });
                    sections.push(Section {
                        title: "BACKUPS",
                        rows: vec![
                            Row::action("Backup folder", cfg.backup_dir.clone(), "set_backup_dir"),
                            Row::dropdown("Backups to keep", cfg.backup_keep.to_string(), "keep"),
                        ],
                    });
                }
                drop(cfg);
                sections.push(Section {
                    title: "ACTIONS",
                    rows: vec![Row::action("reset", "reset all settings…", "reset")],
                });
                if let Some(section) = sections.iter_mut().find(|s| s.title == "ACTIONS") {
                    // One situational row: check -> checking -> update/retry.
                    let update_row = if self.update_checking {
                        Row::action("check", "checking for updates…", "update_check")
                    } else if let Some(info) = &self.update {
                        Row::action(
                            "update",
                            format!("update to v{}", info.version),
                            "update_apply",
                        )
                    } else if self.update_error.is_some() {
                        Row::action("check", "check for updates  (retry)", "update_check")
                    } else if update::is_dev_build() {
                        Row::action("check", "check for updates  (dev build)", "update_check")
                    } else {
                        Row::action(
                            "check",
                            format!("check for updates  (v{})", update::current_version()),
                            "update_check",
                        )
                    };
                    section.rows.insert(0, update_row);
                    if let Some((version, _)) = &self.saved_notes {
                        section.rows.insert(
                            1,
                            Row::action(
                                "notes",
                                format!("update notes  v{}", version),
                                "update_notes",
                            ),
                        );
                    }
                }
                // While editing a field, show the live edit buffer in its row.
                if let InputTarget::Field(field) = &self.input {
                    for section in &mut sections {
                        for row in &mut section.rows {
                            let matches_field = row
                                .action
                                .as_deref()
                                .and_then(|a| a.strip_prefix("set_"))
                                .map(|k| k == field)
                                .unwrap_or(false);
                            if matches_field {
                                row.value = cursor_text(&self.edit_buffer, self.input_cursor);
                            }
                        }
                    }
                }
                sections
            }
            View::Setup => {
                let guide: Vec<Row> = SETUP_TEXT
                    .lines()
                    .map(|l| Row::plain("", fit(l.trim(), 100)))
                    .collect();
                let mut out = vec![Section {
                    title: "GUIDE",
                    rows: guide,
                }];
                out.push(Section {
                    title: "ACTIONS",
                    rows: vec![
                        Row::action("autodetect", "detect server folder", "autodetect"),
                        Row::action("test", "test connection", "test"),
                        Row::action("settings", "open settings", "settings_view"),
                    ],
                });
                out
            }
        }
    }

    // ---------- interactions ----------

    fn spawn_work<F>(&mut self, work: F)
    where
        F: FnOnce(&Config) -> Result<String, String> + Send + 'static,
    {
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = {
                let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
                work(&guard)
            };
            let msg = match result {
                Ok(m) => m,
                Err(e) => format!("error: {}", e),
            };
            let _ = tx.send(Msg::Notify(msg));
        });
        self.notify("working…");
    }

    fn apply_prop(&mut self, key: &str, value: String) {
        let key = key.to_string();
        let result = { core::set_property(&self.cfg(), &key, &value) };
        match result {
            Ok(_) => {
                let updated = core::read_properties(&self.cfg()).into_iter().collect();
                self.props = updated;
                self.notify(format!("{}  {}", key, value));
            }
            Err(e) => self.notify(format!("error: {}", e)),
        }
        self.dirty = true;
    }

    fn activate(&mut self) {
        if self.row_count == 0 {
            return;
        }
        let sections = self.sections();
        let row = sections
            .iter()
            .flat_map(|s| s.rows.iter())
            .nth(self.list_selected)
            .cloned();
        let Some(row) = row else { return };
        match row.action.as_deref() {
            Some("prop_row") => {
                // Use the row's own key: rows are grouped, so the flat row index
                // does NOT match the index into the properties list.
                let key = row.payload.clone().unwrap_or_default();
                let value = self
                    .props
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                let options = prop_options(&key, &value);
                if options.is_empty() {
                    self.edit_buffer = value;
                    self.input = InputTarget::Field(format!("prop:{}", key));
                } else {
                    let index = options.iter().position(|o| o == &value).unwrap_or(0);
                    self.dropdown_key = Some(key);
                    self.open_dropdown(options, index, DropKind::Prop);
                }
            }
            Some("theme") => {
                let mut options: Vec<String> = themes::names()
                    .into_iter()
                    .filter(|n| *n != "textual-ansi")
                    .map(|n| n.to_string())
                    .collect();
                options.sort();
                let current = self.palette.clone();
                self.open_dropdown(
                    options.clone(),
                    options.iter().position(|o| o == &current).unwrap_or(0),
                    DropKind::Theme,
                );
            }
            Some("icons") => {
                let options: Vec<String> = icons::STYLES.iter().map(|s| s.to_string()).collect();
                let current = self.cfg().ui_icons.clone();
                self.open_dropdown(
                    options.clone(),
                    options.iter().position(|o| o == &current).unwrap_or(0),
                    DropKind::Icons,
                );
            }
            Some("keep") => {
                let opts: Vec<String> = ["1", "3", "5", "10", "20", "50"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                let current = self.cfg().backup_keep.to_string();
                self.open_dropdown(
                    opts.clone(),
                    opts.iter().position(|o| o == &current).unwrap_or(0),
                    DropKind::Keep,
                );
            }
            Some("log_level") => {
                let opts: Vec<String> = ["ALL", "INFO", "WARN", "ERROR"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                self.open_dropdown(opts, self.log_level, DropKind::LogLevel);
            }
            Some("log_search") => {
                self.input = InputTarget::Search;
                self.edit_buffer = self.log_pattern.clone();
            }
            Some("log_follow") => {
                self.log_follow = !self.log_follow;
                if self.log_follow {
                    self.list_scroll = 0;
                }
                self.notify(format!(
                    "follow {}",
                    if self.log_follow { "on" } else { "paused" }
                ));
            }
            Some("console_input") => {
                self.input = InputTarget::Console;
                self.input_cursor = None;
                self.dirty = true;
            }
            Some("server_icon") => self.open_icon_preview(),
            Some("url_copy") => {
                if let Some(url) = row.payload.clone() {
                    self.copy_url(url);
                }
            }
            Some("backup_select") => {
                self.dirty = true;
            }
            Some("restore") => {
                if let Some(name) = row.payload.clone() {
                    self.request_restore(name);
                } else {
                    self.action("restore");
                }
            }
            Some("settings_view") => self.goto(View::Settings),
            Some("install_software") => {
                let options: Vec<String> =
                    install::SOFTWARE.iter().map(|s| s.to_string()).collect();
                let current = self.install_software.name();
                self.open_dropdown(
                    options.clone(),
                    options.iter().position(|o| o == current).unwrap_or(0),
                    DropKind::Software,
                );
            }
            Some("install_version") => {
                self.edit_buffer = self.install_version.clone();
                self.input_cursor = None;
                self.input = InputTarget::Field("install:version".into());
            }
            Some("install_target") => {
                self.edit_buffer = self.install_target.clone();
                self.input_cursor = None;
                self.input = InputTarget::Field("install:target".into());
            }
            Some("import_target") => {
                self.edit_buffer = self.import_target.clone();
                self.input_cursor = None;
                self.input = InputTarget::Field("import:target".into());
            }
            Some("advanced_toggle") => self.toggle_advanced(),
            Some("doctor_rerun") => {
                let checks = compute_doctor(&self.cfg());
                self.doctor = checks;
            }
            Some("set_jar") => {
                let options: Vec<String> = [
                    "auto",
                    "server.jar",
                    "fabric-server-launch.jar",
                    "paper.jar",
                    "purpur.jar",
                    "spigot.jar",
                ]
                .iter()
                .map(|s| s.to_string())
                .collect();
                let current = self.cfg().jar.clone();
                self.dropdown_key = Some("jar".into());
                self.open_dropdown(
                    options.clone(),
                    options.iter().position(|o| o == &current).unwrap_or(0),
                    DropKind::Setting("jar".into()),
                );
            }
            Some("set_mode") => {
                let options: Vec<String> = ["auto", "tmux", "rcon"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                let current = self.cfg().console_mode.clone();
                self.dropdown_key = Some("console_mode".into());
                self.open_dropdown(
                    options.clone(),
                    options.iter().position(|o| o == &current).unwrap_or(0),
                    DropKind::Setting("console_mode".into()),
                );
            }
            Some("set_server_dir") => self.choose_server_folder(),
            Some("set_java") => self.choose_java_binary(),
            Some("set_backup_dir") => self.choose_backup_folder(),
            Some(id) if id.starts_with("set_") => {
                let key = id.trim_start_matches("set_").to_string();
                let current = field_value(&self.cfg(), &key);
                self.edit_buffer = current;
                self.input = InputTarget::Field(key);
            }
            Some(id) => self.action(id),
            None => {}
        }
        self.dirty = true;
    }

    fn open_dropdown(&mut self, options: Vec<String>, index: usize, kind: DropKind) {
        self.dropdown = Some(options);
        self.dropdown_index = index;
        self.dropdown_kind = kind;
        self.dropdown_anchor = self
            .row_rects
            .iter()
            .find(|(i, _)| *i == self.list_selected)
            .map(|(_, r)| *r);
        self.dirty = true;
    }

    fn move_dropdown(&mut self, delta: i8) {
        if let Some(options) = &self.dropdown {
            self.dropdown_index = if delta < 0 {
                self.dropdown_index.saturating_sub(1)
            } else {
                (self.dropdown_index + 1).min(options.len().saturating_sub(1))
            };
            self.dirty = true;
        }
    }

    fn choose_dropdown(&mut self) {
        let Some(choice) = self
            .dropdown
            .as_ref()
            .and_then(|o| o.get(self.dropdown_index))
            .cloned()
        else {
            return;
        };
        let kind = self.dropdown_kind.clone();
        let prop_key = if kind == DropKind::Prop {
            self.dropdown_key.take().unwrap_or_default()
        } else {
            String::new()
        };
        self.dropdown = None;
        self.dropdown_kind = DropKind::None;
        match kind {
            DropKind::Prop => {
                if choice == "Custom…" {
                    self.edit_buffer = self
                        .props
                        .iter()
                        .find(|(k, _)| *k == prop_key)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default();
                    self.input = InputTarget::Field(format!("prop:{}", prop_key));
                } else {
                    self.apply_prop(&prop_key, choice);
                }
            }
            DropKind::Theme => self.set_theme(choice),
            DropKind::Icons => {
                {
                    let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
                    cfg.ui_icons = choice.clone();
                    let _ = cfg.save();
                }
                self.notify(format!("icons  {}", choice));
            }
            DropKind::Keep => {
                if let Ok(n) = choice.parse::<usize>() {
                    {
                        let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
                        cfg.backup_keep = n;
                        let _ = cfg.save();
                    }
                    self.notify(format!("keep  {}", n));
                }
            }
            DropKind::LogLevel => {
                self.log_level = ["ALL", "INFO", "WARN", "ERROR"]
                    .iter()
                    .position(|l| *l == choice)
                    .unwrap_or(0);
            }
            DropKind::Setting(key) => {
                let key = key.clone();
                {
                    let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
                    cfg.set(&key, choice.clone());
                    let _ = cfg.save();
                }
                self.notify(format!("{}  {}", key, choice));
            }
            DropKind::Software => {
                if let Some(software) = Software::parse(&choice) {
                    self.install_software = software;
                }
                self.refresh_install_plan();
                self.notify(format!("software  {}", self.install_software.name()));
            }
            DropKind::ScheduleInterval(kind) => {
                if let Some((enabled, minutes)) = schedule::parse_interval(&choice) {
                    let now = schedule::now_secs();
                    self.update_schedule(|s| {
                        let task = s.task_mut(kind);
                        task.enabled = enabled;
                        task.warned = false;
                        if enabled {
                            if minutes > 0 {
                                task.every_minutes = minutes;
                            }
                            task.next_run = now + task.every_minutes.max(1) * 60;
                        } else {
                            task.next_run = 0;
                        }
                    });
                    self.notify(format!(
                        "{}  {}",
                        kind.label().to_lowercase(),
                        schedule::format_interval(minutes, enabled)
                    ));
                }
            }
            DropKind::ScheduleWarn => {
                if let Some(seconds) = parse_warn_option(&choice) {
                    self.update_schedule(|s| {
                        s.restarts.warn_seconds = seconds;
                        s.restarts.warned = false;
                    });
                    self.notify(format!(
                        "restart warning  {}",
                        schedule::warn_label(seconds)
                    ));
                }
            }
            DropKind::SchedulePolicy => {
                if let Some((policy, minutes)) = parse_policy_option(&choice) {
                    self.update_schedule(|s| {
                        s.policy = policy;
                        if policy == OnlinePolicy::Defer {
                            s.defer_minutes = minutes;
                        }
                    });
                    self.notify(format!(
                        "online policy  {}",
                        schedule::policy_label(policy, minutes)
                    ));
                }
            }
            DropKind::None => {}
        }
        self.dirty = true;
    }

    fn request_restore(&mut self, name: String) {
        if !core::find_server_processes(&self.cfg()).is_empty() {
            self.notify("stop the server first");
            return;
        }
        self.confirm = Some((
            format!("Restore '{}'? The current world is moved aside.", name),
            format!("restore:{}", name),
        ));
        self.dirty = true;
    }

    fn action(&mut self, id: &str) {
        match id {
            "start" => {
                self.starting_since = Some(Instant::now());
                self.spawn_work(core::start_server);
            }
            "stop" => {
                self.starting_since = None;
                let cfg = self.cfg.clone();
                let tx = self.tx.clone();
                thread::spawn(move || {
                    let result = {
                        let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
                        core::stop_server(&guard, false)
                    };
                    match result {
                        Ok(m) => {
                            let _ = tx.send(Msg::Notify(m));
                        }
                        Err(e) if e.contains("did not stop") => {
                            let _ = tx.send(Msg::StopTimeout);
                        }
                        Err(e) => {
                            let _ = tx.send(Msg::Notify(format!("error: {}", e)));
                        }
                    }
                });
                self.notify("stopping…");
            }
            "restart" => {
                self.starting_since = Some(Instant::now());
                self.spawn_work(|cfg| {
                    let _ = core::stop_server(cfg, false);
                    core::start_server(cfg)?;
                    let (ok, detail) = core::wait_ready(cfg, 90);
                    if ok {
                        Ok("server ready".into())
                    } else {
                        Ok(detail)
                    }
                });
            }
            "backup_new" => self.spawn_work(|cfg| backups::create_backup(cfg, "", false)),
            "update_check" => self.check_updates(true),
            "update_apply" => self.request_update(),
            "update_notes" => self.open_saved_notes(),
            "profile_new" => self.new_profile(),
            "profile_delete" => self.request_delete_profile(),
            "mod_toggle" => self.toggle_selected_mod(),
            "mod_delete" => self.request_delete_mod(),
            "mod_search" => {
                self.input = InputTarget::ModSearch;
                self.edit_buffer = self.mod_search.clone();
                self.dirty = true;
            }
            "mod_rescan" => {
                self.refresh_mods();
                self.notify("mods rescanned");
            }
            "console" => self.goto(View::Console),
            "setup_view" => self.goto(View::Setup),
            "scan" => self.refresh_agents(),
            "crash_analyze" => {
                let findings = crash::analyze(&self.cfg());
                self.crash_findings = findings;
                self.notify(format!(
                    "crash analysis  {} finding(s)",
                    self.crash_findings.len()
                ));
            }
            "crash_export" => {
                let findings = crash::analyze(&self.cfg());
                self.crash_findings = findings;
                let result = crash::export_report(&self.cfg());
                match result {
                    Ok((path, count)) => self.notify(format!(
                        "diagnostic report saved ({} finding(s)) · {}",
                        count,
                        path.display()
                    )),
                    Err(e) => self.notify(format!("error: {}", e)),
                }
            }
            "world_scan" => {
                let report = world::inspect(&self.cfg());
                self.world_report = Some(report);
                self.notify("world scanned");
            }
            "chunky_start" => self.spawn_work(|cfg| core::send_console(cfg, "chunky start")),
            "chunky_cancel" => self.spawn_work(|cfg| core::send_console(cfg, "chunky cancel")),
            "install_pick_target" => self.choose_install_target(),
            "install_refresh" => {
                self.refresh_install_plan();
                self.notify("install preview refreshed");
            }
            "install_run" => {
                if let Some(plan) = self.install_plan.clone() {
                    if plan.can_install {
                        self.confirm = Some((
                            format!(
                                "Download and install {} {} into {}?",
                                plan.software.name(),
                                plan.mc_version,
                                plan.target
                            ),
                            "install_confirm".into(),
                        ));
                        self.dirty = true;
                    } else {
                        self.notify("fix the warnings before installing");
                    }
                } else {
                    self.notify("enter a version and install folder first");
                }
            }
            "install_cleanup" => {
                if self.install_target.trim().is_empty() {
                    self.notify("choose an install folder first");
                } else {
                    let result = install::cleanup_partial(&self.install_target);
                    match result {
                        Ok(msg) => {
                            self.refresh_install_plan();
                            self.notify(msg);
                        }
                        Err(e) => self.notify(format!("error: {}", e)),
                    }
                }
            }
            "import_pick_folder" => self.choose_import_source(false),
            "import_pick_zip" => self.choose_import_source(true),
            "import_pick_target" => self.choose_import_target(),
            "import_refresh" => {
                self.refresh_import_plan();
                self.notify("import preview refreshed");
            }
            "import_run" => {
                if let Some(plan) = self.import_plan.clone() {
                    if plan.can_import {
                        self.confirm = Some((
                            format!(
                                "Import {} files from {} into {}? The source is not modified.",
                                plan.total_files, plan.source, plan.target
                            ),
                            "import_confirm".into(),
                        ));
                        self.dirty = true;
                    } else {
                        self.notify("fix the blocking issues before importing");
                    }
                } else {
                    self.notify("choose a source and destination first");
                }
            }
            "srv_update_check" => self.start_srv_update_check(),
            "srv_update_test" => self.start_srv_update_test(),
            "srv_update_apply" => {
                if let Some(plan) = self.srv_update_plan.clone() {
                    if plan.has_changes() {
                        if !core::find_server_processes(&self.cfg()).is_empty() {
                            self.notify("stop the server first");
                        } else {
                            self.confirm = Some((
                                format!(
                                    "Apply {} update change(s)? A backup is created first and the update is tested on a copy.",
                                    plan.changes.len()
                                ),
                                "srv_update_apply_confirm".into(),
                            ));
                            self.dirty = true;
                        }
                    } else {
                        self.notify("no updates available to apply");
                    }
                } else {
                    self.notify("check for updates first");
                }
            }
            "sched_warn" => {
                let options = schedule_warn_options();
                let current = schedule::warn_label(self.schedule.restarts.warn_seconds);
                let index = options.iter().position(|o| o == &current).unwrap_or(0);
                self.open_dropdown(options, index, DropKind::ScheduleWarn);
            }
            "sched_policy" => {
                let options = schedule_policy_options();
                let current =
                    schedule::policy_label(self.schedule.policy, self.schedule.defer_minutes);
                let index = options.iter().position(|o| o == &current).unwrap_or(0);
                self.open_dropdown(options, index, DropKind::SchedulePolicy);
            }
            "sched_pause" => {
                self.update_schedule(|s| s.pause_all());
                self.notify("scheduled maintenance paused");
            }
            "sched_resume" => {
                self.update_schedule(|s| s.resume_all());
                self.notify("scheduled maintenance resumed");
            }
            "sched_reload" => {
                let cfg = self.cfg().clone();
                self.schedule = schedule::load(&cfg);
                self.notify("schedule reloaded");
            }
            "autodetect" => {
                let detected = Config::default().server_dir;
                let (props, doctor) = {
                    let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
                    cfg.set("server_dir", detected.clone());
                    let _ = cfg.save();
                    let props = core::read_properties(&cfg).into_iter().collect();
                    let doctor = compute_doctor(&cfg);
                    (props, doctor)
                };
                self.props = props;
                self.doctor = doctor;
                self.notify(format!("server  {}", detected));
            }
            "test" => {
                let cfg = self.cfg.clone();
                let tx = self.tx.clone();
                thread::spawn(move || {
                    let ping = {
                        let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
                        core::slp_ping(&guard.ping_host, guard.ping_port, 1500)
                    };
                    let msg = if ping.ok {
                        format!("ping ok · {}/{} players", ping.online, ping.max)
                    } else {
                        ping.error
                    };
                    let _ = tx.send(Msg::Notify(msg));
                });
                self.notify("testing connection…");
            }
            "advanced_toggle" => self.toggle_advanced(),
            "save" => {
                let result = { self.cfg().save() };
                self.notify(match result {
                    Ok(_) => "settings saved".into(),
                    Err(e) => e.to_string(),
                });
            }
            "reset" => {
                self.confirm = Some((
                    "Reset all settings to detected defaults? Unsaved server and backup paths will be lost."
                        .into(),
                    "reset".into(),
                ));
            }
            "restore" => {
                let action_count = self.sections().first().map(|s| s.rows.len()).unwrap_or(0);
                let name = if self.list_selected >= action_count {
                    self.snapshot
                        .backups
                        .get(self.list_selected - action_count)
                        .map(|b| b.name.clone())
                } else {
                    self.selected_backup
                        .clone()
                        .filter(|n| self.snapshot.backups.iter().any(|b| &b.name == n))
                };
                if let Some(name) = name {
                    self.request_restore(name);
                } else {
                    self.notify("select a backup row first");
                }
            }
            "prune" => {
                let keep = self.cfg().backup_keep;
                self.confirm = Some((
                    format!("Delete all but the newest {} backups?", keep),
                    "prune".into(),
                ));
            }
            "mod_unmark" => {
                self.mod_marks.clear();
                self.dirty = true;
            }
            _ if id.starts_with("sched_interval:") => {
                if let Some(kind) = schedule::Kind::parse(id.trim_start_matches("sched_interval:"))
                {
                    let options = schedule_interval_options();
                    let current = schedule::format_interval(
                        self.schedule.task(kind).every_minutes,
                        self.schedule.task(kind).enabled,
                    );
                    let index = options.iter().position(|o| o == &current).unwrap_or(0);
                    self.open_dropdown(options, index, DropKind::ScheduleInterval(kind));
                }
            }
            _ if id.starts_with("sched_run:") => {
                if let Some(kind) = schedule::Kind::parse(id.trim_start_matches("sched_run:")) {
                    self.spawn_schedule_task(kind);
                }
            }
            _ if id.starts_with("srv_update_rollback:") => {
                let name = id.trim_start_matches("srv_update_rollback:").to_string();
                if !core::find_server_processes(&self.cfg()).is_empty() {
                    self.notify("stop the server first");
                } else {
                    self.confirm = Some((
                        format!("Roll back server files from update backup '{}'?", name),
                        format!("srv_update_rollback:{}", name),
                    ));
                    self.dirty = true;
                }
            }
            _ if id.starts_with("mod_select:") => {
                let file = id.trim_start_matches("mod_select:").to_string();
                self.mod_anchor = self.mod_scan.mods.iter().position(|m| m.file == file);
                self.selected_mod_file = Some(file);
            }
            _ if id.starts_with("profile:") => {
                self.switch_profile(id.trim_start_matches("profile:"))
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn open_icon_preview(&mut self) {
        let path = self.cfg().sp(&["server-icon.png"]);
        self.icon_preview = Some(load_icon_preview(&path));
        self.icon_preview_rects.clear();
        self.dropdown = None;
        self.dropdown_kind = DropKind::None;
        self.dirty = true;
    }

    fn close_icon_preview(&mut self) {
        self.icon_preview = None;
        self.icon_preview_rects.clear();
        self.dirty = true;
    }

    /// Open a native file picker and copy the chosen PNG to server-icon.png.
    fn choose_icon_file(&mut self) {
        let start = self.cfg().sp(&[]);
        let filter = FileFilter {
            name: "PNG image",
            extensions: &["png"],
        };
        match dialog::pick_file("Choose server icon", &start, Some(&filter)) {
            Ok(Some(source)) => {
                let dest = self.cfg().sp(&["server-icon.png"]);
                match copy_server_icon(&source, &dest) {
                    Ok((w, h)) => {
                        self.icon_preview = Some(load_icon_preview(&dest));
                        if (w, h) == (64, 64) {
                            self.notify("server icon updated");
                        } else {
                            self.notify(format!("icon is {}×{} (Minecraft needs 64×64)", w, h));
                        }
                    }
                    Err(e) => self.notify(format!("error: {}", e)),
                }
            }
            Ok(None) => {}
            Err(e) => self.notify(format!("error: {}", e)),
        }
        self.dirty = true;
    }

    /// Pick the server folder, then refresh everything derived from it.
    fn choose_server_folder(&mut self) {
        let start = self.cfg().sp(&[]);
        match dialog::pick_folder("Choose server folder", &start) {
            Ok(Some(path)) => {
                let value = path.to_string_lossy().into_owned();
                let (stored, props, doctor) = {
                    let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
                    cfg.set("server_dir", value);
                    let _ = cfg.save();
                    (
                        cfg.server_dir.clone(),
                        core::read_properties(&cfg).into_iter().collect(),
                        compute_doctor(&cfg),
                    )
                };
                self.props = props;
                self.doctor = doctor;
                self.notify(format!("server folder  {}", stored));
            }
            Ok(None) => {}
            Err(e) => self.notify(format!("error: {}", e)),
        }
        self.dirty = true;
    }

    fn choose_backup_folder(&mut self) {
        let start = self.cfg().sp(&[]);
        match dialog::pick_folder("Choose backup folder", &start) {
            Ok(Some(path)) => {
                let value = path.to_string_lossy().into_owned();
                let stored = {
                    let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
                    cfg.set("backup_dir", value);
                    let _ = cfg.save();
                    cfg.backup_dir.clone()
                };
                self.notify(format!("backup folder  {}", stored));
            }
            Ok(None) => {}
            Err(e) => self.notify(format!("error: {}", e)),
        }
        self.dirty = true;
    }

    fn choose_java_binary(&mut self) {
        let start = self.cfg().sp(&[]);
        let filter = if cfg!(windows) {
            Some(FileFilter {
                name: "Java executable",
                extensions: &["exe"],
            })
        } else {
            None
        };
        match dialog::pick_file("Choose Java executable", &start, filter.as_ref()) {
            Ok(Some(path)) => {
                let value = path.to_string_lossy().into_owned();
                let stored = {
                    let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
                    cfg.set("java", value);
                    let _ = cfg.save();
                    cfg.java.clone()
                };
                self.notify(format!("java  {}", stored));
            }
            Ok(None) => {}
            Err(e) => self.notify(format!("error: {}", e)),
        }
        self.dirty = true;
    }

    fn refresh_agents(&mut self) {
        self.notify("scanning agents…");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
            let found = agents::detect_agents(&guard);
            let urls = agents::public_urls(&guard);
            let count = found.len();
            let url_count = urls.len();
            let _ = tx.send(Msg::Agents(Arc::new(found), Arc::new(urls)));
            let _ = tx.send(Msg::Notify(format!(
                "agents  {} detected · {} urls",
                count, url_count
            )));
        });
    }

    fn confirm_action(&mut self, yes: bool) {
        let Some((_, action)) = self.confirm.take() else {
            self.dirty = true;
            return;
        };
        if !yes {
            self.dirty = true;
            return;
        }
        if action == "reset" {
            let theme = self.palette.clone();
            let icons = self.cfg().ui_icons.clone();
            let cfg = Config {
                ui_theme: theme,
                ui_icons: icons,
                ..Default::default()
            };
            let _ = cfg.save();
            let (props, doctor) = {
                let mut guard = self.cfg.write().unwrap_or_else(|e| e.into_inner());
                *guard = cfg;
                let props = core::read_properties(&guard).into_iter().collect();
                let doctor = compute_doctor(&guard);
                (props, doctor)
            };
            self.props = props;
            self.doctor = doctor;
            self.notify("settings reset");
        } else if action == "install_confirm" {
            self.start_install();
        } else if action == "import_confirm" {
            self.start_import();
        } else if action == "srv_update_apply_confirm" {
            self.start_srv_update_apply();
        } else if let Some(name) = action.strip_prefix("srv_update_rollback:") {
            self.start_srv_update_rollback(name.to_string());
        } else if action == "mod_delete_marked" {
            let files: Vec<String> = self.marked_mods().iter().map(|m| m.file.clone()).collect();
            let mut errors = Vec::new();
            for file in &files {
                if let Err(e) = mods::delete(&self.cfg(), file) {
                    errors.push(e);
                }
            }
            self.mod_marks.clear();
            self.selected_mod_file = None;
            self.refresh_mods();
            self.notify(if errors.is_empty() {
                format!("deleted {} mod(s)", files.len())
            } else {
                format!("error: {}", errors.join("; "))
            });
        } else if let Some(file) = action.strip_prefix("mod_delete:") {
            let result = mods::delete(&self.cfg(), file);
            match result {
                Ok(()) => {
                    if self.selected_mod_file.as_deref() == Some(file) {
                        self.selected_mod_file = None;
                    }
                    self.refresh_mods();
                    self.notify(format!("deleted {}", file));
                }
                Err(e) => self.notify(format!("error: {}", e)),
            }
        } else if let Some(name) = action.strip_prefix("profile_delete:") {
            let removed = {
                let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
                cfg.remove_profile(name)
            };
            if removed {
                self.after_profile_switch();
                let _ = self.cfg().save();
                self.notify(format!("deleted profile {}", name));
            }
        } else if action == "force_stop" {
            self.spawn_work(|cfg| core::stop_server(cfg, true));
        } else if action == "prune" {
            let keep = self.cfg().backup_keep;
            let cfg = self.cfg.clone();
            let tx = self.tx.clone();
            thread::spawn(move || {
                let r =
                    backups::prune_backups(&cfg.read().unwrap_or_else(|e| e.into_inner()), keep);
                let _ = tx.send(Msg::Notify(r.unwrap_or_else(|e| format!("error: {}", e))));
            });
        } else if let Some(name) = action.strip_prefix("restore:") {
            if !core::find_server_processes(&self.cfg()).is_empty() {
                self.notify("stop the server first");
                self.dirty = true;
                return;
            }
            let name = name.to_string();
            let cfg = self.cfg.clone();
            let tx = self.tx.clone();
            thread::spawn(move || {
                let r =
                    backups::restore_backup(&cfg.read().unwrap_or_else(|e| e.into_inner()), &name);
                let _ = tx.send(Msg::Notify(r.unwrap_or_else(|e| format!("error: {}", e))));
            });
        }
        self.dirty = true;
    }

    fn commit_field(&mut self, field: String, value: String) {
        if let Some(rest) = field.strip_prefix("install:") {
            match rest {
                "version" => self.install_version = value.clone(),
                "target" => self.install_target = value.clone(),
                _ => {}
            }
            self.refresh_install_plan();
            self.notify(format!("install {}  {}", rest, fit(value, 40)));
        } else if let Some(rest) = field.strip_prefix("import:") {
            if rest == "target" {
                self.import_target = value.clone();
            }
            self.refresh_import_plan();
            self.notify(format!("destination  {}", fit(value, 40)));
        } else if let Some(key) = field.strip_prefix("prop:") {
            let result = { core::set_property(&self.cfg(), key, &value) };
            match result {
                Ok(_) => {
                    let updated = core::read_properties(&self.cfg()).into_iter().collect();
                    self.props = updated;
                    self.notify(format!("{}  {}", key, value));
                }
                Err(e) => self.notify(format!("error: {}", e)),
            }
        } else {
            let key = field.strip_prefix("set_").unwrap_or(&field).to_string();
            let (stored, refreshed) = {
                let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
                cfg.set(&key, value.clone());
                let _ = cfg.save();
                if key == "server_dir" {
                    let props = core::read_properties(&cfg).into_iter().collect();
                    let doctor = compute_doctor(&cfg);
                    (field_value(&cfg, &key), Some((props, doctor)))
                } else {
                    (field_value(&cfg, &key), None)
                }
            };
            if let Some((props, doctor)) = refreshed {
                self.props = props;
                self.doctor = doctor;
            }
            let stored = if stored.is_empty() { value } else { stored };
            self.notify(format!("{}  {}", key, fit(stored, 40)));
        }
        self.input = InputTarget::None;
        self.edit_buffer.clear();
        self.dirty = true;
    }

    fn send_console(&mut self) {
        let command = self.console_input.clone();
        if command.trim().is_empty() {
            return;
        }
        let cmd = if command.starts_with('/') {
            command.clone()
        } else {
            format!("/{}", command)
        };
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let echo = cmd.clone();
        thread::spawn(move || {
            let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
            let r = core::send_console(&guard, &echo);
            let _ = tx.send(Msg::Notify(r.unwrap_or_else(|e| e)));
        });
        self.console_lines.push_back(format!("> {}", cmd));
        self.console_input.clear();
        self.input_cursor = None;
        // Keep the prompt focused so several commands can be sent in a row.
        self.input = InputTarget::Console;
        self.list_scroll = 0;
        self.dirty = true;
    }

    // ---------- events ----------

    #[cfg(test)]
    fn click_at(&mut self, pos: Position) {
        self.click_at_with(pos, KeyModifiers::NONE);
    }

    fn click_at_with(&mut self, pos: Position, modifiers: KeyModifiers) {
        if !self.confirm_rects.is_empty() {
            if let Some((which, _)) = closest(&self.confirm_rects, pos) {
                let yes = *which == "yes";
                self.confirm_action(yes);
            }
            return;
        }
        if self.update_notes.is_some() {
            if let Some((which, _)) = closest(&self.update_notes_rects, pos) {
                match *which {
                    "update" => self.start_update(),
                    _ => self.close_notes(),
                }
            }
            return;
        }
        // The pinned search chip sits outside the row list.
        if self.view == View::Mods
            && let Some(rect) = self.mod_search_rect
            && rect.contains(pos)
        {
            self.action("mod_search");
            return;
        }
        if self.icon_preview.is_some() {
            if let Some((which, _)) = closest(&self.icon_preview_rects, pos) {
                match *which {
                    "open" => self.choose_icon_file(),
                    _ => self.close_icon_preview(),
                }
            } else {
                self.close_icon_preview();
            }
            return;
        }
        if self.dropdown.is_some() {
            if let Some((value, _)) = closest(&self.dropdown_option_rects, pos) {
                let value = value.clone();
                self.choose_dropdown_value(value);
            } else {
                // Clicking anywhere outside the popup closes it.
                self.dropdown = None;
                self.dropdown_kind = DropKind::None;
                self.dirty = true;
            }
            return;
        }
        if let Some((view, _)) = closest(&self.nav_rects, pos) {
            let v = *view;
            self.goto(v);
            return;
        }
        if supports_advanced(self.view)
            && self
                .advanced_rect
                .is_some_and(|r| pos.y == r.y && pos.x >= r.x && pos.x < r.x + r.width)
        {
            self.action("advanced_toggle");
            return;
        }
        if let Some((index, _)) = closest(&self.row_rects, pos) {
            let index = *index;
            // Ctrl/Shift+click marks mods for bulk enable/disable instead of
            // activating the row.
            if self.view == View::Mods
                && index < self.mod_scan.mods.len()
                && (modifiers.contains(KeyModifiers::SHIFT)
                    || modifiers.contains(KeyModifiers::CONTROL))
            {
                self.mark_mod(index, modifiers.contains(KeyModifiers::SHIFT));
                return;
            }
            // Any click on a row selects and activates it (dropdown rows open
            // their value menu, action rows run, plain rows do nothing).
            self.follow_selection = true;
            self.list_selected = index;
            self.activate();
            return;
        }
        if self.view == View::Console {
            self.input = InputTarget::Console;
            self.input_cursor = None;
            self.dirty = true;
        }
    }

    fn choose_dropdown_value(&mut self, value: String) {
        if let Some(options) = &self.dropdown
            && let Some(index) = options.iter().position(|o| o == &value)
        {
            self.dropdown_index = index;
        }
        self.choose_dropdown();
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') | KeyCode::Char('q') => {
                    self.running = false;
                    return;
                }
                KeyCode::Char('t') => {
                    self.cycle_theme();
                    return;
                }
                KeyCode::Char('s') => {
                    self.action("save");
                    return;
                }
                _ => {}
            }
        }
        if self.confirm.is_some() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Enter => self.confirm_action(true),
                KeyCode::Char('n') | KeyCode::Esc => self.confirm_action(false),
                _ => {}
            }
            return;
        }
        if self.update_notes.is_some() {
            let can_update = self.update_notes.as_ref().is_some_and(|m| m.can_update);
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.close_notes(),
                KeyCode::Char('u') if can_update => self.start_update(),
                KeyCode::Enter if can_update => self.start_update(),
                KeyCode::Up | KeyCode::Char('k') => self.scroll_notes(-1),
                KeyCode::Down | KeyCode::Char('j') => self.scroll_notes(1),
                KeyCode::PageUp => self.scroll_notes(-10),
                KeyCode::PageDown => self.scroll_notes(10),
                KeyCode::Home => self.scroll_notes(-(self.notes_max as isize)),
                KeyCode::End => self.scroll_notes(self.notes_max as isize),
                _ => {}
            }
            return;
        }
        if self.icon_preview.is_some() {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.close_icon_preview(),
                KeyCode::Char('o') | KeyCode::Enter => self.choose_icon_file(),
                _ => {}
            }
            return;
        }
        if self.input != InputTarget::None {
            match key.code {
                KeyCode::Esc => {
                    self.input = InputTarget::None;
                    self.edit_buffer.clear();
                    self.input_cursor = None;
                    self.dirty = true;
                }
                KeyCode::Enter => {
                    let target = self.input.clone();
                    self.input_cursor = None;
                    match target {
                        InputTarget::Console => self.send_console(),
                        InputTarget::Search => {
                            self.log_pattern = self.edit_buffer.clone();
                            self.input = InputTarget::None;
                            self.dirty = true;
                        }
                        InputTarget::ModSearch => {
                            self.mod_search = self.edit_buffer.clone();
                            self.input = InputTarget::None;
                            self.edit_buffer.clear();
                            self.dirty = true;
                        }
                        InputTarget::Field(field) => {
                            let value = self.edit_buffer.clone();
                            self.commit_field(field, value);
                        }
                        InputTarget::None => {}
                    }
                }
                KeyCode::Tab if self.input == InputTarget::Console => self.complete_command(),
                KeyCode::End if self.input == InputTarget::Console => {
                    self.list_scroll = 0;
                    self.edit_input(&key);
                    self.dirty = true;
                }
                _ => {
                    if self.edit_input(&key) {
                        if self.input == InputTarget::ModSearch {
                            self.mod_search = self.edit_buffer.clone();
                            self.mod_filter
                                .update(&self.mod_search, &self.mod_scan.mods);
                        }
                        self.dirty = true;
                    }
                }
            }
            return;
        }
        if self.dropdown.is_some() {
            match key.code {
                KeyCode::Up => self.move_dropdown(-1),
                KeyCode::Down => self.move_dropdown(1),
                KeyCode::Enter => self.choose_dropdown(),
                KeyCode::Esc => {
                    self.dropdown = None;
                    self.dropdown_kind = DropKind::None;
                    self.dirty = true;
                }
                _ => {}
            }
            return;
        }
        // Esc drops the mod marks before anything else in the Mods view.
        if key.code == KeyCode::Esc && self.view == View::Mods && !self.mod_marks.is_empty() {
            self.mod_marks.clear();
            self.dirty = true;
            return;
        }
        match key.code {
            KeyCode::Char('1') => self.goto(View::Dash),
            KeyCode::Char('2') => self.goto(View::Console),
            KeyCode::Char('3') => self.goto(View::Players),
            KeyCode::Char('4') => self.goto(View::Agents),
            KeyCode::Char('5') => self.goto(View::Logs),
            KeyCode::Char('6') => self.goto(View::Backups),
            KeyCode::Char('7') => self.goto(View::Mods),
            KeyCode::Char('8') => self.goto(View::Props),
            KeyCode::Char('9') => self.goto(View::Doctor),
            KeyCode::Char('0') => self.goto(View::Settings),
            KeyCode::Char('s') => self.goto(View::Setup),
            KeyCode::Char('i') => self.goto(View::Install),
            KeyCode::Char('m') => self.goto(View::Import),
            KeyCode::Char('u') => self.goto(View::Updates),
            KeyCode::Char('t') => self.goto(View::Maintenance),
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-8),
            KeyCode::PageDown => self.move_selection(8),
            KeyCode::Home => {
                self.follow_selection = true;
                self.list_selected = 0;
                self.dirty = true;
            }
            KeyCode::End => {
                self.follow_selection = true;
                self.list_selected = self.row_count.saturating_sub(1);
                self.dirty = true;
            }
            KeyCode::Enter => self.activate(),
            KeyCode::Char('a') if supports_advanced(self.view) => self.action("advanced_toggle"),
            KeyCode::Char('a') if self.view == View::Setup => self.action("autodetect"),
            KeyCode::Tab if self.view == View::Console => self.complete_command(),
            KeyCode::Char('r') if self.view == View::Backups => self.action("backup_new"),
            KeyCode::Char('c') if self.view == View::Backups => self.action("backup_new"),
            KeyCode::Char('r') if self.view == View::Agents => self.action("scan"),
            KeyCode::Char('r') if self.view == View::Doctor => self.action("doctor_rerun"),
            KeyCode::Char('r') if self.view == View::Crash => self.action("crash_analyze"),
            KeyCode::Char('r') if self.view == View::World => self.action("world_scan"),
            KeyCode::Char('r') if self.view == View::Install => self.action("install_refresh"),
            KeyCode::Char('r') if self.view == View::Import => self.action("import_refresh"),
            KeyCode::Char('r') if self.view == View::Updates => self.action("srv_update_check"),
            KeyCode::Char('r') if self.view == View::Maintenance => self.action("sched_reload"),
            KeyCode::Char('r') if self.view == View::Mods => self.action("mod_rescan"),
            KeyCode::Char('e') if self.view == View::Mods => self.action("mod_toggle"),
            KeyCode::Char('d') if self.view == View::Mods => self.action("mod_delete"),
            KeyCode::Char(' ') if self.view == View::Mods => {
                self.mark_mod(self.list_selected, false)
            }
            KeyCode::Char('/') if self.view == View::Mods => self.action("mod_search"),
            KeyCode::Char('c') if self.view != View::Backups => self.goto(View::Crash),
            KeyCode::Char('w') => self.goto(View::World),
            _ => {}
        }
    }

    fn move_selection(&mut self, delta: i8) {
        if self.row_count == 0 {
            return;
        }
        self.follow_selection = true;
        self.list_selected = if delta < 0 {
            self.list_selected.saturating_sub(1)
        } else {
            (self.list_selected + 1).min(self.row_count - 1)
        };
        self.dirty = true;
    }

    /// Free-scroll the current view (wheel/touchpad). The selection stays
    /// where it is; the next keyboard move resumes following it.
    fn scroll_by(&mut self, delta: i32) {
        if self.view == View::Console || self.view == View::Logs {
            // Output scroll is an offset up from the bottom.
            if delta < 0 {
                self.list_scroll = self
                    .list_scroll
                    .saturating_add(delta.unsigned_abs() as usize);
                if self.view == View::Logs && self.list_scroll > 0 {
                    // Scrolling up through logs pauses live follow.
                    self.log_follow = false;
                }
            } else {
                let was = self.list_scroll;
                self.list_scroll = self.list_scroll.saturating_sub(delta as usize);
                if self.view == View::Logs && was > 0 && self.list_scroll == 0 {
                    self.log_follow = true;
                }
            }
            self.dirty = true;
            return;
        }
        self.follow_selection = false;
        if delta < 0 {
            self.list_scroll = self
                .list_scroll
                .saturating_sub(delta.unsigned_abs() as usize);
        } else {
            self.list_scroll = self.list_scroll.saturating_add(delta as usize);
        }
        self.dirty = true;
    }

    // ---------- server installer / world import ----------

    fn refresh_install_plan(&mut self) {
        let cfg = self.cfg().clone();
        self.install_plan = Some(install::plan(
            &cfg,
            self.install_software,
            &self.install_version,
            &self.install_target,
        ));
    }

    /// Human-readable source type, available before a full scan runs.
    fn import_source_kind(&self) -> &'static str {
        let source = self.import_source.trim().to_ascii_lowercase();
        if source.is_empty() {
            "not selected"
        } else if source.ends_with(".zip") {
            "ZIP archive"
        } else {
            "server folder"
        }
    }

    fn refresh_import_plan(&mut self) {
        if self.import_source.trim().is_empty() {
            self.import_plan = None;
            self.import_error = None;
            return;
        }
        let cfg = self.cfg().clone();
        match import::plan(&cfg, &self.import_source, &self.import_target) {
            Ok(plan) => {
                self.import_plan = Some(plan);
                self.import_error = None;
            }
            Err(e) => {
                self.import_plan = None;
                self.import_error = Some(e);
            }
        }
    }

    fn choose_install_target(&mut self) {
        let start = if self.install_target.trim().is_empty() {
            dirs::home_dir().unwrap_or_default()
        } else {
            let p = crate::config::expand_home(self.install_target.trim());
            if p.is_dir() {
                p
            } else {
                p.parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
            }
        };
        match dialog::pick_folder("Choose install folder", &start) {
            Ok(Some(path)) => {
                self.install_target = path.to_string_lossy().into_owned();
                self.refresh_install_plan();
                self.notify(format!("install folder  {}", self.install_target));
            }
            Ok(None) => {}
            Err(e) => self.notify(format!("error: {}", e)),
        }
        self.dirty = true;
    }

    fn choose_import_source(&mut self, archive: bool) {
        let start = if self.import_source.trim().is_empty() {
            dirs::home_dir().unwrap_or_default()
        } else {
            let p = crate::config::expand_home(self.import_source.trim());
            if p.is_dir() {
                p
            } else {
                p.parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
            }
        };
        let picked = if archive {
            let filter = FileFilter {
                name: "ZIP archive",
                extensions: &["zip"],
            };
            dialog::pick_file("Choose server ZIP archive", &start, Some(&filter))
        } else {
            dialog::pick_folder("Choose server folder to import", &start)
        };
        match picked {
            Ok(Some(path)) => {
                self.import_source = path.to_string_lossy().into_owned();
                self.refresh_import_plan();
                self.notify(format!("import source  {}", self.import_source));
            }
            Ok(None) => {}
            Err(e) => self.notify(format!("error: {}", e)),
        }
        self.dirty = true;
    }

    fn choose_import_target(&mut self) {
        let start = if self.import_target.trim().is_empty() {
            dirs::home_dir().unwrap_or_default()
        } else {
            let p = crate::config::expand_home(self.import_target.trim());
            if p.is_dir() {
                p
            } else {
                p.parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
            }
        };
        match dialog::pick_folder("Choose import destination", &start) {
            Ok(Some(path)) => {
                self.import_target = path.to_string_lossy().into_owned();
                self.refresh_import_plan();
                self.notify(format!("destination  {}", self.import_target));
            }
            Ok(None) => {}
            Err(e) => self.notify(format!("error: {}", e)),
        }
        self.dirty = true;
    }

    fn start_install(&mut self) {
        let Some(plan) = self.install_plan.clone() else {
            self.notify("enter a version and install folder first");
            return;
        };
        if !plan.can_install {
            self.notify("fix the warnings before installing");
            return;
        }
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let software = plan.software;
        let version = plan.mc_version.clone();
        let target = plan.target.clone();
        let toast = format!("installing {} {}…", software.name(), version);
        thread::spawn(move || {
            let installed = {
                let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
                install::execute(&guard, software, &version, &target)
            };
            let result = installed.and_then(|msg| {
                let mut guard = cfg.write().unwrap_or_else(|e| e.into_inner());
                let base = format!("{}-{}", software.name().to_ascii_lowercase(), version);
                let profile = guard.add_profile_for(&base, &target);
                guard.save().map_err(|e| format!("save profile: {}", e))?;
                Ok(format!("{} - profile {} selected", msg, profile))
            });
            let _ = tx.send(Msg::ProfileReady(result));
        });
        self.notify(toast);
    }

    fn start_import(&mut self) {
        if self.import_busy {
            self.notify("an import is already running");
            return;
        }
        let Some(plan) = self.import_plan.clone() else {
            self.notify("choose a source and destination first");
            return;
        };
        if !plan.can_import {
            self.notify("fix the blocking issues before importing");
            return;
        }
        self.import_busy = true;
        self.import_status.clear();
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let source = plan.source.clone();
        let target = plan.target.clone();
        let base = Path::new(&source)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "imported".into());
        thread::spawn(move || {
            let copied = {
                let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
                import::execute(&guard, &source, &target)
            };
            let result = copied.and_then(|msg| {
                let mut guard = cfg.write().unwrap_or_else(|e| e.into_inner());
                let profile = guard.add_profile_for(&base, &target);
                guard.save().map_err(|e| format!("save profile: {}", e))?;
                Ok(format!("{} - profile {} selected", msg, profile))
            });
            let _ = tx.send(Msg::ProfileReady(result));
        });
        self.notify("importing… copying files in background");
    }

    // ---------- server updates / scheduled maintenance ----------

    fn refresh_srv_update_backups(&mut self) {
        let cfg = self.cfg().clone();
        self.srv_update_backups = server_update::list_update_backups(&cfg);
    }

    fn start_srv_update_check(&mut self) {
        if self.srv_update_checking {
            return;
        }
        self.srv_update_checking = true;
        self.srv_update_status.clear();
        let cfg = self.cfg().clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let plan = server_update::check(&cfg);
            let _ = tx.send(Msg::SrvUpdatePlan(Box::new(plan)));
        });
        self.notify("checking server and mod updates…");
    }

    fn start_srv_update_test(&mut self) {
        let Some(plan) = self.srv_update_plan.clone() else {
            self.notify("check for updates first");
            return;
        };
        if !plan.has_changes() {
            self.notify("no updates available to test");
            return;
        }
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = {
                let g = cfg.read().unwrap_or_else(|e| e.into_inner());
                server_update::test_on_copy(&g, &plan)
            };
            let _ = tx.send(Msg::SrvUpdateDone(r));
        });
        self.notify("testing update on a copy…");
    }

    fn start_srv_update_apply(&mut self) {
        let Some(plan) = self.srv_update_plan.clone() else {
            self.notify("check for updates first");
            return;
        };
        if !plan.has_changes() {
            self.notify("no updates available to apply");
            return;
        }
        if !core::find_server_processes(&self.cfg()).is_empty() {
            self.notify("stop the server first");
            return;
        }
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = {
                let g = cfg.read().unwrap_or_else(|e| e.into_inner());
                server_update::apply(&g, &plan)
            };
            let _ = tx.send(Msg::SrvUpdateDone(r));
        });
        self.notify("backing up and applying update…");
    }

    fn start_srv_update_rollback(&mut self, name: String) {
        if !core::find_server_processes(&self.cfg()).is_empty() {
            self.notify("stop the server first");
            return;
        }
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = {
                let g = cfg.read().unwrap_or_else(|e| e.into_inner());
                server_update::rollback(&g, &name)
            };
            let _ = tx.send(Msg::SrvUpdateDone(r));
        });
        self.notify("rolling back update…");
    }

    fn update_schedule(&mut self, change: impl FnOnce(&mut schedule::ServerSchedule)) {
        let cfg = self.cfg().clone();
        schedule::update_active(&cfg, &mut self.schedule, change);
    }

    fn spawn_schedule_task(&mut self, kind: schedule::Kind) {
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = {
                let g = cfg.read().unwrap_or_else(|e| e.into_inner());
                schedule::run_now(&g, kind)
            };
            let updated = {
                let g = cfg.read().unwrap_or_else(|e| e.into_inner());
                schedule::load(&g)
            };
            let msg = match result {
                Ok(m) => m,
                Err(e) => format!("error: {}", e),
            };
            let _ = tx.send(Msg::Schedule(Box::new(updated), Some(msg)));
        });
        self.notify(format!("running scheduled {}…", kind.id()));
    }

    // ---------- server profiles ----------

    /// Re-read everything that depends on the server folder after a switch.
    fn after_profile_switch(&mut self) {
        let (props, doctor, backup_list) = {
            let cfg = self.cfg();
            (
                core::read_properties(&cfg).into_iter().collect(),
                compute_doctor(&cfg),
                backups::list_backups(&cfg),
            )
        };
        self.props = props;
        self.doctor = doctor;
        self.snapshot.backups = Arc::new(backup_list);
        self.snapshot.procs.clear();
        self.snapshot.ping = Ping::default();
        self.snapshot.events.clear();
        self.snapshot.mod_count = 0;
        self.console_lines.clear();
        self.log_lines.clear();
        self.crash_findings.clear();
        self.world_report = None;
        self.srv_update_plan = None;
        self.srv_update_checking = false;
        self.srv_update_status.clear();
        self.srv_update_backups.clear();
        let cfg = self.cfg().clone();
        self.schedule = schedule::load(&cfg);
        self.list_selected = 0;
        self.list_scroll = 0;
        self.starting_since = None;
        self.refresh_mods();
        self.dirty = true;
    }

    /// Re-read mods/ (jar metadata) and the modpack manifest.
    fn refresh_mods(&mut self) {
        let (scan, pack) = {
            let cfg = self.cfg();
            (mods::scan(&cfg), mods::modpack(&cfg))
        };
        self.mod_scan = scan;
        self.modpack = pack;
        self.mod_marks
            .retain(|f| self.mod_scan.mods.iter().any(|m| &m.file == f));
        self.mod_filter = mods::ModFilter::default();
        self.mod_filter
            .update(&self.mod_search, &self.mod_scan.mods);
    }

    /// Mods marked for bulk actions, in list order.
    fn marked_mods(&self) -> Vec<mods::ModInfo> {
        self.mod_scan
            .mods
            .iter()
            .filter(|m| self.mod_marks.contains(&m.file))
            .cloned()
            .collect()
    }

    /// Ctrl+click toggles a mark; Shift+click marks the range from the anchor.
    fn mark_mod(&mut self, row: usize, range: bool) {
        // Rows are filtered: map them back onto the full mod list.
        let visible: Vec<usize> = self.mod_filter.indices().to_vec();
        let Some(&index) = visible.get(row) else {
            return;
        };
        let file = self.mod_scan.mods[index].file.clone();
        if range {
            if let Some(anchor) = self.mod_anchor {
                let (lo, hi) = if anchor <= row {
                    (anchor, row)
                } else {
                    (row, anchor)
                };
                for &i in &visible[lo..=hi] {
                    self.mod_marks.insert(self.mod_scan.mods[i].file.clone());
                }
            } else {
                self.mod_marks.insert(file);
            }
        } else if self.mod_marks.contains(&file) {
            self.mod_marks.remove(&file);
        } else {
            self.mod_marks.insert(file);
        }
        self.mod_anchor = Some(row);
        self.list_selected = row;
        self.selected_mod_file = self.mod_scan.mods.get(index).map(|m| m.file.clone());
        self.follow_selection = true;
        self.dirty = true;
    }

    /// Mod the ACTIONS chips operate on: the row under the cursor when it is
    /// a mod, otherwise the last mod the user selected.
    fn selected_mod(&self) -> Option<mods::ModInfo> {
        if self.view != View::Mods {
            return None;
        }
        self.mod_filter
            .indices()
            .get(self.list_selected)
            .and_then(|&i| self.mod_scan.mods.get(i))
            .cloned()
            .or_else(|| {
                self.selected_mod_file
                    .as_ref()
                    .and_then(|f| self.mod_scan.mods.iter().find(|m| &m.file == f).cloned())
            })
    }

    fn toggle_selected_mod(&mut self) {
        // Marked mods win over the cursor; each one flips individually.
        let targets = {
            let marked = self.marked_mods();
            if marked.is_empty() {
                self.selected_mod().into_iter().collect()
            } else {
                marked
            }
        };
        if targets.is_empty() {
            self.notify("select a mod first");
            return;
        }
        let mut errors = Vec::new();
        let mut renamed = Vec::new();
        for m in &targets {
            match mods::set_enabled(&self.cfg(), &m.file, !m.enabled) {
                Ok(new_name) => renamed.push(new_name),
                Err(e) => errors.push(e),
            }
        }
        self.mod_marks.clear();
        self.refresh_mods();
        if let Some(first) = renamed.first() {
            self.selected_mod_file = Some(first.clone());
            if let Some(row) = self
                .mod_filter
                .indices()
                .iter()
                .position(|&i| &self.mod_scan.mods[i].file == first)
            {
                self.list_selected = row;
            }
        }
        let verb = if targets.iter().all(|m| m.enabled) {
            "disabled"
        } else if targets.iter().all(|m| !m.enabled) {
            "enabled"
        } else {
            "toggled"
        };
        self.notify(if errors.is_empty() {
            format!("{} {} mod(s)", verb, targets.len())
        } else {
            format!("error: {}", errors.join("; "))
        });
    }

    fn request_delete_mod(&mut self) {
        let marked = self.marked_mods();
        if marked.len() > 1 {
            self.confirm = Some((
                format!("Delete {} marked mods?", marked.len()),
                "mod_delete_marked".into(),
            ));
        } else if let Some(m) = self.selected_mod() {
            self.confirm = Some((
                format!("Delete {} ({})?", m.name, m.version),
                format!("mod_delete:{}", m.file),
            ));
        } else {
            self.notify("select a mod first");
            return;
        }
        self.dirty = true;
    }

    fn switch_profile(&mut self, name: &str) {
        let switched = {
            let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
            cfg.switch_profile(name)
        };
        if switched {
            self.after_profile_switch();
            let _ = self.cfg().save();
            self.notify(format!("profile  {}", name));
        } else {
            self.notify(format!("no profile {}", name));
        }
    }

    fn new_profile(&mut self) {
        let base = {
            let cfg = self.cfg();
            Path::new(&cfg.server_dir)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "server".into())
        };
        let name = {
            let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
            let name = cfg.add_profile(&base);
            let _ = cfg.save();
            name
        };
        self.after_profile_switch();
        self.notify(format!("profile {} added - set its server folder", name));
    }

    fn request_delete_profile(&mut self) {
        let name = self.cfg().profile_name();
        if self.cfg().profiles.len() < 2 {
            self.notify("cannot delete the only profile");
            return;
        }
        self.confirm = Some((
            format!("Delete profile {}? Its settings are removed.", name),
            format!("profile_delete:{}", name),
        ));
        self.dirty = true;
    }

    /// Ask GitHub for the latest release in the background.
    fn check_updates(&mut self, manual: bool) {
        if self.update_checking {
            return;
        }
        if !manual && update::recently_checked() {
            return;
        }
        self.update_checking = true;
        self.update_error = None;
        self.update_manual = manual;
        if manual {
            self.notify("checking for updates…");
        }
        let tx = self.tx.clone();
        thread::spawn(move || {
            let msg = match update::check_for_updates() {
                Ok(info) => {
                    update::mark_checked();
                    Msg::UpdateAvailable(info)
                }
                Err(e) => Msg::UpdateCheckFailed(e),
            };
            let _ = tx.send(msg);
        });
        self.dirty = true;
    }

    /// Ask before replacing the binary.
    fn request_update(&mut self) {
        if let Some(info) = self.update.clone() {
            let can_update = !update::is_dev_build();
            if !can_update {
                self.notify("dev build - installing updates is disabled");
            }
            self.open_notes(info.version, info.notes, can_update);
        }
    }

    fn open_notes(&mut self, version: String, notes: String, can_update: bool) {
        self.update_notes = Some(NotesModal {
            version,
            notes: clean_notes(&notes),
            scroll: 0,
            can_update,
        });
        self.notes_max = 0;
        self.dirty = true;
    }

    /// Reopen the notes kept after an unread close, from Settings.
    fn open_saved_notes(&mut self) {
        if let Some((version, notes)) = self.saved_notes.clone() {
            let can_update = self.update.as_ref().is_some_and(|i| i.version == version);
            self.open_notes(version, notes, can_update);
        }
    }

    fn scroll_notes(&mut self, delta: isize) {
        let max = self.notes_max;
        if let Some(m) = &mut self.update_notes {
            m.scroll = m.scroll.saturating_add_signed(delta).min(max);
        }
        self.dirty = true;
    }

    fn close_notes(&mut self) {
        if let Some(m) = self.update_notes.take() {
            // Notes closed before the end stay reachable from Settings.
            if m.can_update && m.scroll < self.notes_max {
                update::save_notes(&m.version, &m.notes);
                self.saved_notes = Some((m.version, m.notes));
            }
        }
        self.notes_max = 0;
        self.dirty = true;
    }

    /// Install the pending update, keeping config and settings untouched.
    fn start_update(&mut self) {
        let Some(info) = self.update.clone() else {
            self.close_notes();
            return;
        };
        self.update_notes = None;
        self.notes_max = 0;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = update::apply_update(&info).map(|_| info.version.clone());
            let _ = tx.send(Msg::UpdateDone(result));
        });
        self.notify("downloading update…");
    }

    fn complete_command(&mut self) {
        // Nothing to complete while the cursor sits after whitespace.
        if self.console_input.ends_with(char::is_whitespace) {
            return;
        }
        let token = self
            .console_input
            .split_whitespace()
            .last()
            .unwrap_or("")
            .trim_start_matches('/');
        if token.is_empty() {
            return;
        }
        let Some(first) = self.commands.iter().find(|c| c.starts_with(token)).cloned() else {
            return;
        };
        // Keep the leading slash and any earlier arguments; the separator
        // between arguments must be preserved too ("give pl" -> "give player").
        let (base, slash) = match self.console_input.rsplit_once(char::is_whitespace) {
            Some((prefix, _)) => (format!("{} ", prefix.trim_end()), false),
            None => (
                String::new(),
                self.console_input.trim_start().starts_with('/'),
            ),
        };
        self.console_input = format!("{}{}{}", base, if slash { "/" } else { "" }, first);
        self.input_cursor = None;
        self.dirty = true;
    }

    /// Readline-style editing shared by every text input (console, search,
    /// settings fields). Returns false for keys it does not handle.
    fn edit_input(&mut self, key: &KeyEvent) -> bool {
        let console = self.input == InputTarget::Console;
        let mut text = if console {
            std::mem::take(&mut self.console_input)
        } else {
            std::mem::take(&mut self.edit_buffer)
        };
        let mut cursor = self.input_cursor.unwrap_or(text.len()).min(text.len());
        // AltGr arrives as Ctrl+Alt: keep it as text so € and friends work.
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL) && !alt;
        let handled = match key.code {
            KeyCode::Backspace if ctrl || alt => {
                let start = word_start(&text, cursor);
                text.replace_range(start..cursor, "");
                cursor = start;
                true
            }
            KeyCode::Backspace => {
                if let Some(prev) = prev_boundary(&text, cursor) {
                    text.remove(prev);
                    cursor = prev;
                }
                true
            }
            KeyCode::Delete if ctrl || alt => {
                let end = word_end(&text, cursor);
                text.replace_range(cursor..end, "");
                true
            }
            KeyCode::Delete => {
                if cursor < text.len() {
                    text.remove(cursor);
                }
                true
            }
            KeyCode::Left if ctrl || alt => {
                cursor = word_start(&text, cursor);
                true
            }
            KeyCode::Left => {
                if let Some(prev) = prev_boundary(&text, cursor) {
                    cursor = prev;
                }
                true
            }
            KeyCode::Right if ctrl || alt => {
                cursor = word_end(&text, cursor);
                true
            }
            KeyCode::Right => {
                if let Some(next) = next_boundary(&text, cursor) {
                    cursor = next;
                }
                true
            }
            KeyCode::Home => {
                cursor = 0;
                true
            }
            KeyCode::End => {
                cursor = text.len();
                true
            }
            KeyCode::Char('a') if ctrl => {
                cursor = 0;
                true
            }
            KeyCode::Char('e') if ctrl => {
                cursor = text.len();
                true
            }
            KeyCode::Char('b') if ctrl => {
                if let Some(prev) = prev_boundary(&text, cursor) {
                    cursor = prev;
                }
                true
            }
            KeyCode::Char('f') if ctrl => {
                if let Some(next) = next_boundary(&text, cursor) {
                    cursor = next;
                }
                true
            }
            KeyCode::Char('d') if ctrl => {
                if cursor < text.len() {
                    text.remove(cursor);
                }
                true
            }
            KeyCode::Char('d') if alt => {
                let end = word_end(&text, cursor);
                text.replace_range(cursor..end, "");
                true
            }
            KeyCode::Char('u') if ctrl => {
                text.drain(..cursor);
                cursor = 0;
                true
            }
            KeyCode::Char('k') if ctrl => {
                text.truncate(cursor);
                true
            }
            // Many terminals send Ctrl+Backspace as Ctrl+W or Ctrl+H.
            KeyCode::Char('w') | KeyCode::Char('h') if ctrl => {
                let start = word_start(&text, cursor);
                text.replace_range(start..cursor, "");
                cursor = start;
                true
            }
            KeyCode::Char(c) if !ctrl || alt => {
                text.insert(cursor, c);
                cursor += c.len_utf8();
                true
            }
            _ => false,
        };
        if handled {
            self.input_cursor = Some(cursor);
        }
        if console {
            self.console_input = text;
        } else {
            self.edit_buffer = text;
        }
        handled
    }

    /// Extend the player history from a snapshot (newest first), skipping
    /// the events the previous snapshot already delivered.
    fn remember_events(&mut self, events: &[PlayerEvent]) {
        if events.is_empty() {
            return;
        }
        let recent: Vec<(String, String, String)> = self
            .player_history
            .iter()
            .rev()
            .take(events.len())
            .map(|e| (e.time.clone(), e.player.clone(), e.action.clone()))
            .collect();
        for e in events.iter().rev() {
            if recent
                .iter()
                .any(|(t, p, a)| *t == e.time && *p == e.player && *a == e.action)
            {
                continue;
            }
            self.player_history.push_back(e.clone());
        }
        while self.player_history.len() > 200 {
            self.player_history.pop_front();
        }
    }

    /// CPU / memory / TPS rows with sparklines for the dashboard.
    fn monitoring_rows(&self) -> Vec<Row> {
        let samples: Vec<&monitoring::Sample> = self.perf_history.iter().collect();
        // The process can use several cores at once; show machine-wide
        // percent and keep the raw figure as "cores" next to it.
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1) as f32;
        let cpu: Vec<f32> = samples.iter().map(|s| s.cpu / cores).collect();
        let mem: Vec<f32> = samples.iter().map(|s| s.rss_kb as f32 / 1024.0).collect();
        let tps: Vec<f32> = samples.iter().filter_map(|s| s.tps).collect();
        let last = samples.last();
        let raw_cpu = last.map(|s| s.cpu).unwrap_or(0.0);
        let mut rows = vec![
            Row::plain(
                "cpu",
                format!(
                    "{:>3.0}%{}  {}",
                    raw_cpu / cores,
                    if raw_cpu >= 100.0 {
                        format!(" ({:.1} cores)", raw_cpu / 100.0)
                    } else {
                        String::new()
                    },
                    monitoring::sparkline(&cpu, 24, 100.0)
                ),
            ),
            Row::plain(
                "memory",
                format!(
                    "{}  {}",
                    backups::human_size(last.map(|s| s.rss_kb).unwrap_or(0) * 1024),
                    monitoring::sparkline(&mem, 28, 0.0)
                ),
            ),
        ];
        // Servers without a /tps command simply have no TPS row.
        if let Some(t) = last.and_then(|s| s.tps) {
            rows.push(Row::plain(
                "tps",
                format!("{:>5.1}  {}", t, monitoring::sparkline(&tps, 28, 20.0)),
            ));
        }
        rows
    }

    fn apply_log_lines(&mut self, lines: Vec<String>) {
        if lines.is_empty() {
            return;
        }
        self.console_lines.extend(lines.iter().cloned());
        // Only anchor the Logs viewport; on other views `list_scroll`
        // belongs to a different list and must not drift.
        if self.view == View::Logs && !self.log_follow {
            let level = ["ALL", "INFO", "WARN", "ERROR"][self.log_level];
            let pat = self.log_pattern.to_lowercase();
            let added = lines.iter().filter(|l| log_matches(l, level, &pat)).count();
            self.list_scroll = self.list_scroll.saturating_add(added);
        }
        self.log_lines.extend(lines);
        if self.console_lines.len() > 300 {
            let n = self.console_lines.len() - 300;
            self.console_lines.drain(..n);
        }
        if self.log_lines.len() > 300 {
            let n = self.log_lines.len() - 300;
            self.log_lines.drain(..n);
        }
        self.dirty = true;
    }

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Snapshot(s) => {
                    if !s.procs.is_empty()
                        || self
                            .starting_since
                            .is_some_and(|t| t.elapsed() >= Duration::from_secs(20))
                    {
                        self.starting_since = None;
                    }
                    self.snapshot.backups = s.backups;
                    self.snapshot.procs = s.procs;
                    self.snapshot.ping = s.ping;
                    self.remember_events(&s.events);
                    self.snapshot.events = s.events;
                    self.snapshot.mod_count = s.mod_count;
                    self.dirty = true;
                }
                Msg::Agents(found, urls) => {
                    self.snapshot.agents = found;
                    self.snapshot.urls = urls;
                    self.dirty = true;
                }
                Msg::Sample(sample) => {
                    self.perf_history.push_back(sample);
                    while self.perf_history.len() > 150 {
                        self.perf_history.pop_front();
                    }
                    self.dirty = true;
                }
                Msg::LogLines(lines) => self.apply_log_lines(lines),
                Msg::StopTimeout => {
                    self.confirm = Some((
                        "Server did not stop in time. Force kill it?".into(),
                        "force_stop".into(),
                    ));
                    self.dirty = true;
                }
                Msg::UpdateAvailable(info) => {
                    self.update_checking = false;
                    if let Some(info) = &info {
                        self.notify(format!("update available  v{}", info.version));
                    } else if self.update_manual {
                        self.notify("mcctl is up to date");
                    }
                    self.update = info;
                    self.dirty = true;
                }
                Msg::UpdateCheckFailed(e) => {
                    self.update_checking = false;
                    let low = e.to_lowercase();
                    let offline = [
                        "resolve",
                        "connect",
                        "network",
                        "timeout",
                        "timed out",
                        "offline",
                    ]
                    .iter()
                    .any(|k| low.contains(k));
                    if self.update_manual {
                        self.notify(if offline {
                            "no connection - can't check for updates".to_string()
                        } else {
                            format!("update check failed: {}", e)
                        });
                    }
                    self.update_error = Some(e);
                    self.dirty = true;
                }
                Msg::UpdateDone(result) => {
                    match result {
                        Ok(version) => {
                            self.update = None;
                            self.update_notes = None;
                            self.notes_max = 0;
                            self.saved_notes = None;
                            update::clear_notes();
                            // Keep settings: they live outside the binary, and
                            // are flushed before the update replaces it.
                            let _ = self.cfg().save();
                            // Restarted by the run loop; the new process shows
                            // the "updated" toast.
                            self.restart = Some(version);
                        }
                        Err(e) => self.notify(format!("error: {}", e)),
                    }
                    self.dirty = true;
                }
                Msg::ProfileReady(result) => {
                    if self.import_busy {
                        self.import_busy = false;
                        self.import_status = match &result {
                            Ok(msg) => msg.clone(),
                            Err(e) => format!("error: {}", e),
                        };
                    }
                    match result {
                        Ok(msg) => {
                            self.after_profile_switch();
                            self.notify(msg);
                        }
                        Err(e) => self.notify(format!("error: {}", e)),
                    }
                    if self.view == View::Install {
                        self.refresh_install_plan();
                    }
                    if self.view == View::Import {
                        self.refresh_import_plan();
                    }
                    self.dirty = true;
                }
                Msg::SrvUpdatePlan(plan) => {
                    self.srv_update_checking = false;
                    let summary = if plan.errors.is_empty() {
                        if plan.has_changes() {
                            format!(
                                "update check  {} change(s): {} software, {} mod(s)",
                                plan.changes.len(),
                                plan.software_changes(),
                                plan.mod_changes()
                            )
                        } else if plan.server.status.is_empty() {
                            "update check complete".to_string()
                        } else {
                            format!("update check  {}", plan.server.status)
                        }
                    } else {
                        format!("update check finished with {} issue(s)", plan.errors.len())
                    };
                    self.srv_update_plan = Some(*plan);
                    self.srv_update_status = summary.clone();
                    self.refresh_srv_update_backups();
                    if self.view == View::Updates {
                        self.refresh_mods();
                    }
                    self.notify(summary);
                    self.dirty = true;
                }
                Msg::SrvUpdateDone(result) => {
                    match result {
                        Ok(msg) => {
                            let applied =
                                msg.starts_with("updated") || msg.starts_with("rolled back");
                            self.srv_update_status = msg.clone();
                            if applied {
                                self.srv_update_plan = None;
                            }
                            self.refresh_srv_update_backups();
                            self.notify(msg);
                        }
                        Err(e) => {
                            self.srv_update_status = format!("error: {}", e);
                            self.notify(format!("error: {}", e));
                        }
                    }
                    self.dirty = true;
                }
                Msg::Schedule(schedule, message) => {
                    self.schedule = *schedule;
                    if let Some(msg) = message {
                        self.notify(msg);
                    }
                    self.dirty = true;
                }
                Msg::Notify(text) => {
                    if text.starts_with("error:") {
                        self.starting_since = None;
                    }
                    self.notify(text);
                }
            }
        }
    }

    /// `wait` is how long to block for the first event (zero = poll only).
    /// Blocking here while idle replaces the old 30 ms sleep-and-poll loop.
    pub fn handle_events(&mut self, wait: Duration) -> Result<(), std::io::Error> {
        let mut timeout = wait;
        while event::poll(timeout)? {
            timeout = Duration::ZERO;
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
                Event::Mouse(mouse) => {
                    let pos = Position {
                        x: mouse.column,
                        y: mouse.row,
                    };
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => {
                            self.click_at_with(pos, mouse.modifiers)
                        }
                        MouseEventKind::Moved => {
                            let hovered = closest(&self.nav_rects, pos).map(|_| "nav".to_string());
                            if hovered != self.hover {
                                self.hover = hovered;
                                self.dirty = true;
                            }
                        }
                        MouseEventKind::ScrollUp => {
                            if self.dropdown.is_some() {
                                self.move_dropdown(-1);
                            } else if self.update_notes.is_some() {
                                self.scroll_notes(-1);
                            } else if self.confirm.is_none() && self.icon_preview.is_none() {
                                self.scroll_by(-1);
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            if self.dropdown.is_some() {
                                self.move_dropdown(1);
                            } else if self.update_notes.is_some() {
                                self.scroll_notes(1);
                            } else if self.confirm.is_none() && self.icon_preview.is_none() {
                                self.scroll_by(1);
                            }
                        }
                        _ => {}
                    }
                }
                Event::Resize(_, _) => self.dirty = true,
                _ => {}
            }
        }
        Ok(())
    }
}

fn field_value(cfg: &Config, field: &str) -> String {
    match field {
        "server_dir" => cfg.server_dir.clone(),
        "java" => cfg.java.clone(),
        "jvm_args" => cfg.jvm_args.clone(),
        "jar" => cfg.jar.clone(),
        "tmux_session" => cfg.tmux_session.clone(),
        "console_mode" => cfg.console_mode.clone(),
        "ping_host" => cfg.ping_host.clone(),
        "ping_port" => cfg.ping_port.to_string(),
        "backup_dir" => cfg.backup_dir.clone(),
        "backup_keep" => cfg.backup_keep.to_string(),
        "ui_theme" => cfg.ui_theme.clone(),
        "ui_icons" => cfg.ui_icons.clone(),
        _ => String::new(),
    }
}

fn schedule_interval_options() -> Vec<String> {
    [
        "off",
        "every 15 min",
        "every 30 min",
        "every 1 h",
        "every 6 h",
        "every 12 h",
        "every day",
        "every 3 days",
        "every 7 days",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn schedule_warn_options() -> Vec<String> {
    [
        "no warning",
        "1 min before",
        "2 min before",
        "5 min before",
        "10 min before",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn parse_warn_option(label: &str) -> Option<u64> {
    match label.trim() {
        "no warning" => Some(0),
        other => {
            let number: u64 = other.split_whitespace().next()?.parse().ok()?;
            Some(number * 60)
        }
    }
}

fn schedule_policy_options() -> Vec<String> {
    [
        "defer 5 min",
        "defer 10 min",
        "defer 30 min",
        "skip",
        "run anyway",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn parse_policy_option(label: &str) -> Option<(OnlinePolicy, u64)> {
    match label.trim() {
        "skip" => Some((OnlinePolicy::Skip, 0)),
        "run anyway" => Some((OnlinePolicy::Run, 0)),
        other => {
            let minutes: u64 = other
                .strip_prefix("defer ")?
                .trim_end_matches(" min")
                .parse()
                .ok()?;
            Some((OnlinePolicy::Defer, minutes.max(1)))
        }
    }
}

fn compute_doctor(cfg: &Config) -> Vec<(String, bool, String)> {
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
    let java = std::process::Command::new(&cfg.java)
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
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
        ("Config".into(), Config::path().is_file(), "saved".into()),
    ]
}

fn worker_loop(cfg: Arc<RwLock<Config>>, tx: Sender<Msg>) {
    let (mut log_path, mut log_pos) = {
        let g = cfg.read().unwrap_or_else(|e| e.into_inner());
        let path = core::latest_log(&g);
        let pos = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        (path, pos)
    };
    // Trigger both on the first pass; `Instant - Duration` can panic when the
    // monotonic clock is younger than the interval (early boot).
    let five_secs_ago = || {
        Instant::now()
            .checked_sub(Duration::from_secs(5))
            .unwrap_or_else(Instant::now)
    };
    let mut last_agents = five_secs_ago();
    let mut last_backups = five_secs_ago();
    let mut last_procs = five_secs_ago();
    let mut last_ping = five_secs_ago();
    let mut last_mods = five_secs_ago();
    let mut agents: Arc<Vec<Agent>> = Arc::new(Vec::new());
    let mut urls: Arc<Vec<String>> = Arc::new(Vec::new());
    let mut backups: Arc<Vec<BackupInfo>> = Arc::new(Vec::new());
    let mut procs = Vec::new();
    let mut ping = Ping::default();
    let mut mod_count = 0usize;
    let mut cpu_state: Option<(u64, Instant)> = None;
    let mut cpu_pid: Option<u32> = None;
    let mut tps: Option<f32> = None;
    let mut tps_attempts = 0u8;
    let mut last_tps = five_secs_ago();
    loop {
        let (events, log_file) = {
            let g = cfg.read().unwrap_or_else(|e| e.into_inner());
            (core::player_events(&g, 12), core::latest_log(&g))
        };
        if log_file != log_path {
            // Switched servers: follow the new log from its end.
            log_path = log_file;
            log_pos = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        }
        // /proc only changes when the server starts or stops; 2 s is plenty.
        if last_procs.elapsed() >= Duration::from_secs(2) {
            let g = cfg.read().unwrap_or_else(|e| e.into_inner());
            procs = core::find_server_processes(&g);
            if let Some(first) = procs.first() {
                // One CPU sample per process-scan window.
                if cpu_pid != Some(first.pid) {
                    cpu_pid = Some(first.pid);
                    cpu_state = None;
                }
                if let Some((cpu, state)) = monitoring::cpu_percent(first.pid, cpu_state) {
                    cpu_state = Some(state);
                    let _ = tx.send(Msg::Sample(monitoring::Sample {
                        cpu,
                        rss_kb: first.rss_kb,
                        tps,
                    }));
                }
                // Ask the server for TPS, a few tries only so a server
                // without the command is not spammed forever.
                let interval = if tps.is_some() { 30 } else { 10 };
                if (tps.is_some() || tps_attempts < 3)
                    && last_tps.elapsed() >= Duration::from_secs(interval)
                {
                    if let Ok(out) = core::send_console(&g, "tps") {
                        if let Some(parsed) = monitoring::parse_tps(&out) {
                            tps = Some(parsed);
                        } else if out.to_lowercase().contains("unknown") {
                            // No /tps here: stop asking instead of retrying.
                            tps_attempts = 3;
                        }
                    }
                    tps_attempts = tps_attempts.saturating_add(1);
                    last_tps = Instant::now();
                }
            } else {
                cpu_pid = None;
                cpu_state = None;
                tps = None;
                tps_attempts = 0;
            }
            last_procs = Instant::now();
            if procs.is_empty() {
                ping = Ping::default();
            }
        }
        // Don't ping (up to 500 ms) an offline server, and refresh rarely.
        if !procs.is_empty() && last_ping.elapsed() >= Duration::from_secs(5) {
            let g = cfg.read().unwrap_or_else(|e| e.into_inner());
            ping = core::slp_ping(&g.ping_host, g.ping_port, 500);
            last_ping = Instant::now();
        }
        if last_mods.elapsed() >= Duration::from_secs(5) {
            let g = cfg.read().unwrap_or_else(|e| e.into_inner());
            mod_count = std::fs::read_dir(g.sp(&["mods"]))
                .map(|d| {
                    d.flatten()
                        .filter(|e| e.file_name().to_string_lossy().ends_with(".jar"))
                        .count()
                })
                .unwrap_or(0);
            last_mods = Instant::now();
        }
        if last_agents.elapsed() >= Duration::from_secs(5) {
            let g = cfg.read().unwrap_or_else(|e| e.into_inner());
            agents = Arc::new(agents::detect_agents(&g));
            urls = Arc::new(agents::public_urls(&g));
            last_agents = Instant::now();
            let _ = tx.send(Msg::Agents(agents.clone(), urls.clone()));
        }
        if last_backups.elapsed() >= Duration::from_secs(5) {
            backups = Arc::new(backups::list_backups(
                &cfg.read().unwrap_or_else(|e| e.into_inner()),
            ));
            last_backups = Instant::now();
        }
        let (lines, pos) = core::read_from(&log_path, log_pos);
        log_pos = pos;
        // The /tps reply also lands in the log when it was sent via tmux.
        for line in &lines {
            if let Some(parsed) = monitoring::parse_tps(line) {
                tps = Some(parsed);
            }
        }
        if !lines.is_empty() {
            let _ = tx.send(Msg::LogLines(lines));
        }
        let _ = tx.send(Msg::Snapshot(Snapshot {
            procs: procs.clone(),
            ping: ping.clone(),
            events,
            mod_count,
            agents: agents.clone(),
            urls: urls.clone(),
            backups: backups.clone(),
        }));
        thread::sleep(Duration::from_millis(700));
    }
}

// ---------- rendering ----------

pub fn run(mut app: App, mut terminal: Term) -> std::io::Result<()> {
    update::cleanup_leftovers();
    app.check_updates(false);
    {
        let tick_cfg = app.cfg.clone();
        let tick_tx = app.tx.clone();
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_secs(5));
                // Run against a snapshot so a long backup/restart never holds
                // the config lock the UI needs.
                let cfg_now = tick_cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
                let message = schedule::tick(&cfg_now);
                if let Some(message) = message {
                    let updated = schedule::load(&cfg_now);
                    let _ = tick_tx.send(Msg::Schedule(Box::new(updated), Some(message)));
                }
            }
        });
    }
    while app.running {
        // Expire the toast even when nothing else triggers a repaint.
        if !app.toast.is_empty() && app.toast_at.elapsed() >= Duration::from_secs(4) {
            app.toast.clear();
            app.dirty = true;
        }
        // Block on input while idle instead of waking every 30 ms.
        let wait = if app.dirty {
            Duration::ZERO
        } else {
            Duration::from_millis(30)
        };
        app.handle_events(wait)?;
        app.drain_messages();
        if app.dirty {
            terminal.draw(|f| render(f, &mut app))?;
            app.dirty = false;
        }
        // After a successful self-update, restart into the new binary. The
        // marker makes the fresh process toast the new version.
        if let Some(version) = app.restart.take() {
            ratatui::init::restore();
            let _ = crossterm::execute!(
                std::io::stdout(),
                crossterm::event::DisableMouseCapture,
                crossterm::cursor::Show
            );
            let exe = std::env::current_exe()?;
            let mut cmd = std::process::Command::new(exe);
            cmd.env("MCCTL_UPDATED_TO", &version);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                return Err(cmd.exec());
            }
            #[cfg(windows)]
            {
                cmd.spawn()?;
                return Ok(());
            }
        }
    }
    Ok(())
}

fn style(c: Color) -> Style {
    Style::new().fg(c)
}
fn bold(c: Color) -> Style {
    Style::new().fg(c).add_modifier(Modifier::BOLD)
}

fn prev_boundary(text: &str, cursor: usize) -> Option<usize> {
    text[..cursor].char_indices().last().map(|(i, _)| i)
}

fn next_boundary(text: &str, cursor: usize) -> Option<usize> {
    text[cursor..].chars().next().map(|c| cursor + c.len_utf8())
}

/// Start of the word before `cursor` (skips whitespace first).
fn word_start(text: &str, cursor: usize) -> usize {
    let mut i = cursor;
    while let Some((p, c)) = text[..i].char_indices().last() {
        if !c.is_whitespace() {
            break;
        }
        i = p;
    }
    while let Some((p, c)) = text[..i].char_indices().last() {
        if c.is_whitespace() {
            break;
        }
        i = p;
    }
    i
}

/// End of the word after `cursor` (skips trailing whitespace).
fn word_end(text: &str, cursor: usize) -> usize {
    let mut i = cursor;
    while let Some(c) = text[i..].chars().next() {
        if c.is_whitespace() {
            break;
        }
        i += c.len_utf8();
    }
    while let Some(c) = text[i..].chars().next() {
        if !c.is_whitespace() {
            break;
        }
        i += c.len_utf8();
    }
    i
}

/// Text with a block cursor at `cursor` (at the end when unset).
fn cursor_text(text: &str, cursor: Option<usize>) -> String {
    match cursor {
        Some(i) if i < text.len() && text.is_char_boundary(i) => {
            format!("{}█{}", &text[..i], &text[i..])
        }
        _ => format!("{}█", text),
    }
}

/// Cursor-aware crop for one-line chips: keeps the cursor cell in view.
fn cursor_chip(text: &str, cursor: Option<usize>, max: usize) -> String {
    let cursor = cursor.unwrap_or(text.len()).min(text.len());
    let before_count = text[..cursor].chars().count();
    let total = text.chars().count();
    let room = max.saturating_sub(1);
    let start = before_count
        .saturating_sub(room / 2)
        .min(total.saturating_sub(room));
    let window: String = text.chars().skip(start).take(room).collect();
    let at = before_count
        .saturating_sub(start)
        .min(window.chars().count());
    let before: String = window.chars().take(at).collect();
    let after: String = window.chars().skip(at).collect();
    format!("{}█{}", before, after)
}

fn render(f: &mut Frame, app: &mut App) {
    let c = Colors::new(app.theme());
    let area = f.area();
    app.advanced_rect = None;
    f.render_widget(Block::default().style(Style::new().bg(c.background)), area);
    let shell = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(area);
    render_header(f, app, shell[0], &c);
    // Narrow terminals get a slimmer sidebar so the content keeps room.
    let sidebar_w = if area.width >= 80 {
        26
    } else if area.width >= 60 {
        22
    } else {
        18
    };
    let body =
        Layout::horizontal([Constraint::Length(sidebar_w), Constraint::Min(0)]).split(shell[1]);
    render_sidebar(f, app, body[0], &c);
    match app.view {
        View::Dash => render_dashboard(f, app, body[1], &c),
        View::Console => render_console(f, app, body[1], &c),
        View::Players => render_players(f, app, body[1], &c),
        View::Agents => render_agents(f, app, body[1], &c),
        View::Logs => render_logs(f, app, body[1], &c),
        View::Backups => render_backups(f, app, body[1], &c),
        View::Mods => render_mods(f, app, body[1], &c),
        View::Props => render_props(f, app, body[1], &c),
        View::Doctor => render_doctor(f, app, body[1], &c),
        View::Crash => render_crash(f, app, body[1], &c),
        View::World => render_world(f, app, body[1], &c),
        View::Install => render_install(f, app, body[1], &c),
        View::Import => render_import(f, app, body[1], &c),
        View::Updates => render_updates(f, app, body[1], &c),
        View::Maintenance => render_maintenance(f, app, body[1], &c),
        View::Settings => render_settings(f, app, body[1], &c),
        View::Setup => render_setup(f, app, body[1], &c),
    }
    render_dropdown(f, app, body[1], &c);
    render_footer(f, app, shell[2], &c);
    if !app.toast.is_empty() && app.toast_at.elapsed() < Duration::from_secs(4) {
        // Small toast, anchored bottom-right.
        let text_w = app.toast.chars().count();
        let w = (text_w as u16 + 4)
            .clamp(18, 46)
            .min(area.width.saturating_sub(2));
        let rect = Rect::new(
            area.x + area.width.saturating_sub(w + 1),
            area.y + area.height.saturating_sub(2),
            w,
            1,
        );
        f.render_widget(Clear, rect);
        f.render_widget(
            Paragraph::new(fit(app.toast.clone(), w.saturating_sub(2) as usize))
                .alignment(Alignment::Right)
                .style(
                    Style::new()
                        .bg(c.panel)
                        .fg(toast_color(&app.toast, &c))
                        .add_modifier(Modifier::BOLD),
                ),
            rect,
        );
    }
    if app.icon_preview.is_some() {
        render_icon_preview(f, app, area, &c);
    }
    if app.update_notes.is_some() {
        render_update_notes(f, app, area, &c);
    }
    if app.confirm.is_some() {
        render_confirm(f, app, area, &c);
    }
}

/// Wrapped line count for scroll bounds (ratatui's own is crate-private).
fn wrapped_lines(text: &str, width: u16) -> usize {
    let width = width.max(1) as usize;
    text.lines()
        .map(|line| line.chars().count().div_ceil(width).max(1))
        .sum()
}

/// Release-note markdown trimmed to what is worth showing in a dialog.
fn clean_notes(notes: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in notes.lines() {
        let line = line.trim_end();
        // Drop single-line HTML comments and collapse blank runs.
        if line.trim_start().starts_with("<!--") && line.trim_end().ends_with("-->") {
            continue;
        }
        if line.is_empty() && out.last().is_some_and(|l: &&str| l.is_empty()) {
            continue;
        }
        out.push(line);
    }
    let text = out.join("\n").trim().to_string();
    if text.is_empty() {
        "(no release notes)".into()
    } else {
        text
    }
}

fn render_header(f: &mut Frame, app: &App, area: Rect, c: &Colors) {
    let online = !app.snapshot.procs.is_empty();
    let ping = &app.snapshot.ping;
    let (server_dir, ping_host, ping_port, jar) = {
        let g = app.cfg();
        (
            g.server_dir.clone(),
            g.ping_host.clone(),
            g.ping_port,
            g.jar.clone(),
        )
    };
    let server_name = std::path::Path::new(&server_dir)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| server_dir.clone());
    let state_color = if online { c.success } else { c.error };

    let mut spans = vec![
        Span::styled(format!(" {} ", app.icon("server")), bold(c.accent)),
        Span::styled(
            fit(server_name, (area.width as usize / 3).max(8)),
            bold(c.foreground),
        ),
        Span::styled("   ", style(c.muted)),
        Span::styled(
            format!("{} ", app.icon(if online { "online" } else { "offline" })),
            bold(state_color),
        ),
        Span::styled(if online { "online" } else { "offline" }, bold(state_color)),
    ];
    if online {
        spans.push(Span::styled(
            format!("   {}/{} players", ping.online, ping.max),
            style(c.foreground),
        ));
        if !ping.version.is_empty() {
            spans.push(Span::styled(
                format!("   ·   {}", fit(ping.version.as_str(), 18)),
                style(c.muted),
            ));
        }
        let flavor = server_flavor(&jar, app.snapshot.mod_count);
        if !flavor.is_empty() && !ping.version.to_lowercase().contains(&flavor.to_lowercase()) {
            spans.push(Span::styled(format!(" {}", flavor), style(c.muted)));
        }
    }

    let addr = format!("{}:{}", ping_host, ping_port);
    let palette = fit(app.palette.as_str(), 18);
    let right_len = addr.chars().count() + 7 + palette.chars().count() + 1;
    let left_len: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    if left_len + right_len + 2 <= area.width as usize {
        spans.push(Span::styled(
            " ".repeat(area.width as usize - left_len - right_len),
            style(c.muted),
        ));
        spans.push(Span::styled(addr, style(c.muted)));
        spans.push(Span::styled("   ·   ", style(c.muted)));
        spans.push(Span::styled(palette, style(c.accent)));
        spans.push(Span::styled(" ", style(c.muted)));
    }
    f.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::new().bg(c.surface)),
        area,
    );
}

fn nav_group(view: View) -> &'static str {
    match view {
        View::Dash | View::Console | View::Players | View::Agents | View::Logs => "main",
        View::World | View::Mods | View::Props | View::Backups => "server",
        View::Doctor | View::Crash => "diagnostics",
        View::Install | View::Import | View::Updates | View::Maintenance => "lifecycle",
        View::Settings | View::Setup => "system",
    }
}

/// Pages complex enough to offer a Basic/Advanced split. The toggle is
/// remembered per page, so opening advanced Properties does not expose
/// advanced controls everywhere else.
fn supports_advanced(view: View) -> bool {
    matches!(
        view,
        View::Props
            | View::Backups
            | View::Mods
            | View::World
            | View::Install
            | View::Import
            | View::Updates
            | View::Maintenance
            | View::Settings
    )
}

/// One rendered line of the sidebar navigation.
enum NavLine {
    Heading(&'static str),
    Item(View, &'static str, &'static str),
}

fn render_sidebar(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    f.render_widget(
        Block::default()
            .style(Style::new().bg(c.surface))
            .borders(Borders::RIGHT)
            .border_style(style(c.panel)),
        area,
    );

    // Brand row: icon + name, with a quiet version at the right edge.
    let brand_w = area.width.saturating_sub(4);
    let brand_rect = Rect::new(area.x + 2, area.y + 1, brand_w, 1);
    let brand = Line::from(vec![
        Span::styled(format!("{} ", app.icon("server")), bold(c.accent)),
        Span::styled("mcctl", bold(c.foreground)),
    ]);
    f.render_widget(
        Paragraph::new(brand).style(Style::new().bg(c.surface)),
        brand_rect,
    );
    let version = format!("v{}", env!("CARGO_PKG_VERSION"));
    if brand_w as usize > version.chars().count() + 8 {
        f.render_widget(
            Paragraph::new(version)
                .alignment(Alignment::Right)
                .style(Style::new().bg(c.surface).fg(c.muted)),
            brand_rect,
        );
    }

    // Subtle rule below the brand.
    let div_rect = Rect::new(area.x + 2, area.y + 2, area.width.saturating_sub(4), 1);
    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(div_rect.width as usize),
            style(c.muted),
        ))
        .style(Style::new().bg(c.surface)),
        div_rect,
    );

    app.nav_rects.clear();

    // Flat list of group headings and items, then scrolled just enough to keep
    // the active page visible when the terminal is short.
    let mut lines: Vec<NavLine> = Vec::new();
    let mut last_group = "";
    for &(view, label, key) in NAV {
        let group = nav_group(view);
        if group != last_group {
            lines.push(NavLine::Heading(group));
            last_group = group;
        }
        lines.push(NavLine::Item(view, label, key));
    }
    let available = area.height.saturating_sub(4) as usize;
    let active_index = lines
        .iter()
        .position(|line| matches!(line, NavLine::Item(view, ..) if *view == app.view));
    let start = match active_index {
        Some(i) if available > 0 && i >= available => i + 1 - available,
        _ => 0,
    };
    let start = start.min(lines.len().saturating_sub(available));

    // On very narrow sidebars the shortcut column gives way to labels.
    let show_keys = area.width >= 20;
    for (y, line) in (area.y + 4..).zip(lines.into_iter().skip(start).take(available)) {
        match line {
            NavLine::Heading(group) => {
                let active_group = NAV
                    .iter()
                    .any(|(v, _, _)| nav_group(*v) == group && *v == app.view);
                let heading_style = if active_group {
                    Style::new()
                        .bg(c.surface)
                        .fg(c.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::new().bg(c.surface).fg(c.muted)
                };
                let title = format!(" {} ", group);
                let rule =
                    (area.width.saturating_sub(4) as usize).saturating_sub(title.chars().count());
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(title, heading_style),
                        Span::styled("─".repeat(rule), style(c.panel)),
                    ]))
                    .style(Style::new().bg(c.surface)),
                    Rect::new(area.x + 2, y, area.width.saturating_sub(4), 1),
                );
            }
            NavLine::Item(view, label, key) => {
                let active = view == app.view;
                let rect = Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1);
                let base = Style::new().bg(if active { c.background } else { c.surface });
                if active {
                    f.render_widget(Paragraph::new(" ").style(base), rect);
                }
                let label_cap = rect.width.saturating_sub(if show_keys { 7 } else { 3 }) as usize;
                let content = Rect::new(rect.x, y, rect.width.saturating_sub(3), 1);
                let line = Line::from(vec![
                    Span::styled(
                        if active { "▌" } else { " " },
                        bold(if active { c.accent } else { c.muted }),
                    ),
                    Span::styled(
                        format!(" {} ", app.icon(label_to_icon(label))),
                        if active {
                            bold(c.accent)
                        } else {
                            style(c.muted)
                        },
                    ),
                    Span::styled(
                        fit(label, label_cap),
                        if active {
                            bold(c.foreground)
                        } else {
                            style(c.muted)
                        },
                    ),
                ]);
                f.render_widget(Paragraph::new(line).style(base), content);
                if show_keys {
                    let key_rect = Rect::new(rect.x + rect.width.saturating_sub(3), y, 2, 1);
                    f.render_widget(
                        Paragraph::new(Line::from(Span::styled(
                            key,
                            if active {
                                bold(c.accent)
                            } else {
                                style(c.muted)
                            },
                        )))
                        .alignment(Alignment::Right)
                        .style(base),
                        key_rect,
                    );
                }
                app.nav_rects.push((view, rect));
            }
        }
    }
}

fn label_to_icon(label: &str) -> &'static str {
    match label {
        "Dashboard" => "dashboard",
        "Console" => "console",
        "Players" => "players",
        "Agents" => "agents",
        "Logs" => "logs",
        "Backups" => "backups",
        "Mods" => "mods",
        "Properties" => "props",
        "App Settings" => "settings",
        "Doctor" => "doctor",
        "Crash" => "alert",
        "World" => "database",
        "Install" => "rocket",
        "Import" => "folder",
        "Updates" => "arrow",
        "Maintenance" => "restart",
        "Settings" => "settings",
        _ => "setup",
    }
}

fn render_footer(f: &mut Frame, app: &App, area: Rect, c: &Colors) {
    let hint = match app.view {
        View::Console => " Enter: send · Tab: complete · Esc: blur · wheel: scroll · Ctrl+C: quit",
        View::Props => " ↑↓: move · Enter: value ▾ · a: advanced · wheel: scroll · Ctrl+C: quit",
        View::Agents => {
            " ↑↓: move · Enter: copy URL / act · r: rescan · wheel: scroll · Ctrl+C: quit"
        }
        View::Settings => " ↑↓: move · Enter: value ▾ · a: advanced · wheel: scroll · Ctrl+C: quit",
        View::Backups => {
            " ↑↓: move · Enter: act · c: new backup · a: advanced · wheel: scroll · Ctrl+C: quit"
        }
        View::Doctor => " ↑↓: move · Enter/r: rerun checks · wheel: scroll · Ctrl+C: quit",
        View::Crash => " ↑↓: move · Enter/r: re-analyze · wheel: scroll · Ctrl+C: quit",
        View::World => " ↑↓: move · Enter/r: rescan · a: advanced · wheel: scroll · Ctrl+C: quit",
        View::Install => {
            " ↑↓: move · Enter: edit/browse/install · r: refresh · a: advanced · wheel: scroll · Ctrl+C: quit"
        }
        View::Import => {
            " ↑↓: move · Enter: browse/edit/import · r: refresh · a: advanced · wheel: scroll · Ctrl+C: quit"
        }
        View::Updates => {
            " ↑↓: move · Enter: check/test/apply/rollback · r: check · a: advanced · wheel: scroll · Ctrl+C: quit"
        }
        View::Maintenance => {
            " ↑↓: move · Enter: change/run · r: reload · a: advanced · wheel: scroll · Ctrl+C: quit"
        }
        View::Setup => " ↑↓: move · Enter: run action · a: autodetect · wheel: scroll",
        View::Mods => " ↑↓: move · e: toggle · d: delete · r: rescan · a: advanced · Ctrl+C: quit",
        View::Logs => " ↑↓: controls · Enter: open · wheel: scroll/pause · Ctrl+C: quit",
        _ => " ↑↓: move · Enter: open/act · wheel: scroll · Ctrl+T: theme · Ctrl+C: quit",
    };
    f.render_widget(
        Paragraph::new(fit(hint, area.width.saturating_sub(2) as usize))
            .style(Style::new().bg(c.surface).fg(c.muted)),
        area,
    );
}

fn human_uptime(secs: u64) -> String {
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d {}h", secs / 86_400, (secs % 86_400) / 3600)
    }
}

fn human_mem(rss_kb: u64) -> String {
    if rss_kb >= 1024 * 1024 {
        format!("{:.1} GB", rss_kb as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.0} MB", rss_kb as f64 / 1024.0)
    }
}

fn backup_age(created: &str) -> Option<String> {
    let dt = chrono::NaiveDateTime::parse_from_str(created, "%Y-%m-%d %H:%M:%S").ok()?;
    let secs = (Local::now().naive_local() - dt).num_seconds().max(0) as u64;
    Some(match secs {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86_399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    })
}

fn backup_summary(backups: &[BackupInfo]) -> String {
    let Some(latest) = backups.first() else {
        return "none yet".into();
    };
    match backup_age(&latest.created) {
        Some(age) => format!("{} · latest {}", backups.len(), age),
        None => backups.len().to_string(),
    }
}

fn server_flavor(jar: &str, mods: usize) -> &'static str {
    let jar = jar.to_lowercase();
    if jar.contains("fabric") || mods > 0 {
        "Fabric"
    } else if jar.contains("neoforge") {
        "NeoForge"
    } else if jar.contains("forge") {
        "Forge"
    } else if jar.contains("purpur") {
        "Purpur"
    } else if jar.contains("paper") {
        "Paper"
    } else {
        ""
    }
}

enum DashLine {
    Plain(Line<'static>),
    Actions,
    Activity(usize, Line<'static>),
}

/// Dashboard — "Minimal Status": one status line, a compact metric grid,
/// clickable action chips and recent player activity. No boxes.
fn render_dashboard(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let online = !app.snapshot.procs.is_empty();
    let ping = app.snapshot.ping.clone();
    let (ping_host, ping_port, jar) = {
        let g = app.cfg();
        (g.ping_host.clone(), g.ping_port, g.jar.clone())
    };
    let proc = app.snapshot.procs.first().cloned();

    let sections = app.sections();
    let by_title = |title: &str| -> Vec<Row> {
        sections
            .iter()
            .find(|s| s.title == title)
            .map(|s| s.rows.clone())
            .unwrap_or_default()
    };
    let action_rows: Vec<Row> = by_title("ACTIONS");
    let activity_rows: Vec<Row> = by_title("ACTIVITY");
    let monitoring_rows: Vec<Row> = by_title("MONITORING");
    let total_rows = action_rows.len() + activity_rows.len();
    app.row_count = total_rows;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }

    let label_w = 10usize;
    let area_w = area.width as usize;
    let double_col = area_w >= 68;
    let col_w = if double_col {
        (area_w.saturating_sub(2) / 2).max(28)
    } else {
        area_w.saturating_sub(1)
    };
    let val_w = col_w.saturating_sub(label_w).max(8);
    let label_span = |label: &str| -> Span<'static> {
        Span::styled(
            format!(" {:<width$}", fit(label, label_w - 1), width = label_w - 1),
            style(c.muted),
        )
    };
    let value_span = |value: String| -> Span<'static> {
        Span::styled(
            format!("{:<width$}", fit(value, val_w), width = val_w),
            bold(c.foreground),
        )
    };
    let cell = |label: &str, value: String| -> Vec<Span<'static>> {
        vec![label_span(label), value_span(value)]
    };
    let pair = |l: (&str, String), r: (&str, String)| -> Line<'static> {
        let mut spans = cell(l.0, l.1);
        if double_col {
            spans.push(Span::styled("  ", style(c.muted)));
            spans.extend(cell(r.0, r.1));
        }
        Line::from(spans)
    };

    let mut lines: Vec<DashLine> = Vec::new();

    // ---- status line ----
    let (dot_color, state) = if online {
        (c.success, "ONLINE")
    } else {
        (c.error, "OFFLINE")
    };
    let mut status = vec![
        Span::styled(
            format!(" {} ", app.icon(if online { "online" } else { "offline" })),
            bold(dot_color),
        ),
        Span::styled(state, bold(dot_color)),
    ];
    if online {
        if !ping.version.is_empty() {
            status.push(Span::styled(
                format!("   {}", fit(ping.version.clone(), 24)),
                style(c.muted),
            ));
        }
        let flavor = server_flavor(&jar, app.snapshot.mod_count);
        if !flavor.is_empty() && !ping.version.to_lowercase().contains(&flavor.to_lowercase()) {
            status.push(Span::styled(format!(" · {}", flavor), style(c.muted)));
        }
        if ping.ok {
            status.push(Span::styled(
                format!(" · ping {} ms", ping.latency_ms),
                style(c.muted),
            ));
        }
    } else {
        status.push(Span::styled("   server is not running", style(c.muted)));
    }
    lines.push(DashLine::Plain(Line::from(status)));
    lines.push(DashLine::Plain(Line::from(Span::styled(
        "─".repeat(area_w.saturating_sub(1)),
        style(c.muted),
    ))));

    // ---- metrics ----
    if online {
        let max = ping.max.max(1);
        let ratio = (ping.online as f64 / max as f64).clamp(0.0, 1.0);
        let filled = (ratio * 10.0).round() as usize;
        // █/░ exist in almost every monospace font; ▰/▱ render as tofu
        // in common Nerd Font builds.
        let bar = format!(
            "{}{}",
            "█".repeat(filled.min(10)),
            "░".repeat(10 - filled.min(10))
        );
        let memory = proc
            .as_ref()
            .map(|x| human_mem(x.rss_kb))
            .unwrap_or_else(|| "—".into());
        let raw_players = format!("{} / {}", ping.online, ping.max);
        let bar_w = 10usize;
        let pad = val_w.saturating_sub(raw_players.chars().count() + bar_w);
        let mut spans = vec![
            label_span("players"),
            Span::styled(raw_players, bold(c.foreground)),
            Span::styled(" ".repeat(pad), style(c.muted)),
            Span::styled(bar, style(if ratio > 0.85 { c.error } else { c.accent })),
        ];
        if double_col {
            spans.push(Span::styled("  ", style(c.muted)));
            spans.extend(cell("memory", memory.clone()));
        }
        lines.push(DashLine::Plain(Line::from(spans)));

        let uptime = proc
            .as_ref()
            .map(|x| human_uptime(x.uptime()))
            .unwrap_or_else(|| "—".into());
        let backups = backup_summary(&app.snapshot.backups);
        let mods = app.snapshot.mod_count.to_string();
        let address = format!("{}:{}", ping_host, ping_port);
        let agent = app
            .snapshot
            .agents
            .first()
            .map(|a| a.name.clone())
            .unwrap_or_else(|| "none".into());
        let pid = proc
            .as_ref()
            .map(|x| x.pid.to_string())
            .unwrap_or_else(|| "—".into());

        if double_col {
            lines.push(DashLine::Plain(pair(
                ("uptime", uptime),
                ("backups", backups),
            )));
            lines.push(DashLine::Plain(pair(("mods", mods), ("address", address))));
            lines.push(DashLine::Plain(pair(("agent", agent), ("pid", pid))));
        } else {
            for (l, v) in [
                ("memory", memory),
                ("uptime", uptime),
                ("backups", backups),
                ("mods", mods),
                ("address", address),
                ("agent", agent),
                ("pid", pid),
            ] {
                lines.push(DashLine::Plain(Line::from(cell(l, v))));
            }
        }
    } else {
        let mut bits = vec![format!("mods {}", app.snapshot.mod_count)];
        bits.push(format!("backups {}", backup_summary(&app.snapshot.backups)));
        lines.push(DashLine::Plain(Line::from(Span::styled(
            format!(" {}", bits.join("  ·  ")),
            style(c.muted),
        ))));
    }

    // ---- monitoring (cpu / memory / tps with sparklines) ----
    if online || !app.perf_history.is_empty() {
        for chunk in monitoring_rows.chunks(if double_col { 2 } else { 1 }) {
            let mut spans = cell(&chunk[0].label, chunk[0].value.clone());
            if let Some(right) = chunk.get(1) {
                spans.push(Span::styled("  ", style(c.muted)));
                spans.extend(cell(&right.label, right.value.clone()));
            }
            lines.push(DashLine::Plain(Line::from(spans)));
        }
    }

    lines.push(DashLine::Plain(Line::from("")));
    let actions_line = lines.len();
    lines.push(DashLine::Actions);
    lines.push(DashLine::Plain(Line::from("")));
    lines.push(DashLine::Plain(Line::from(Span::styled(
        " recent activity",
        bold(c.accent),
    ))));
    for (i, row) in activity_rows.iter().enumerate() {
        let index = action_rows.len() + i;
        let selected = index == app.list_selected;
        let line = Line::from(vec![
            Span::styled(
                if selected { " ▏" } else { "  " },
                bold(if selected { c.accent } else { c.muted }),
            ),
            Span::styled(
                fit(row.label.clone(), 8),
                if selected {
                    bold(c.accent)
                } else {
                    style(c.muted)
                },
            ),
            Span::styled("   ", style(c.muted)),
            Span::styled(
                fit(row.value.clone(), area_w.saturating_sub(16)),
                if selected {
                    bold(c.foreground)
                } else {
                    style(c.foreground)
                },
            ),
        ]);
        lines.push(DashLine::Activity(index, line));
    }

    // ---- scroll handling (same free-scroll/follow model as other views) ----
    let height = area.height as usize;
    if height == 0 {
        app.list_scroll = 0;
        return;
    }
    if app.follow_selection {
        let selected_line = if app.list_selected < action_rows.len() {
            actions_line
        } else {
            lines
                .iter()
                .position(|l| matches!(l, DashLine::Activity(i, _) if *i == app.list_selected))
                .unwrap_or(0)
        };
        if selected_line < app.list_scroll {
            app.list_scroll = selected_line;
        }
        if selected_line >= app.list_scroll + height {
            app.list_scroll = selected_line.saturating_sub(height - 1);
        }
    }
    app.list_scroll = app.list_scroll.min(lines.len().saturating_sub(height));

    app.row_rects.clear();
    for (offset, line) in lines.iter().skip(app.list_scroll).take(height).enumerate() {
        let y = area.y + offset as u16;
        match line {
            DashLine::Plain(l) => {
                f.render_widget(
                    Paragraph::new(l.clone()),
                    Rect::new(area.x, y, area.width, 1),
                );
            }
            DashLine::Actions => {
                let mut x = area.x;
                let prefix = " actions   ";
                f.render_widget(
                    Paragraph::new(prefix).style(style(c.muted)),
                    Rect::new(x, y, prefix.chars().count() as u16, 1),
                );
                x += prefix.chars().count() as u16;
                for (i, row) in action_rows.iter().enumerate() {
                    let chip = format!("[ {} ]", row.label);
                    let w = chip.chars().count() as u16;
                    if x + w > area.x + area.width {
                        break;
                    }
                    let selected = i == app.list_selected;
                    let st = if selected {
                        Style::new()
                            .bg(c.accent)
                            .fg(c.background)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().bg(c.panel).fg(c.foreground)
                    };
                    let rect = Rect::new(x, y, w, 1);
                    f.render_widget(Paragraph::new(chip).style(st), rect);
                    app.row_rects.push((i, rect));
                    x += w + 2;
                }
            }
            DashLine::Activity(index, l) => {
                let rect = Rect::new(area.x, y, area.width, 1);
                f.render_widget(Paragraph::new(l.clone()), rect);
                app.row_rects.push((*index, rect));
            }
        }
    }
}

fn console_line_style(line: &str, c: &Colors) -> Style {
    if line.starts_with('>') {
        bold(c.accent)
    } else if line.contains("ERROR")
        || line.contains("FATAL")
        || line.contains("Exception")
        || line.contains("Caused by")
    {
        style(c.error)
    } else if line.contains("WARN") {
        Style::new().fg(c.accent)
    } else {
        style(c.foreground)
    }
}

/// Console — pinned header, bottom-anchored scrollable output, prompt at the
/// bottom. Opening the view focuses the prompt automatically.
fn render_console(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let online = !app.snapshot.procs.is_empty();
    let total = app.console_lines.len();
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(area);

    // ---- header ----
    let mid = format!(
        "   {} lines · {}",
        total,
        if online { "online" } else { "offline" }
    );
    let left_len = 8 + mid.chars().count();
    let right = if app.list_scroll > 0 {
        format!("↑ {} scrolled · End: bottom ", app.list_scroll)
    } else {
        String::new()
    };
    let mut header = vec![
        Span::styled(" Console", bold(c.accent)),
        Span::styled(mid, style(c.muted)),
    ];
    if !right.is_empty() && (area.width as usize) > left_len + right.chars().count() {
        let pad = (area.width as usize) - left_len - right.chars().count();
        header.push(Span::styled(" ".repeat(pad), style(c.muted)));
        header.push(Span::styled(right, bold(c.accent)));
    }
    f.render_widget(Paragraph::new(Line::from(header)), parts[0]);

    // ---- output (bottom-anchored, free-scroll) ----
    let out = parts[1];
    let height = out.height as usize;
    if height > 0 {
        if total == 0 {
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "  no output yet — start the server or type a command below",
                    style(c.muted),
                ))),
                out,
            );
        } else {
            let max_scroll = total.saturating_sub(height);
            if app.list_scroll > max_scroll {
                app.list_scroll = max_scroll;
            }
            let end = total - app.list_scroll;
            let start = end.saturating_sub(height);
            let visible: Vec<Line> = app
                .console_lines
                .range(start..end)
                .map(|l| {
                    Line::from(vec![
                        Span::styled(" ", style(c.muted)),
                        Span::styled(l.clone(), console_line_style(l, c)),
                    ])
                })
                .collect();
            let pad = height - visible.len();
            let mut lines: Vec<Line> = Vec::with_capacity(height);
            for _ in 0..pad {
                lines.push(Line::from(""));
            }
            lines.extend(visible);
            f.render_widget(Paragraph::new(lines), out);
        }
    }

    // ---- separator + prompt ----
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(area.width.saturating_sub(1) as usize),
            style(c.muted),
        ))),
        parts[2],
    );
    let focused = app.input == InputTarget::Console;
    let spans: Vec<Span> = if focused {
        // Window the line around the cursor so it never scrolls out of view.
        let max_w = area.width.saturating_sub(5) as usize;
        let full = &app.console_input;
        let cursor = app.input_cursor.unwrap_or(full.len()).min(full.len());
        let cursor_chars = full[..cursor].chars().count();
        let total = full.chars().count();
        let start = if total > max_w {
            (total - max_w).min(cursor_chars)
        } else {
            0
        };
        let window: String = full.chars().skip(start).take(max_w).collect();
        let at = cursor_chars
            .saturating_sub(start)
            .min(window.chars().count());
        let before: String = window.chars().take(at).collect();
        let after: String = window.chars().skip(at).collect();
        vec![
            Span::styled(" › ", bold(c.accent)),
            Span::styled(before, bold(c.foreground)),
            Span::styled("█", bold(c.accent)),
            Span::styled(after, bold(c.foreground)),
        ]
    } else if app.console_input.is_empty() {
        vec![
            Span::styled(" › ", style(c.muted)),
            Span::styled(
                "press Enter or click to type…",
                style(c.muted).add_modifier(Modifier::ITALIC),
            ),
        ]
    } else {
        vec![
            Span::styled(" › ", style(c.muted)),
            Span::styled(app.console_input.clone(), style(c.muted)),
        ]
    };
    f.render_widget(Paragraph::new(Line::from(spans)), parts[3]);

    app.row_rects.clear();
    app.row_count = 1;
    app.list_selected = 0;
    app.row_rects.push((0, parts[3]));
}

/// Players — pinned header (count + state), online player list and recent
/// activity timeline. Same minimal language as the dashboard.
fn render_players(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let online = !app.snapshot.procs.is_empty();
    let ping = app.snapshot.ping.clone();
    let has_players = !ping.players.is_empty();
    let has_events = !app.snapshot.events.is_empty();

    let sections = app.sections();
    let player_rows: Vec<Row> = sections.first().map(|s| s.rows.clone()).unwrap_or_default();
    let activity_rows: Vec<Row> = sections.get(1).map(|s| s.rows.clone()).unwrap_or_default();
    let total_rows = player_rows.len() + activity_rows.len();
    app.row_count = total_rows;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }

    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(area);

    // ---- pinned header ----
    let header = Line::from(vec![
        Span::styled(" Players", bold(c.accent)),
        Span::styled(
            format!("   {} / {}", ping.online, ping.max),
            bold(c.foreground),
        ),
        Span::styled("   ·   ", style(c.muted)),
        Span::styled(
            if online { "online" } else { "offline" },
            bold(if online { c.success } else { c.error }),
        ),
    ]);
    f.render_widget(Paragraph::new(header), parts[0]);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(area.width.saturating_sub(1) as usize),
            style(c.muted),
        ))),
        parts[1],
    );

    // ---- scrollable body ----
    let body = parts[2];
    let mut lines: Vec<(Option<usize>, Line<'static>)> = Vec::new();
    let mut index = 0usize;
    lines.push((None, Line::from(Span::styled(" online", bold(c.accent)))));
    for row in &player_rows {
        let i = index;
        index += 1;
        let selected = i == app.list_selected;
        let bar = Span::styled(
            if selected { " ▏" } else { "  " },
            bold(if selected { c.accent } else { c.muted }),
        );
        let line = if has_players {
            Line::from(vec![
                bar,
                Span::styled(format!("{} ", app.icon("online")), style(c.success)),
                Span::styled(
                    row.label.clone(),
                    if selected {
                        bold(c.foreground)
                    } else {
                        style(c.foreground)
                    },
                ),
            ])
        } else {
            Line::from(vec![
                bar,
                Span::styled(
                    row.value.clone(),
                    style(c.muted).add_modifier(Modifier::ITALIC),
                ),
            ])
        };
        lines.push((Some(i), line));
    }
    lines.push((None, Line::from("")));
    lines.push((
        None,
        Line::from(Span::styled(" recent activity", bold(c.accent))),
    ));
    for row in &activity_rows {
        let i = index;
        index += 1;
        let selected = i == app.list_selected;
        let line = if has_events {
            Line::from(vec![
                Span::styled(
                    if selected { " ▏" } else { "  " },
                    bold(if selected { c.accent } else { c.muted }),
                ),
                Span::styled(
                    fit(row.label.clone(), 8),
                    if selected {
                        bold(c.accent)
                    } else {
                        style(c.muted)
                    },
                ),
                Span::styled("   ", style(c.muted)),
                Span::styled(
                    fit(row.value.clone(), (area.width as usize).saturating_sub(16)),
                    if selected {
                        bold(c.foreground)
                    } else {
                        style(c.foreground)
                    },
                ),
            ])
        } else {
            Line::from(vec![
                Span::styled(
                    if selected { " ▏" } else { "  " },
                    bold(if selected { c.accent } else { c.muted }),
                ),
                Span::styled(
                    row.value.clone(),
                    style(c.muted).add_modifier(Modifier::ITALIC),
                ),
            ])
        };
        lines.push((Some(i), line));
    }

    let height = body.height as usize;
    if height == 0 {
        app.list_scroll = 0;
        return;
    }
    if app.follow_selection {
        let selected_line = lines
            .iter()
            .position(|(i, _)| *i == Some(app.list_selected))
            .unwrap_or(0);
        if selected_line < app.list_scroll {
            app.list_scroll = selected_line;
        }
        if selected_line >= app.list_scroll + height {
            app.list_scroll = selected_line.saturating_sub(height - 1);
        }
    }
    app.list_scroll = app.list_scroll.min(lines.len().saturating_sub(height));

    app.row_rects.clear();
    for (offset, (row_index, line)) in lines.iter().skip(app.list_scroll).take(height).enumerate() {
        let rect = Rect::new(body.x, body.y + offset as u16, body.width, 1);
        f.render_widget(Paragraph::new(line.clone()), rect);
        if let Some(i) = row_index {
            app.row_rects.push((*i, rect));
        }
    }
}

/// Agents — pinned header, detected agents with pid/ports, public tunnel URLs
/// and a clickable rescan chip.
fn render_agents(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let has_agents = !app.snapshot.agents.is_empty();
    let has_urls = !app.snapshot.urls.is_empty();
    let agent_count = app.snapshot.agents.len();
    let url_count = app.snapshot.urls.len();

    let sections = app.sections();
    let agent_rows: Vec<Row> = sections.first().map(|s| s.rows.clone()).unwrap_or_default();
    let url_rows: Vec<Row> = sections.get(1).map(|s| s.rows.clone()).unwrap_or_default();
    let action_rows: Vec<Row> = sections.get(2).map(|s| s.rows.clone()).unwrap_or_default();
    let total_rows = agent_rows.len() + url_rows.len() + action_rows.len();
    app.row_count = total_rows;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }

    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(area);

    // ---- pinned header ----
    let header = Line::from(vec![
        Span::styled(" Agents", bold(c.accent)),
        Span::styled(format!("   {} detected", agent_count), bold(c.foreground)),
        Span::styled("   ·   ", style(c.muted)),
        Span::styled(
            format!("{} url{}", url_count, if url_count == 1 { "" } else { "s" }),
            bold(if url_count > 0 { c.success } else { c.muted }),
        ),
    ]);
    f.render_widget(Paragraph::new(header), parts[0]);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(area.width.saturating_sub(1) as usize),
            style(c.muted),
        ))),
        parts[1],
    );

    // ---- scrollable body ----
    let body = parts[2];
    let mut lines: Vec<(Option<usize>, Line<'static>)> = Vec::new();
    let mut index = 0usize;

    lines.push((None, Line::from(Span::styled(" detected", bold(c.accent)))));
    for row in &agent_rows {
        let i = index;
        index += 1;
        let selected = i == app.list_selected;
        let bar = Span::styled(
            if selected { " ▏" } else { "  " },
            bold(if selected { c.accent } else { c.muted }),
        );
        let line = if has_agents {
            let detail_w = (area.width as usize).saturating_sub(row.label.chars().count() + 8);
            Line::from(vec![
                bar,
                Span::styled(format!("{} ", app.icon("online")), style(c.success)),
                Span::styled(
                    row.label.clone(),
                    if selected {
                        bold(c.foreground)
                    } else {
                        style(c.foreground)
                    },
                ),
                Span::styled("   ", style(c.muted)),
                Span::styled(fit(row.value.clone(), detail_w), style(c.muted)),
            ])
        } else {
            Line::from(vec![
                bar,
                Span::styled(
                    row.value.clone(),
                    style(c.muted).add_modifier(Modifier::ITALIC),
                ),
            ])
        };
        lines.push((Some(i), line));

        // Selected agent expands into pid/cwd/memory/cmd details inline.
        if has_agents
            && selected
            && let Some(agent) = app.snapshot.agents.get(i)
        {
            let indent = "     ";
            let key_style = style(c.muted);
            let val_style = style(c.foreground);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if !agent.cwd.is_empty() {
                lines.push((
                    None,
                    Line::from(vec![
                        Span::styled(indent, style(c.muted)),
                        Span::styled("cwd  ", key_style),
                        Span::styled(
                            fit(agent.cwd.clone(), (area.width as usize).saturating_sub(11)),
                            val_style,
                        ),
                    ]),
                ));
            }
            let mut meta: Vec<String> = Vec::new();
            if agent.rss_kb > 0 {
                meta.push(format!("{} mem", human_mem(agent.rss_kb)));
            }
            if agent.started > 0 && now > agent.started {
                meta.push(format!("up {}", human_uptime(now - agent.started)));
            }
            if !agent.cmd.is_empty() {
                meta.push(fit(
                    agent.cmd.replace('\n', " "),
                    (area.width as usize).saturating_sub(11 + 14),
                ));
            }
            if !meta.is_empty() {
                lines.push((
                    None,
                    Line::from(vec![
                        Span::styled(indent, style(c.muted)),
                        Span::styled("info ", key_style),
                        Span::styled(
                            fit(meta.join(" · "), (area.width as usize).saturating_sub(11)),
                            style(c.muted),
                        ),
                    ]),
                ));
            }
        }
    }

    lines.push((None, Line::from("")));
    lines.push((
        None,
        Line::from(Span::styled(" public urls", bold(c.accent))),
    ));
    for row in &url_rows {
        let i = index;
        index += 1;
        let selected = i == app.list_selected;
        let bar = Span::styled(
            if selected { " ▏" } else { "  " },
            bold(if selected { c.accent } else { c.muted }),
        );
        let line = if has_urls {
            let chip = "[ copy ]";
            let url_w = (area.width as usize).saturating_sub(5 + chip.chars().count());
            let shown = fit(row.value.clone(), url_w);
            let pad = url_w.saturating_sub(shown.chars().count()) + 1;
            let chip_st = if selected {
                Style::new()
                    .bg(c.accent)
                    .fg(c.background)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().bg(c.panel).fg(c.foreground)
            };
            Line::from(vec![
                bar,
                Span::styled(
                    shown,
                    if selected {
                        bold(c.accent)
                    } else {
                        style(c.accent)
                    },
                ),
                Span::styled(" ".repeat(pad), style(c.muted)),
                Span::styled(chip, chip_st),
            ])
        } else {
            Line::from(vec![
                bar,
                Span::styled(
                    row.value.clone(),
                    style(c.muted).add_modifier(Modifier::ITALIC),
                ),
            ])
        };
        lines.push((Some(i), line));
    }

    lines.push((None, Line::from("")));
    lines.push((None, Line::from(Span::styled(" actions", bold(c.accent)))));
    for row in &action_rows {
        let i = index;
        index += 1;
        let selected = i == app.list_selected;
        let chip = format!("[ {} ]", row.label);
        let st = if selected {
            Style::new()
                .bg(c.accent)
                .fg(c.background)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().bg(c.panel).fg(c.foreground)
        };
        lines.push((
            Some(i),
            Line::from(vec![
                Span::styled("  ", style(c.muted)),
                Span::styled(chip, st),
            ]),
        ));
    }

    let height = body.height as usize;
    if height == 0 {
        app.list_scroll = 0;
        return;
    }
    if app.follow_selection {
        let selected_line = lines
            .iter()
            .position(|(i, _)| *i == Some(app.list_selected))
            .unwrap_or(0);
        // Keep the inline detail lines that follow the selected agent visible.
        let mut selected_end = selected_line;
        for (i, _) in lines.iter().enumerate().skip(selected_line + 1) {
            if lines[i].0.is_some() {
                break;
            }
            selected_end = i;
        }
        if selected_line < app.list_scroll {
            app.list_scroll = selected_line;
        }
        if selected_end >= app.list_scroll + height {
            app.list_scroll = selected_end + 1 - height;
        }
    }
    app.list_scroll = app.list_scroll.min(lines.len().saturating_sub(height));

    app.row_rects.clear();
    for (offset, (row_index, line)) in lines.iter().skip(app.list_scroll).take(height).enumerate() {
        let rect = Rect::new(body.x, body.y + offset as u16, body.width, 1);
        f.render_widget(Paragraph::new(line.clone()), rect);
        if let Some(i) = row_index {
            app.row_rects.push((*i, rect));
        }
    }
}

/// Logs — pinned header + toolbar (level dropdown, search, live follow) and a
/// bottom-anchored, level-coloured log viewer. Scrolling up pauses follow.
fn log_matches(line: &str, level: &str, pattern_lower: &str) -> bool {
    (level == "ALL" || line.contains(level))
        && (pattern_lower.is_empty() || line.to_lowercase().contains(pattern_lower))
}

fn render_logs(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let level = ["ALL", "INFO", "WARN", "ERROR"][app.log_level];
    let pattern = app.log_pattern.to_lowercase();
    let filtered: Vec<String> = app
        .log_lines
        .iter()
        .filter(|l| log_matches(l, level, &pattern))
        .cloned()
        .collect();
    let total = filtered.len();
    app.row_count = 3;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count - 1;
    }

    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(area);

    // ---- pinned header ----
    let count_text = format!("   {} line{}", total, if total == 1 { "" } else { "s" });
    let mut header = vec![
        Span::styled(" Logs", bold(c.accent)),
        Span::styled(count_text.clone(), bold(c.foreground)),
    ];
    let left_len = 5 + count_text.chars().count();
    let right = if app.list_scroll > 0 {
        format!("↑ {} scrolled · End: bottom ", app.list_scroll)
    } else if app.log_follow {
        format!("{} live ", app.icon("online"))
    } else {
        "paused ".to_string()
    };
    if (area.width as usize) > left_len + right.chars().count() {
        let pad = (area.width as usize) - left_len - right.chars().count();
        header.push(Span::styled(" ".repeat(pad), style(c.muted)));
        let st = if app.list_scroll > 0 {
            bold(c.accent)
        } else if app.log_follow {
            bold(c.success)
        } else {
            bold(c.muted)
        };
        header.push(Span::styled(right, st));
    }
    f.render_widget(Paragraph::new(Line::from(header)), parts[0]);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(area.width.saturating_sub(1) as usize),
            style(c.muted),
        ))),
        parts[1],
    );

    // ---- pinned toolbar ----
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut chips: Vec<(usize, Rect)> = Vec::new();
    let mut x = parts[2].x;
    let max_x = parts[2].x.saturating_add(parts[2].width);
    let y = parts[2].y;
    let chip_style = |selected: bool| {
        if selected {
            Style::new()
                .bg(c.accent)
                .fg(c.background)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().bg(c.panel).fg(c.foreground)
        }
    };

    // level dropdown
    let label = " level ";
    spans.push(Span::styled(label, style(c.muted)));
    x = x.saturating_add(label.chars().count() as u16);
    let chip = format!("[ {} ▾ ]", ["ALL", "INFO", "WARN", "ERROR"][app.log_level]);
    let w = chip.chars().count() as u16;
    if x.saturating_add(w) <= max_x {
        spans.push(Span::styled(chip, chip_style(app.list_selected == 0)));
        chips.push((0, Rect::new(x, y, w, 1)));
    }
    x = x.saturating_add(w).saturating_add(2);

    // search
    let label = " search ";
    spans.push(Span::styled(label, style(c.muted)));
    x = x.saturating_add(label.chars().count() as u16);
    let chip = if app.input == InputTarget::Search {
        format!(
            "[ {} ]",
            cursor_chip(&app.edit_buffer, app.input_cursor, 18)
        )
    } else if app.log_pattern.is_empty() {
        "[ none ]".to_string()
    } else {
        format!("[ {} ]", fit(app.log_pattern.clone(), 18))
    };
    let w = chip.chars().count() as u16;
    if x.saturating_add(w) <= max_x {
        spans.push(Span::styled(chip, chip_style(app.list_selected == 1)));
        chips.push((1, Rect::new(x, y, w, 1)));
    }
    x = x.saturating_add(w).saturating_add(2);

    // follow toggle
    let label = " follow ";
    spans.push(Span::styled(label, style(c.muted)));
    x = x.saturating_add(label.chars().count() as u16);
    let chip = format!("[ {} ]", if app.log_follow { "on" } else { "paused" });
    let w = chip.chars().count() as u16;
    if x.saturating_add(w) <= max_x {
        let st = if app.list_selected == 2 {
            chip_style(true)
        } else {
            Style::new()
                .bg(c.panel)
                .fg(if app.log_follow { c.success } else { c.muted })
        };
        spans.push(Span::styled(chip, st));
        chips.push((2, Rect::new(x, y, w, 1)));
    }
    f.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::new().bg(c.surface)),
        parts[2],
    );

    // ---- output (bottom-anchored) ----
    let out = parts[3];
    let height = out.height as usize;
    if height > 0 {
        if filtered.is_empty() {
            let msg = if app.log_lines.is_empty() {
                " no log lines yet — start the server to see output"
            } else {
                " no lines match this filter"
            };
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    msg,
                    style(c.muted).add_modifier(Modifier::ITALIC),
                ))),
                out,
            );
        } else {
            if app.log_follow {
                app.list_scroll = 0;
            }
            let max_scroll = filtered.len().saturating_sub(height);
            if app.list_scroll > max_scroll {
                app.list_scroll = max_scroll;
            }
            let end = filtered.len() - app.list_scroll;
            let start = end.saturating_sub(height);
            let visible: Vec<Line> = filtered[start..end]
                .iter()
                .map(|l| {
                    Line::from(vec![
                        Span::styled(" ", style(c.muted)),
                        Span::styled(l.clone(), console_line_style(l, c)),
                    ])
                })
                .collect();
            let pad = height - visible.len();
            let mut lines: Vec<Line> = Vec::with_capacity(height);
            for _ in 0..pad {
                lines.push(Line::from(""));
            }
            lines.extend(visible);
            f.render_widget(Paragraph::new(lines), out);
        }
    }

    app.row_rects.clear();
    for chip in chips {
        app.row_rects.push(chip);
    }
}

/// Pinned switch at the top of Properties: reveals the less-known settings
/// inline without leaving the tab.
/// Toast tone follows the message: failures red, cautions amber, the rest green.
fn toast_color(text: &str, c: &Colors) -> Color {
    let low = text.to_ascii_lowercase();
    if low.starts_with("error") || low.contains("failed") {
        c.error
    } else if low.contains("deferred")
        || low.contains("skipped")
        || low.starts_with("stop the server")
        || low.starts_with("fix ")
        || low.contains("no connection")
    {
        c.warning
    } else {
        c.success
    }
}

fn sel_bar(c: &Colors, selected: bool) -> Span<'static> {
    Span::styled(
        if selected { " ▏" } else { "  " },
        bold(if selected { c.accent } else { c.muted }),
    )
}

/// Chips for actions that cannot run yet: visible, but plainly inactive.
fn action_chip_style(c: &Colors, selected: bool, row: &Row) -> Style {
    if row.action.is_none() {
        Style::new().fg(c.muted)
    } else if row.tone == Tone::Primary && !selected {
        Style::new()
            .bg(c.panel)
            .fg(c.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        chip_style(c, selected)
    }
}

fn chip_style(c: &Colors, selected: bool) -> Style {
    if selected {
        Style::new()
            .bg(c.accent)
            .fg(c.background)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new().bg(c.panel).fg(c.foreground)
    }
}

fn render_divider(f: &mut Frame, area: Rect, c: &Colors) {
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(area.width.saturating_sub(1) as usize),
            style(c.muted),
        ))),
        area,
    );
}

/// Pinned page header (title + stats + optional right-aligned hint), divider
/// below, returns the remaining scrollable area.
fn page_header(
    f: &mut Frame,
    area: Rect,
    c: &Colors,
    left: Vec<Span<'static>>,
    right: Option<(String, Style)>,
) -> Rect {
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(area);
    let mut header = left;
    if let Some((text, st)) = right {
        let used: usize = header.iter().map(|s| s.content.chars().count()).sum();
        let w = area.width as usize;
        let rw = text.chars().count();
        if used + rw + 1 < w {
            header.push(Span::styled(" ".repeat(w - used - rw), style(c.muted)));
            header.push(Span::styled(text, st));
        }
    }
    // Never let a long header spill past the content area: cut the last span
    // with an ellipsis instead of letting the terminal clip it mid-word.
    let header = clip_spans(header, area.width as usize);
    f.render_widget(Paragraph::new(Line::from(header)), parts[0]);
    render_divider(f, parts[1], c);
    parts[2]
}

/// Keep at most `width` cells of styled spans, ending the cut span with `…`.
fn clip_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let mut budget = width;
    let mut out = Vec::new();
    for span in spans {
        if budget == 0 {
            break;
        }
        let len = span.content.chars().count();
        if len <= budget {
            budget -= len;
            out.push(span);
        } else {
            let text: String = span
                .content
                .chars()
                .take(budget.saturating_sub(1))
                .collect();
            if budget > 0 {
                out.push(Span::styled(format!("{}…", text), span.style));
            }
            budget = 0;
        }
    }
    out
}

/// Render pre-built lines with selection-following scroll, clamping, and
/// clickable row rectangles for every indexed line.
fn paint_lines(
    f: &mut Frame,
    app: &mut App,
    area: Rect,
    lines: Vec<(Option<usize>, Line<'static>)>,
) {
    let height = area.height as usize;
    app.row_rects.clear();
    if height == 0 {
        app.list_scroll = 0;
        return;
    }
    if app.follow_selection {
        let selected_line = lines
            .iter()
            .position(|(i, _)| *i == Some(app.list_selected))
            .unwrap_or(0);
        if selected_line < app.list_scroll {
            app.list_scroll = selected_line;
        } else if selected_line >= app.list_scroll + height {
            app.list_scroll = selected_line + 1 - height;
        }
    }
    app.list_scroll = app.list_scroll.min(lines.len().saturating_sub(height));
    for (offset, (row_index, line)) in lines.iter().skip(app.list_scroll).take(height).enumerate() {
        let rect = Rect::new(area.x, area.y + offset as u16, area.width, 1);
        f.render_widget(Paragraph::new(line.clone()), rect);
        if let Some(i) = row_index {
            app.row_rects.push((*i, rect));
        }
    }
}

/// Build the minimal form/list lines shared by Properties, Settings and Setup.
fn form_lines(
    sections: &[Section],
    selected: usize,
    width: usize,
    c: &Colors,
) -> (Vec<(Option<usize>, Line<'static>)>, usize) {
    let label_w = (width / 3).clamp(14, 32);
    let value_w = width.saturating_sub(label_w + 6);
    let mut lines: Vec<(Option<usize>, Line<'static>)> = Vec::new();
    let mut index = 0usize;
    for section in sections {
        let title = section.title.to_lowercase();
        let rule = width.saturating_sub(title.chars().count() + 3);
        let mut heading = vec![Span::styled(format!(" {}", title), bold(c.muted))];
        if rule > 4 {
            heading.push(Span::styled(" ", style(c.muted)));
            heading.push(Span::styled("─".repeat(rule - 1), style(c.panel)));
        }
        lines.push((None, Line::from(heading)));
        if section.title == "ACTIONS" {
            for row in &section.rows {
                let i = index;
                index += 1;
                let sel = i == selected;
                lines.push((
                    Some(i),
                    Line::from(vec![
                        Span::styled("  ", style(c.muted)),
                        Span::styled(format!("[ {} ]", row.value), action_chip_style(c, sel, row)),
                    ]),
                ));
            }
        } else if section.rows.iter().all(|r| r.label.is_empty()) {
            for row in &section.rows {
                let i = index;
                index += 1;
                let sel = i == selected;
                let value_style = match (sel, row.tone) {
                    (true, Tone::Normal) => bold(c.accent),
                    (true, tone) => tone.style(c).add_modifier(Modifier::BOLD),
                    (false, tone) => tone.style(c),
                };
                lines.push((
                    Some(i),
                    Line::from(vec![
                        sel_bar(c, sel),
                        Span::styled(fit(row.value.clone(), width.saturating_sub(3)), value_style),
                    ]),
                ));
            }
        } else {
            for row in &section.rows {
                let i = index;
                index += 1;
                let sel = i == selected;
                let value = fit(
                    row.value.clone(),
                    value_w.saturating_sub(if row.dropdown { 3 } else { 0 }),
                );
                let padded = format!("{:>width$}", value, width = value_w);
                let value_style = match (sel, row.tone) {
                    (true, Tone::Normal) => bold(c.accent),
                    (true, tone) => tone.style(c).add_modifier(Modifier::BOLD),
                    (false, tone) => tone.style(c),
                };
                let mut spans = vec![
                    sel_bar(c, sel),
                    Span::styled(
                        format!(" {:<label_w$}", fit(row.label.clone(), label_w)),
                        if sel {
                            bold(c.foreground)
                        } else {
                            style(c.muted)
                        },
                    ),
                    Span::styled(padded, value_style),
                ];
                if row.dropdown {
                    spans.push(Span::styled(
                        " ▾",
                        bold(if sel { c.accent } else { c.muted }),
                    ));
                }
                lines.push((Some(i), Line::from(spans)));
            }
        }
        if !std::ptr::eq(section, sections.last().unwrap()) {
            lines.push((None, Line::from("")));
        }
    }
    (lines, index)
}

/// Shared pinned switch for pages with a Basic/Advanced split. Drawn right
/// below the page header so the control sits in the same place on every page.
fn render_advanced_switch(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let on = app.is_advanced(app.view);
    let (mark, state, state_color) = if on {
        ("[x]", "on", c.success)
    } else {
        ("[ ]", "off", c.muted)
    };
    let mut spans = vec![
        Span::styled(" advanced", bold(c.accent)),
        Span::styled(format!("   {} {}", mark, state), bold(state_color)),
    ];
    if area.width >= 40 {
        spans.push(Span::styled(
            if on {
                "   showing all".to_string()
            } else {
                "   showing basic".to_string()
            },
            style(c.muted),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
    app.advanced_rect = Some(area);
}

/// Standard scrollable form page: pinned header, optional Basic/Advanced
/// switch, then the shared form rows. Every form page uses this so spacing,
/// selection and scrolling stay identical.
fn render_form_page(
    f: &mut Frame,
    app: &mut App,
    area: Rect,
    c: &Colors,
    header: Vec<Span<'static>>,
    right: Option<(String, Style)>,
) {
    let body = page_header(f, area, c, header, right);
    let body = if supports_advanced(app.view) {
        let parts = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(body);
        render_advanced_switch(f, app, parts[0], c);
        parts[1]
    } else {
        body
    };
    let sections = app.sections();
    let (lines, index) = form_lines(&sections, app.list_selected, area.width as usize, c);
    app.row_count = index;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }
    paint_lines(f, app, body, lines);
}

/// Backups — pinned header, action chips pinned under it, and the backup list
/// with age/size metadata. Selecting a row restores it.
fn render_backups(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let backups = app.snapshot.backups.clone();
    let keep = app.cfg().backup_keep;
    let total_bytes: u64 = backups.iter().map(|b| b.size).sum();
    let sections = app.sections();
    let action_rows: Vec<Row> = sections.first().map(|s| s.rows.clone()).unwrap_or_default();
    let backup_rows: Vec<Row> = sections.get(1).map(|s| s.rows.clone()).unwrap_or_default();
    let storage_rows: Vec<Row> = sections.get(2).map(|s| s.rows.clone()).unwrap_or_default();
    let has_backups = !backups.is_empty();

    let mut header = vec![
        Span::styled(" Backups", bold(c.accent)),
        Span::styled(format!("   {} saved", backups.len()), bold(c.foreground)),
    ];
    if has_backups {
        header.push(Span::styled(
            format!("   ·   {}", backups::human_size(total_bytes)),
            style(c.muted),
        ));
    }
    let body = page_header(
        f,
        area,
        c,
        header,
        Some((format!("keep {} ", keep), bold(c.muted))),
    );
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(body);
    render_advanced_switch(f, app, parts[0], c);
    let toolbar = parts[1];
    let list_area = parts[2];

    let mut lines: Vec<(Option<usize>, Line<'static>)> =
        vec![(None, Line::from(Span::styled(" backups", bold(c.accent))))];
    if has_backups {
        for (idx, row) in backup_rows.iter().enumerate() {
            let i = action_rows.len() + idx;
            let selected = i == app.list_selected;
            let age = backups
                .get(idx)
                .and_then(|b| backup_age(&b.created))
                .map(|a| format!(" · {}", a))
                .unwrap_or_default();
            let detail = format!("{}{}", row.value, age);
            let label = fit(row.label.clone(), (area.width as usize / 2).max(12));
            let detail_w = (area.width as usize).saturating_sub(label.chars().count() + 9);
            lines.push((
                Some(i),
                Line::from(vec![
                    sel_bar(c, selected),
                    Span::styled(
                        label,
                        if selected {
                            bold(c.foreground)
                        } else {
                            style(c.foreground)
                        },
                    ),
                    Span::styled("   ", style(c.muted)),
                    Span::styled(
                        fit(detail, detail_w.max(12)),
                        if selected {
                            bold(c.accent)
                        } else {
                            style(c.muted)
                        },
                    ),
                ]),
            ));
        }
    } else {
        lines.push((
            None,
            Line::from(Span::styled(
                "   no backups yet — press c or choose new backup",
                style(c.muted).add_modifier(Modifier::ITALIC),
            )),
        ));
    }

    let mut index = action_rows.len() + backup_rows.len();
    if !storage_rows.is_empty() {
        lines.push((None, Line::from("")));
        lines.push((None, Line::from(Span::styled(" storage", bold(c.accent)))));
        let label_w = (list_area.width as usize / 3).clamp(14, 32);
        for row in &storage_rows {
            let i = index;
            index += 1;
            let selected = i == app.list_selected;
            let value = fit(
                row.value.clone(),
                (list_area.width as usize).saturating_sub(label_w + 8),
            );
            let value_style = match (selected, row.tone) {
                (true, Tone::Normal) => bold(c.accent),
                (true, tone) => tone.style(c).add_modifier(Modifier::BOLD),
                (false, tone) => tone.style(c),
            };
            let mut spans = vec![
                sel_bar(c, selected),
                Span::styled(
                    format!(" {:<label_w$}", fit(row.label.clone(), label_w)),
                    if selected {
                        bold(c.foreground)
                    } else {
                        style(c.muted)
                    },
                ),
                Span::styled(value, value_style),
            ];
            if row.dropdown {
                spans.push(Span::styled(
                    " ▾",
                    bold(if selected { c.accent } else { c.muted }),
                ));
            }
            lines.push((Some(i), Line::from(spans)));
        }
    }

    app.row_count = if storage_rows.is_empty() {
        action_rows.len() + if has_backups { backup_rows.len() } else { 0 }
    } else {
        index
    };
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }
    if app.list_selected >= action_rows.len()
        && app.list_selected < action_rows.len() + backup_rows.len()
        && let Some(backup) = backups.get(app.list_selected - action_rows.len())
    {
        app.selected_backup = Some(backup.name.clone());
    }
    paint_lines(f, app, list_area, lines);

    // Pinned action chips; painted last so their rects are kept.
    let mut spans: Vec<Span<'static>> = vec![Span::styled("  ", style(c.muted))];
    let mut x = toolbar.x + 2;
    for (i, row) in action_rows.iter().enumerate() {
        let chip = format!("[ {} ]", row.value);
        let w = chip.chars().count() as u16;
        spans.push(Span::styled(
            chip,
            action_chip_style(c, i == app.list_selected, row),
        ));
        spans.push(Span::styled("  ", style(c.muted)));
        app.row_rects.push((i, Rect::new(x, toolbar.y, w, 1)));
        x = x.saturating_add(w + 2);
    }
    f.render_widget(Paragraph::new(Line::from(spans)), toolbar);
}

/// Mods — pinned header with count and total size, then the installed jar list
/// with extracted versions, or a calm empty state.
fn render_mods(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let (total, enabled, size, pack, dupes) = {
        let scan = &app.mod_scan;
        (
            scan.mods.len(),
            scan.enabled(),
            scan.mods.iter().map(|m| m.size).sum::<u64>(),
            app.modpack.as_ref().map(|p| p.name.clone()),
            scan.duplicate_groups().len(),
        )
    };
    let mut header = vec![
        Span::styled(" Mods", bold(c.accent)),
        Span::styled(
            format!("   {} enabled / {} installed", enabled, total),
            bold(c.foreground),
        ),
        Span::styled(
            format!("   ·   {}", backups::human_size(size)),
            style(c.muted),
        ),
    ];
    if let Some(pack) = pack {
        header.push(Span::styled(format!("   ·   {}", pack), style(c.muted)));
    }
    if !app.mod_search.trim().is_empty() {
        header.push(Span::styled(
            format!(
                "   ·   {} matching '{}'",
                app.mod_filter.indices().len(),
                app.mod_search.trim()
            ),
            style(c.muted),
        ));
    }
    let right = if dupes == 0 {
        "mods/ ".to_string()
    } else {
        format!("{} duplicate(s) · mods/ ", dupes)
    };
    let body = page_header(f, area, c, header, Some((right, bold(c.muted))));
    // Advanced switch, then the search chip, both pinned above the list.
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(body);
    render_advanced_switch(f, app, parts[0], c);
    let icon = app.icon("search");
    let (text, active) = if app.input == InputTarget::ModSearch {
        (
            format!(
                "[ {} {} ]",
                icon,
                cursor_chip(&app.edit_buffer, app.input_cursor, 18)
            ),
            true,
        )
    } else if app.mod_search.trim().is_empty() {
        (format!("[ {} search mods ]", icon), false)
    } else {
        (format!("[ {} {} ]", icon, app.mod_search.trim()), false)
    };
    f.render_widget(Paragraph::new(text).style(chip_style(c, active)), parts[1]);
    app.mod_search_rect = Some(parts[1]);
    let sections = app.sections();
    let (lines, index) = form_lines(&sections, app.list_selected, parts[2].width as usize, c);
    app.row_count = index;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }
    paint_lines(f, app, parts[2], lines);
}

/// Properties — pinned header, pinned advanced switch, then the grouped
/// server.properties form with inline value dropdowns.
fn render_props(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let sections = app.sections();
    let keys = app.props.len();
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(area);
    let header = Line::from(vec![
        Span::styled(" Server Properties", bold(c.accent)),
        Span::styled(
            format!("   {} key{}", keys, if keys == 1 { "" } else { "s" }),
            bold(c.foreground),
        ),
    ]);
    f.render_widget(Paragraph::new(header), parts[0]);
    render_divider(f, parts[1], c);
    render_advanced_switch(f, app, parts[2], c);
    let (lines, index) = form_lines(&sections, app.list_selected, area.width as usize, c);
    app.row_count = index;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }
    paint_lines(f, app, parts[3], lines);
}

/// Doctor — pinned pass/fail header, check list with status glyphs, and a
/// clickable rerun chip.
fn render_doctor(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let checks = app.doctor.clone();
    let total = checks.len();
    let passed = checks.iter().filter(|(_, ok, _)| *ok).count();
    let state = if total == 0 {
        ("no checks".to_string(), bold(c.muted))
    } else if passed == total {
        (format!("{}/{} passed", passed, total), bold(c.success))
    } else {
        (
            format!(
                "{}/{} passed   ·   {} failed",
                passed,
                total,
                total - passed
            ),
            bold(c.error),
        )
    };
    let body = page_header(
        f,
        area,
        c,
        vec![
            Span::styled(" Doctor", bold(c.accent)),
            Span::styled(format!("   {}", state.0), state.1),
        ],
        Some(("r: rerun ".into(), bold(c.muted))),
    );
    let sections = app.sections();
    let action_rows: Vec<Row> = sections.last().map(|s| s.rows.clone()).unwrap_or_default();
    let mut lines: Vec<(Option<usize>, Line<'static>)> =
        vec![(None, Line::from(Span::styled(" checks", bold(c.accent))))];
    if checks.is_empty() {
        lines.push((
            None,
            Line::from(Span::styled(
                "   no checks yet",
                style(c.muted).add_modifier(Modifier::ITALIC),
            )),
        ));
    }
    let name_w = (area.width as usize / 3).clamp(10, 22);
    let detail_w = (area.width as usize).saturating_sub(name_w + 10);
    for (i, (name, ok, detail)) in checks.iter().enumerate() {
        let selected = i == app.list_selected;
        let shown = fit(name.clone(), name_w);
        let pad = name_w.saturating_sub(shown.chars().count());
        lines.push((
            Some(i),
            Line::from(vec![
                sel_bar(c, selected),
                Span::styled(
                    format!("{} ", app.icon(if *ok { "check" } else { "close" })),
                    bold(if *ok { c.success } else { c.error }),
                ),
                Span::styled(
                    format!("{}{}", shown, " ".repeat(pad)),
                    if selected {
                        bold(c.foreground)
                    } else {
                        style(c.foreground)
                    },
                ),
                Span::styled("   ", style(c.muted)),
                Span::styled(
                    fit(detail.clone(), detail_w),
                    if selected {
                        bold(c.accent)
                    } else {
                        style(c.muted)
                    },
                ),
            ]),
        ));
    }
    lines.push((None, Line::from("")));
    lines.push((None, Line::from(Span::styled(" actions", bold(c.accent)))));
    let mut index = total;
    for row in &action_rows {
        let i = index;
        index += 1;
        let selected = i == app.list_selected;
        lines.push((
            Some(i),
            Line::from(vec![
                Span::styled("  ", style(c.muted)),
                Span::styled(format!("[ {} ]", row.value), chip_style(c, selected)),
            ]),
        ));
    }
    app.row_count = index;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }
    paint_lines(f, app, body, lines);
}

/// Crash analyzer — pinned header with finding count and the analysis rows.
fn render_crash(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let confirmed = app
        .crash_findings
        .iter()
        .filter(|f| f.confidence == crash::Confidence::Confirmed)
        .count();
    let state = if app.crash_findings.is_empty() {
        ("no known causes".to_string(), bold(c.success))
    } else if confirmed > 0 {
        (
            format!(
                "{} confirmed · {} suspected",
                confirmed,
                app.crash_findings.len() - confirmed
            ),
            bold(c.error),
        )
    } else {
        (
            format!("{} suspected", app.crash_findings.len()),
            bold(c.accent),
        )
    };
    render_form_page(
        f,
        app,
        area,
        c,
        vec![
            Span::styled(" Crash", bold(c.accent)),
            Span::styled(format!("   {}", state.0), state.1),
        ],
        Some(("r: analyze ".into(), bold(c.muted))),
    );
}

/// World inspection — pinned header with world size and the report sections.
fn render_world(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let report = app
        .world_report
        .clone()
        .unwrap_or_else(|| world::inspect(&app.cfg()));
    let state = if report.world_exists {
        format!(
            "{}  ·  {}",
            report.level,
            backups::human_size(report.total_bytes)
        )
    } else {
        format!("{} missing", report.level)
    };
    render_form_page(
        f,
        app,
        area,
        c,
        vec![
            Span::styled(" World", bold(c.accent)),
            Span::styled(format!("   {}", state), bold(c.foreground)),
        ],
        Some(("r: rescan ".into(), bold(c.muted))),
    );
}

/// Server installer — pinned header with preview state and the form sections.
fn render_install(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let (state, color) = match app.install_plan.as_ref() {
        Some(plan) if plan.can_install => ("ready to install".to_string(), bold(c.success)),
        Some(plan) if plan.resumable => (
            "interrupted install can be resumed".to_string(),
            bold(c.accent),
        ),
        _ => ("needs attention".to_string(), bold(c.accent)),
    };
    let version = if app.install_version.trim().is_empty() {
        "choose a version".to_string()
    } else {
        format!("{} {}", app.install_software.name(), app.install_version)
    };
    render_form_page(
        f,
        app,
        area,
        c,
        vec![
            Span::styled(" Install", bold(c.accent)),
            Span::styled(format!("   {}", version), style(c.foreground)),
            Span::styled(format!("   ·   {}", state), color),
        ],
        Some(("r: refresh ".into(), bold(c.muted))),
    );
}

/// World import — pinned header with import readiness and report sections.
fn render_import(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let (state, color) = if app.import_busy {
        ("importing…".to_string(), bold(c.accent))
    } else {
        match (&app.import_error, &app.import_plan) {
            (Some(err), _) => (format!("error: {}", fit(err.clone(), 44)), bold(c.error)),
            (_, Some(plan)) if plan.can_import => (
                format!(
                    "ready · {} file(s) · {}",
                    plan.total_files,
                    backups::human_size(plan.total_bytes)
                ),
                bold(c.success),
            ),
            (_, Some(plan)) => (
                format!("{} blocking issue(s)", plan.blocking.len()),
                bold(c.warning),
            ),
            _ if app.import_source.trim().is_empty() => {
                ("choose a source".to_string(), bold(c.muted))
            }
            _ if app.import_target.trim().is_empty() => {
                ("choose a destination".to_string(), bold(c.muted))
            }
            _ => ("scanning…".to_string(), bold(c.accent)),
        }
    };
    let kind = app.import_source_kind();
    let mut header = vec![
        Span::styled(" Import", bold(c.accent)),
        Span::styled(format!("   {}", state), color),
    ];
    if area.width >= 80 {
        header.push(Span::styled(format!("   ·   {}", kind), style(c.muted)));
    }
    render_form_page(
        f,
        app,
        area,
        c,
        header,
        Some(("r: rescan ".into(), bold(c.muted))),
    );
}

/// Safe server updates — pinned header with check state and update sections.
fn render_updates(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let (state, color) = if app.srv_update_checking {
        ("checking for updates…".to_string(), bold(c.accent))
    } else if let Some(plan) = &app.srv_update_plan {
        if plan.has_changes() {
            (
                format!(
                    "{} change(s) available · {} software · {} mod(s)",
                    plan.changes.len(),
                    plan.software_changes(),
                    plan.mod_changes()
                ),
                bold(c.accent),
            )
        } else {
            ("up to date".to_string(), bold(c.success))
        }
    } else {
        ("not checked yet".to_string(), bold(c.muted))
    };
    render_form_page(
        f,
        app,
        area,
        c,
        vec![
            Span::styled(" Updates", bold(c.accent)),
            Span::styled(format!("   {}", state), color),
        ],
        Some(("r: check ".into(), bold(c.muted))),
    );
}

/// Scheduled maintenance — pinned header with next task and form sections.
fn render_maintenance(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let now = schedule::now_secs();
    let (state, color) = match app.schedule.next_task() {
        Some((kind, at)) => (
            format!(
                "next: {} {}",
                kind.label().to_lowercase(),
                schedule::format_in(at.saturating_sub(now))
            ),
            bold(c.accent),
        ),
        None => ("all paused".to_string(), bold(c.muted)),
    };
    render_form_page(
        f,
        app,
        area,
        c,
        vec![
            Span::styled(" Maintenance", bold(c.accent)),
            Span::styled(format!("   {}", state), color),
        ],
        Some(("r: reload ".into(), bold(c.muted))),
    );
}

/// Settings — pinned header and grouped key/value form with inline value
/// dropdowns and action chips.
fn render_settings(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let path = Config::path().to_string_lossy().into_owned();
    render_form_page(
        f,
        app,
        area,
        c,
        vec![
            Span::styled(" App Settings", bold(c.accent)),
            Span::styled(format!("   {}", fit(path, 44)), style(c.muted)),
        ],
        Some(("saved automatically ".into(), bold(c.muted))),
    );
}

/// Setup — pinned header, quick-start guide and clickable action chips.
fn render_setup(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    render_form_page(
        f,
        app,
        area,
        c,
        vec![
            Span::styled(" Setup", bold(c.accent)),
            Span::styled("   quick start", bold(c.foreground)),
        ],
        Some(("a: autodetect ".into(), bold(c.muted))),
    );
}

fn render_dropdown(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let Some(options) = &app.dropdown else {
        app.dropdown_option_rects.clear();
        return;
    };
    let anchor = app
        .dropdown_anchor
        .unwrap_or(Rect::new(area.x + 4, area.y + 4, 1, 1));
    let width = 42.min(area.width.saturating_sub(4));
    let height = (options.len() + 2).min(10) as u16;
    let visible_rows = height.saturating_sub(2) as usize;
    let offset = if visible_rows > 0 && app.dropdown_index >= visible_rows {
        app.dropdown_index + 1 - visible_rows
    } else {
        0
    };
    let mut y = anchor.y.saturating_add(1);
    if y + height > area.y + area.height {
        y = area.y + area.height.saturating_sub(height + 1);
    }
    // Right-align the popup with the row so it sits under the value/chevron.
    let max_x = area.x + area.width.saturating_sub(width);
    let x = (anchor.x + anchor.width)
        .saturating_sub(width)
        .min(max_x)
        .max(area.x);
    let rect = Rect::new(x, y, width, height);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_style(style(c.accent))
            .style(Style::new().bg(c.panel)),
        rect,
    );
    app.dropdown_option_rects.clear();
    for (slot, option) in options.iter().enumerate().skip(offset).take(visible_rows) {
        let i = slot;
        let row = Rect::new(
            rect.x + 1,
            rect.y + 1 + (i - offset) as u16,
            rect.width.saturating_sub(2),
            1,
        );
        let selected = i == app.dropdown_index;
        app.dropdown_option_rects.push((option.clone(), row));
        f.render_widget(
            Paragraph::new(if selected {
                format!("▸ {}", option)
            } else {
                format!("  {}", option)
            })
            .style(if selected {
                Style::new()
                    .bg(c.accent)
                    .fg(c.background)
                    .add_modifier(Modifier::BOLD)
            } else {
                style(c.foreground)
            }),
            row,
        );
    }
}

const ICON_PREVIEW_PX: usize = 32;

/// Width, height and row-major 8-bit RGBA pixels.
type RgbaImage = (u32, u32, Vec<(u8, u8, u8, u8)>);

/// Decode a PNG into 8-bit RGBA pixels.
fn decode_png(path: &Path) -> Result<RgbaImage, String> {
    let file = std::io::BufReader::new(std::fs::File::open(path).map_err(|e| e.to_string())?);
    let mut decoder = png::Decoder::new(file);
    // Expand palettes/tRNS and strip 16-bit samples so the match below is 8-bit.
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; reader.output_buffer_size().ok_or("image is too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let data = &buf[..info.buffer_size()];
    let mut pixels = Vec::with_capacity((info.width as usize) * (info.height as usize));
    match info.color_type {
        png::ColorType::Grayscale => {
            for v in data {
                pixels.push((*v, *v, *v, 255));
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for p in data.as_chunks::<2>().0 {
                pixels.push((p[0], p[0], p[0], p[1]));
            }
        }
        png::ColorType::Rgb => {
            for p in data.as_chunks::<3>().0 {
                pixels.push((p[0], p[1], p[2], 255));
            }
        }
        png::ColorType::Rgba => {
            for p in data.as_chunks::<4>().0 {
                pixels.push((p[0], p[1], p[2], p[3]));
            }
        }
        png::ColorType::Indexed => return Err("indexed PNG was not expanded".into()),
    }
    Ok((info.width, info.height, pixels))
}

/// Box-filter RGBA pixels down (or nearest-neighbour up) to `dw`×`dh`.
fn scale_rgba(
    src: &[(u8, u8, u8, u8)],
    sw: u32,
    sh: u32,
    dw: u32,
    dh: u32,
) -> Vec<(u8, u8, u8, u8)> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity((dw * dh) as usize);
    for dy in 0..dh {
        let y0 = (dy as u64 * sh as u64 / dh as u64) as u32;
        let y1 = (((dy as u64 + 1) * sh as u64 / dh as u64) as u32)
            .max(y0 + 1)
            .min(sh);
        for dx in 0..dw {
            let x0 = (dx as u64 * sw as u64 / dw as u64) as u32;
            let x1 = (((dx as u64 + 1) * sw as u64 / dw as u64) as u32)
                .max(x0 + 1)
                .min(sw);
            let (mut r, mut g, mut b, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for y in y0..y1 {
                for x in x0..x1 {
                    if let Some(p) = src.get((y * sw + x) as usize) {
                        r += p.0 as u64;
                        g += p.1 as u64;
                        b += p.2 as u64;
                        a += p.3 as u64;
                        n += 1;
                    }
                }
            }
            let n = n.max(1);
            out.push(((r / n) as u8, (g / n) as u8, (b / n) as u8, (a / n) as u8));
        }
    }
    out
}

/// Neutral checkerboard shown when no server icon exists yet.
fn placeholder_icon_pixels(size: u32) -> Vec<(u8, u8, u8, u8)> {
    let mut out = Vec::with_capacity((size * size) as usize);
    for y in 0..size {
        for x in 0..size {
            let border = x < 2 || y < 2 || x >= size - 2 || y >= size - 2;
            let checker = ((x / 8) + (y / 8)) % 2 == 0;
            out.push(if border {
                (120, 120, 140, 255)
            } else if checker {
                (58, 58, 72, 255)
            } else {
                (44, 44, 56, 255)
            });
        }
    }
    out
}

fn load_icon_preview(path: &Path) -> IconPreview {
    let exists = path.is_file();
    if !exists {
        // Still draw something: an empty checkerboard preview.
        let placeholder = placeholder_icon_pixels(64);
        return IconPreview {
            exists: false,
            width: ICON_PREVIEW_PX,
            height: ICON_PREVIEW_PX,
            pixels: scale_rgba(
                &placeholder,
                64,
                64,
                ICON_PREVIEW_PX as u32,
                ICON_PREVIEW_PX as u32,
            ),
            source_size: None,
            error: None,
        };
    }
    match decode_png(path) {
        Ok((w, h, pixels)) => IconPreview {
            exists: true,
            width: ICON_PREVIEW_PX,
            height: ICON_PREVIEW_PX,
            pixels: scale_rgba(
                &pixels,
                w,
                h,
                ICON_PREVIEW_PX as u32,
                ICON_PREVIEW_PX as u32,
            ),
            source_size: Some((w, h)),
            error: None,
        },
        Err(error) => IconPreview {
            exists: true,
            width: 0,
            height: 0,
            pixels: Vec::new(),
            source_size: None,
            error: Some(error),
        },
    }
}

/// Copy a chosen PNG over server-icon.png. Returns its pixel dimensions.
fn copy_server_icon(source: &Path, dest: &Path) -> Result<(u32, u32), String> {
    let (w, h, _) = decode_png(source)?;
    std::fs::copy(source, dest).map_err(|e| e.to_string())?;
    Ok((w, h))
}

fn rgb_tuple(color: Color) -> (u8, u8, u8) {
    match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Black => (0, 0, 0),
        Color::White => (255, 255, 255),
        Color::Gray => (128, 128, 128),
        Color::DarkGray => (64, 64, 64),
        Color::Red => (255, 0, 0),
        Color::Green => (0, 255, 0),
        Color::Yellow => (255, 255, 0),
        Color::Blue => (0, 0, 255),
        Color::Magenta => (255, 0, 255),
        Color::Cyan => (0, 255, 255),
        _ => (30, 30, 40),
    }
}

fn blend_pixel(pixel: (u8, u8, u8, u8), bg: (u8, u8, u8)) -> Color {
    let alpha = pixel.3 as u32;
    let inv = 255 - alpha;
    let r = (pixel.0 as u32 * alpha + bg.0 as u32 * inv) / 255;
    let g = (pixel.1 as u32 * alpha + bg.1 as u32 * inv) / 255;
    let b = (pixel.2 as u32 * alpha + bg.2 as u32 * inv) / 255;
    Color::Rgb(r as u8, g as u8, b as u8)
}

fn render_icon_preview(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let Some(preview) = app.icon_preview.clone() else {
        app.icon_preview_rects.clear();
        return;
    };
    let has_pixels = !preview.pixels.is_empty() && preview.width > 0 && preview.height > 0;
    let image_rows = if has_pixels {
        preview.height.div_ceil(2)
    } else {
        2
    };
    let w = 38.min(area.width.saturating_sub(2)).max(1);
    let inner_h = image_rows as u16 + 3; // preview + info + actions + hint
    let h = (inner_h + 2)
        .min(area.height.saturating_sub(2).max(3))
        .min(area.height.max(1));
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let rect = Rect::new(x, y, w, h);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default()
            .title(" Server icon ")
            .borders(Borders::ALL)
            .border_style(style(c.accent))
            .style(Style::new().bg(c.panel)),
        rect,
    );
    let inner = Rect::new(
        rect.x + 1,
        rect.y + 1,
        rect.width.saturating_sub(2),
        rect.height.saturating_sub(2),
    );
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let bg = rgb_tuple(c.panel);
    let mut row = 0u16;
    let max_row = inner.height;
    let put = |f: &mut Frame, y_off: u16, line: Line<'static>, align: Option<Alignment>| {
        if y_off >= max_row {
            return;
        }
        let rect = Rect::new(inner.x, inner.y + y_off, inner.width, 1);
        let mut p = Paragraph::new(line);
        if let Some(a) = align {
            p = p.alignment(a);
        }
        f.render_widget(p, rect);
    };

    if has_pixels {
        let img_w = preview.width as u16;
        let pad = inner.width.saturating_sub(img_w) / 2;
        for cell_row in 0..image_rows {
            if row >= max_row {
                break;
            }
            let mut spans: Vec<Span<'static>> = Vec::new();
            if pad > 0 {
                spans.push(Span::styled(
                    " ".repeat(pad as usize),
                    Style::new().bg(c.panel),
                ));
            }
            for col in 0..preview.width {
                let top_idx = cell_row * 2 * preview.width + col;
                let bot_idx = (cell_row * 2 + 1) * preview.width + col;
                let top = preview.pixels.get(top_idx).copied().unwrap_or((0, 0, 0, 0));
                let top_c = blend_pixel(top, bg);
                let bot_c = preview
                    .pixels
                    .get(bot_idx)
                    .map(|p| blend_pixel(*p, bg))
                    .unwrap_or(c.panel);
                spans.push(Span::styled("▀", Style::new().fg(top_c).bg(bot_c)));
            }
            put(f, row, Line::from(spans), None);
            row += 1;
        }
    } else if let Some(err) = &preview.error {
        put(
            f,
            row,
            Line::from(Span::styled(
                format!(
                    " could not preview: {}",
                    fit(err.clone(), (inner.width as usize).saturating_sub(20))
                ),
                style(c.error),
            )),
            Some(Alignment::Center),
        );
        row += 1;
        put(
            f,
            row,
            Line::from(Span::styled(
                "server-icon.png",
                style(c.muted).add_modifier(Modifier::ITALIC),
            )),
            Some(Alignment::Center),
        );
        row += 1;
    } else {
        put(
            f,
            row,
            Line::from(Span::styled(
                "no server-icon.png in the server folder",
                style(c.muted).add_modifier(Modifier::ITALIC),
            )),
            Some(Alignment::Center),
        );
        row += 1;
        put(
            f,
            row,
            Line::from(Span::styled(
                "add a 64×64 PNG named server-icon.png",
                style(c.muted),
            )),
            Some(Alignment::Center),
        );
        row += 1;
    }

    // Info line.
    if row < max_row {
        let info = if preview.exists {
            let dims = preview
                .source_size
                .map(|(w, h)| format!("  ·  {}×{}", w, h))
                .unwrap_or_default();
            format!("server-icon.png{}", dims)
        } else if preview.error.is_some() {
            "server-icon.png".to_string()
        } else {
            "no server-icon.png · choose file to add one".to_string()
        };
        put(
            f,
            row,
            Line::from(Span::styled(
                fit(info, inner.width as usize),
                style(c.muted),
            )),
            Some(Alignment::Center),
        );
        row += 1;
    }

    // Actions line with clickable chips.
    app.icon_preview_rects.clear();
    if row < max_row {
        let open_chip = "[ choose file ]";
        let close_chip = "[ close ]";
        let open_w = open_chip.chars().count() as u16;
        let close_w = close_chip.chars().count() as u16;
        let total = open_w + close_w + 2;
        let start = inner.x + inner.width.saturating_sub(total) / 2;
        let open_rect = Rect::new(start, inner.y + row, open_w, 1);
        let close_rect = Rect::new(start + open_w + 2, inner.y + row, close_w, 1);
        app.icon_preview_rects.push(("open", open_rect));
        app.icon_preview_rects.push(("close", close_rect));
        let spans = vec![
            Span::styled(
                open_chip,
                Style::new()
                    .bg(c.accent)
                    .fg(c.background)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ", Style::new().bg(c.panel)),
            Span::styled(close_chip, chip_style(c, false)),
        ];
        put(f, row, Line::from(spans), Some(Alignment::Center));
        row += 1;
    }
    // Hint line.
    if row < max_row {
        put(
            f,
            row,
            Line::from(Span::styled(
                "o / Enter: choose file   ·   Esc: close",
                style(c.muted),
            )),
            Some(Alignment::Center),
        );
    }
}

fn render_confirm(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let Some((question, _)) = &app.confirm else {
        return;
    };
    let w = 64.min(area.width.saturating_sub(4));
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + area.height.saturating_sub(6) / 2,
        w,
        6,
    );
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(question.clone())
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .block(
                Block::default()
                    .title(" Confirm ")
                    .borders(Borders::ALL)
                    .border_style(style(c.accent))
                    .style(Style::new().bg(c.panel)),
            ),
        rect,
    );
    let inner = Layout::vertical([Constraint::Min(2), Constraint::Length(1)]).split(rect);
    let buttons = Layout::horizontal([Constraint::Ratio(1, 2); 2]).split(inner[1]);
    app.confirm_rects.clear();
    let action = app
        .confirm
        .as_ref()
        .map(|(_, action)| action.as_str())
        .unwrap_or_default();
    let primary_bg = if confirm_is_destructive(action) {
        c.error
    } else {
        c.accent
    };
    for (label, yes, r, primary) in [
        ("Yes  (y)", true, buttons[0], true),
        ("No  (n)", false, buttons[1], false),
    ] {
        app.confirm_rects.push((if yes { "yes" } else { "no" }, r));
        f.render_widget(
            Paragraph::new(label)
                .alignment(Alignment::Center)
                .style(if primary {
                    Style::new()
                        .bg(primary_bg)
                        .fg(c.background)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::new().bg(c.surface).fg(c.foreground)
                }),
            r,
        );
    }
}

/// Deletions and restores overwrite data; everything else is a normal action.
fn confirm_is_destructive(action: &str) -> bool {
    action.starts_with("restore:")
        || action.starts_with("mod_delete")
        || action.starts_with("profile_delete")
        || action.starts_with("srv_update_rollback")
        || matches!(action, "force_stop" | "prune" | "reset")
}

/// What's-new dialog: scrollable release notes with Update/Close buttons.
fn render_update_notes(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let (version, notes, can_update, scroll) = match &app.update_notes {
        Some(m) => (m.version.clone(), m.notes.clone(), m.can_update, m.scroll),
        None => return,
    };
    let w = 72.min(area.width.saturating_sub(4)).max(24);
    let h = 20.min(area.height.saturating_sub(4)).max(7);
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    f.render_widget(Clear, rect);
    let block = Block::default()
        .title(format!(" What's new in v{} ", version))
        .borders(Borders::ALL)
        .border_style(style(c.accent))
        .style(Style::new().bg(c.panel));
    let inner = block.inner(rect);
    let rows = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).split(inner);
    let total = wrapped_lines(&notes, rows[0].width);
    let max_scroll = total.saturating_sub(rows[0].height as usize);
    let text = Paragraph::new(notes)
        .wrap(Wrap { trim: false })
        .scroll((scroll as u16, 0))
        .style(style(c.foreground));
    app.notes_max = max_scroll;
    if let Some(m) = &mut app.update_notes {
        m.scroll = m.scroll.min(max_scroll);
    }
    let block = if max_scroll > 0 {
        block.title_bottom(
            Line::from(format!(
                " {}/{} · ↑↓ scroll ",
                scroll.min(max_scroll),
                max_scroll
            ))
            .alignment(Alignment::Right)
            .style(style(c.muted)),
        )
    } else {
        block
    };
    f.render_widget(block, rect);
    f.render_widget(text, rows[0]);

    let buttons: Vec<(&str, &str, bool)> = if can_update {
        vec![
            ("Update  (u)", "update", true),
            ("Close  (Esc)", "close", false),
        ]
    } else {
        vec![("Close  (Esc)", "close", false)]
    };
    let chunks = Layout::horizontal(vec![
        Constraint::Ratio(1, buttons.len() as u32);
        buttons.len()
    ])
    .split(rows[1]);
    app.update_notes_rects.clear();
    for (i, (label, which, primary)) in buttons.iter().enumerate() {
        let r = chunks[i];
        app.update_notes_rects.push((*which, r));
        f.render_widget(
            Paragraph::new(*label)
                .alignment(Alignment::Center)
                .style(if *primary {
                    Style::new()
                        .bg(c.success)
                        .fg(c.background)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::new().bg(c.surface).fg(c.foreground)
                }),
            r,
        );
    }
}

const SETUP_TEXT: &str = "\
 1. Set the server folder: press 'a' to autodetect, or edit it in Settings.\n\
 2. In Settings (0), check Java, JVM flags and the server jar.\n\
 3. Start from Dashboard; Console sends commands via tmux or RCON.\n\
 4. Back up before updates; restore needs the server stopped.\n\
 5. Need a public address? Run playit/ngrok/cloudflared; Agents finds it.\n";

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;

    /// Temp server dir with 30 real property keys, so list tests don't
    /// depend on the machine's actual server.
    fn temp_server_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mcctl-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let text: String = PROP_META
            .iter()
            .take(30)
            .map(|(key, _, _)| format!("{}=1\n", key))
            .collect();
        std::fs::write(dir.join("server.properties"), text).unwrap();
        dir
    }

    #[test]
    fn crash_and_world_views_expose_findings_and_actions() {
        let dir = temp_server_dir("crash-world");
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(
            dir.join("logs/latest.log"),
            "java.lang.OutOfMemoryError: Java heap space\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("world/region")).unwrap();
        std::fs::write(dir.join("world/level.dat"), "lvl").unwrap();
        std::fs::write(dir.join("world/region/r.0.0.mca"), "region").unwrap();
        let mut app = App::new(Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        });
        app.goto(View::Dash);
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert_eq!(app.view, View::Crash);
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            rows.iter()
                .any(|r| r.label.contains("Out of memory") && r.label.contains("confirmed")),
            "{:?}",
            rows.iter().map(|r| &r.label).collect::<Vec<_>>()
        );
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("crash_export"))
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        assert_eq!(app.view, View::World);
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("world_scan"))
        );
        assert!(
            rows.iter()
                .any(|r| r.label == "level.dat" && r.value.starts_with("ok"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_and_import_views_expose_previews_and_actions() {
        let dir = temp_server_dir("install-import");
        let source = dir.join("existing-source");
        std::fs::create_dir_all(source.join("world/region")).unwrap();
        std::fs::create_dir_all(source.join("mods")).unwrap();
        std::fs::create_dir_all(source.join("logs")).unwrap();
        std::fs::write(source.join("server.properties"), "level-name=world\n").unwrap();
        std::fs::write(source.join("eula.txt"), "eula=true\n").unwrap();
        std::fs::write(source.join("paper-1.20.4-497.jar"), "jar").unwrap();
        std::fs::write(source.join("world/level.dat"), "level").unwrap();
        std::fs::write(source.join("world/region/r.0.0.mca"), "region").unwrap();
        std::fs::write(source.join("mods/foo.jar"), "mod").unwrap();
        std::fs::write(
            source.join("logs/latest.log"),
            "Starting minecraft server version 1.20.4\n",
        )
        .unwrap();

        let mut app = App::new(Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        });
        app.goto(View::Dash);
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        assert_eq!(app.view, View::Install);
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(rows.iter().any(|r| r.label == "Software"));
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("install_software"))
        );
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("install_run"))
        );
        assert!(
            !rows
                .iter()
                .any(|r| r.action.as_deref() == Some("install_cleanup")),
            "cleanup is an advanced control"
        );
        assert!(
            !rows.iter().any(|r| r.label == "Java"),
            "Java details are hidden in basic mode"
        );
        app.action("advanced_toggle");
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("install_cleanup"))
        );
        assert!(rows.iter().any(|r| r.label == "Java"));
        app.commit_field("install:version".into(), "1.20.4".into());
        app.commit_field(
            "install:target".into(),
            dir.join("installed").to_string_lossy().into_owned(),
        );
        let plan = app.install_plan.as_ref().expect("install plan");
        assert_eq!(plan.software, Software::Paper);
        assert_eq!(plan.java_required, 17);
        assert!(plan.steps.iter().any(|s| s.title == "download"));

        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert_eq!(app.view, View::Import);
        assert!(
            !app.is_advanced(View::Import),
            "advanced mode is remembered per page"
        );
        app.import_source = source.to_string_lossy().into_owned();
        app.import_target = dir.join("imported").to_string_lossy().into_owned();
        app.refresh_import_plan();
        let plan = app.import_plan.as_ref().expect("import plan");
        assert!(plan.can_import, "{:?}", plan.blocking);
        assert_eq!(plan.software, "Paper");
        assert_eq!(plan.mods, 1);
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            rows.iter()
                .any(|r| r.label == "Software" && r.value == "Paper")
        );
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("import_run"))
        );
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("import_pick_zip"))
        );
        let basic_titles: Vec<&str> = app.sections().iter().map(|s| s.title).collect();
        assert!(!basic_titles.contains(&"DIMENSIONS"));
        app.action("advanced_toggle");
        let advanced_titles: Vec<&str> = app.sections().iter().map(|s| s.title).collect();
        assert!(advanced_titles.contains(&"DIMENSIONS"));
        assert!(advanced_titles.contains(&"MISSING FILES"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn updates_and_maintenance_views_expose_plans_and_actions() {
        let dir = temp_server_dir("updates-maintenance");
        let mut app = App::new(Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        });
        app.goto(View::Dash);
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(app.view, View::Updates);
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("srv_update_check"))
        );
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("srv_update_test"))
        );
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("srv_update_apply"))
        );

        app.srv_update_plan = Some(server_update::UpdatePlan {
            server: server_update::SoftwareStatus {
                software: "Paper".into(),
                installed: "1.20.4".into(),
                latest: "1.21.1 (build 100)".into(),
                status: "update available".into(),
                available: true,
                note: String::new(),
            },
            mods: vec![server_update::ModStatus {
                file: "sodium-0.5.12.jar".into(),
                name: "Sodium".into(),
                installed: "0.5.12".into(),
                latest: Some("0.6.0".into()),
                status: "update available".into(),
                available: true,
                url: None,
                new_file: None,
            }],
            changes: vec![server_update::FileChange {
                kind: "software".into(),
                label: "Paper".into(),
                target: "paper.jar".into(),
                remove: Some("paper-1.20.4-497.jar".into()),
                url: "https://example.invalid/paper.jar".into(),
                from_version: "1.20.4".into(),
                to_version: "1.21.1 build 100".into(),
            }],
            errors: Vec::new(),
            checked: "2026-01-01 00:00".into(),
        });
        app.srv_update_backups = vec![server_update::UpdateBackup {
            name: "update-20260101-000000".into(),
            created: "2026-01-01 00:00:00".into(),
            changed: 2,
        }];
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            rows.iter()
                .any(|r| r.label.contains("Paper") && r.value.contains("1.21.1"))
        );
        assert!(
            !rows.iter().any(|r| r.label == "Sodium"),
            "per-mod detail is hidden in basic mode"
        );
        app.action("advanced_toggle");
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            rows.iter()
                .any(|r| r.label == "Sodium" && r.value.contains("0.6.0"))
        );
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("srv_update_rollback:update-20260101-000000"))
        );
        app.action("srv_update_apply");
        let (_, action) = app.confirm.clone().expect("apply confirmation");
        assert_eq!(action, "srv_update_apply_confirm");
        app.confirm = None;
        app.action("srv_update_rollback:update-20260101-000000");
        let (_, action) = app.confirm.clone().expect("rollback confirmation");
        assert_eq!(action, "srv_update_rollback:update-20260101-000000");
        app.confirm = None;

        app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        assert_eq!(app.view, View::Maintenance);
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("sched_run:backup"))
        );
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("sched_run:restart"))
        );
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("sched_run:cleanup"))
        );
        assert!(rows.iter().any(|r| r.label == "next task"));
        app.action("sched_interval:backup");
        assert!(app.dropdown.is_some());
        assert_eq!(
            app.dropdown_kind,
            DropKind::ScheduleInterval(schedule::Kind::Backup)
        );
        app.dropdown = None;
        app.dropdown_kind = DropKind::None;
        let basic: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            !basic
                .iter()
                .any(|r| r.action.as_deref() == Some("sched_warn"))
        );
        assert!(
            !basic
                .iter()
                .any(|r| r.action.as_deref() == Some("sched_policy"))
        );
        app.action("advanced_toggle");
        let adv: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            adv.iter()
                .any(|r| r.action.as_deref() == Some("sched_warn"))
        );
        app.action("sched_warn");
        assert_eq!(app.dropdown_kind, DropKind::ScheduleWarn);
        app.dropdown = None;
        app.dropdown_kind = DropKind::None;
        app.action("sched_policy");
        assert_eq!(app.dropdown_kind, DropKind::SchedulePolicy);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_view_guides_from_empty_to_ready() {
        let dir = temp_server_dir("import-states");
        let source = dir.join("source-server");
        std::fs::create_dir_all(source.join("world/region")).unwrap();
        std::fs::write(source.join("server.properties"), "level-name=world\n").unwrap();
        std::fs::write(source.join("eula.txt"), "eula=true\n").unwrap();
        std::fs::write(source.join("paper-1.20.4-497.jar"), "jar").unwrap();
        std::fs::write(source.join("world/level.dat"), "level").unwrap();
        std::fs::write(source.join("world/region/r.0.0.mca"), "region").unwrap();

        let mut app = App::new(Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        });
        app.goto(View::Import);
        let rows =
            |app: &App| -> Vec<Row> { app.sections().into_iter().flat_map(|s| s.rows).collect() };

        // Nothing chosen: instructions replace the preview, import is inert.
        let current = rows(&app);
        assert!(
            current
                .iter()
                .any(|r| r.value.contains("choose a server folder or ZIP archive"))
        );
        assert!(
            !current
                .iter()
                .any(|r| r.action.as_deref() == Some("import_run"))
        );

        // Source only: preview is scanned automatically, destination blocks.
        app.import_source = source.to_string_lossy().into_owned();
        app.refresh_import_plan();
        let current = rows(&app);
        assert!(
            current
                .iter()
                .any(|r| r.label == "Software" && r.value == "Paper")
        );
        assert!(
            current
                .iter()
                .any(|r| r.label == "Type" && r.value == "server folder")
        );
        assert!(
            !current
                .iter()
                .any(|r| r.action.as_deref() == Some("import_run"))
        );
        app.start_import();
        assert!(!app.import_busy, "import must not start while blocked");

        // Destination added: the primary import action becomes available.
        let target = dir.join("imported");
        app.commit_field(
            "import:target".into(),
            target.to_string_lossy().into_owned(),
        );
        let current = rows(&app);
        let import_row = current
            .iter()
            .find(|r| r.action.as_deref() == Some("import_run"))
            .expect("import action");
        assert_eq!(import_row.tone, Tone::Primary);

        // ZIP sources are labelled distinctly.
        app.import_source = dir.join("pack.zip").to_string_lossy().into_owned();
        let current = rows(&app);
        assert!(
            current
                .iter()
                .any(|r| r.label == "Type" && r.value == "ZIP archive")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Writes /tmp/mcctl-views-<WxH>.txt for every view, used by `make snapshot`
    /// to eyeball layout changes without a real terminal.
    #[test]
    #[ignore]
    fn dump_all_views() {
        let dir = temp_server_dir("dump-views");
        let mut app = App::new(Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        });
        let views = [
            View::Dash,
            View::Console,
            View::Players,
            View::Agents,
            View::Logs,
            View::Backups,
            View::Mods,
            View::Props,
            View::Doctor,
            View::Crash,
            View::World,
            View::Install,
            View::Import,
            View::Updates,
            View::Maintenance,
            View::Settings,
            View::Setup,
        ];
        for (w, h) in [(120, 36), (100, 30), (80, 24), (60, 16)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut out = String::new();
            for view in views {
                app.goto(view);
                terminal.draw(|f| render(f, &mut app)).unwrap();
                let buf = terminal.backend().buffer();
                out.push_str(&format!("\n===== {:?} =====\n", view));
                for y in 0..buf.area.height {
                    for x in 0..buf.area.width {
                        out.push_str(buf[(x, y)].symbol());
                    }
                    out.push('\n');
                }
            }
            std::fs::write(format!("/tmp/mcctl-views-{}x{}.txt", w, h), out).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_view_renders_in_every_theme_and_size() {
        let dir = temp_server_dir("theme-sweep");
        let mut app = App::new(Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        });
        let views = [
            View::Dash,
            View::Console,
            View::Players,
            View::Agents,
            View::Logs,
            View::Backups,
            View::Mods,
            View::Props,
            View::Doctor,
            View::Crash,
            View::World,
            View::Install,
            View::Import,
            View::Updates,
            View::Maintenance,
            View::Settings,
            View::Setup,
        ];
        // Every theme is checked on the busiest views...
        let busy = [View::Import, View::Updates, View::Maintenance];
        for theme in themes::names() {
            app.palette = theme.to_string();
            let mut terminal = Terminal::new(TestBackend::new(110, 32)).unwrap();
            for view in busy {
                app.goto(view);
                terminal.draw(|f| render(f, &mut app)).unwrap();
            }
        }
        // ...and every view at wide, medium and narrow sizes.
        let sizes = [(110, 32), (72, 20), (46, 10)];
        for theme in ["ansi-dark", "synthwave"] {
            app.palette = theme.to_string();
            for (w, h) in sizes {
                let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                for view in views {
                    app.goto(view);
                    terminal.draw(|f| render(f, &mut app)).unwrap();
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_available_is_shown_and_asks_first() {
        let mut app = App::new(Config::default());
        app.update = Some(UpdateInfo {
            version: "9.9.9".into(),
            tag: "v9.9.9".into(),
            asset_name: "mcctl-linux-x86_64.tar.gz".into(),
            asset_url: String::new(),
            notes: String::new(),
        });
        app.goto(View::Dash);
        let dash: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            dash.iter()
                .any(|r| r.action.as_deref() == Some("update_apply"))
        );
        app.goto(View::Settings);
        let settings: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            settings
                .iter()
                .any(|r| r.action.as_deref() == Some("update_apply")
                    && r.value.contains("update to v9.9.9"))
        );
        // The check row morphs into the update row instead of stacking.
        assert!(
            !settings
                .iter()
                .any(|r| r.action.as_deref() == Some("update_check"))
        );
        // Applying always opens the what's-new dialog first.
        app.action("update_apply");
        let modal = app.update_notes.as_ref().expect("notes dialog must open");
        assert_eq!(modal.version, "9.9.9");
        assert!(modal.can_update);
    }

    #[test]
    fn settings_lists_profiles_and_switch_clears_server_state() {
        let mut app = App::new(Config::default());
        {
            let mut cfg = app.cfg.write().unwrap_or_else(|e| e.into_inner());
            cfg.add_profile("second");
            cfg.set("server_dir", "/tmp/mcctl-other-server".into());
        }
        app.console_lines.push_back("old output".into());
        app.goto(View::Settings);
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("profile:second")
                    && r.value.contains("(active)")),
            "the active profile must be marked"
        );
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("profile:default"))
        );
        // Switching servers clears output tied to the old one.
        app.after_profile_switch();
        assert!(app.console_lines.is_empty());
        assert!(app.log_lines.is_empty());
        assert_eq!(app.list_selected, 0);
    }

    #[test]
    fn update_row_is_situational() {
        let mut app = App::new(Config::default());
        app.goto(View::Settings);
        let row = |app: &mut App| -> Row {
            app.sections()
                .into_iter()
                .flat_map(|s| s.rows)
                .find(|r| r.action.as_deref() == Some("update_check"))
                .unwrap()
        };
        // Idle: a plain check row.
        assert!(row(&mut app).value.contains("check for updates"));
        // Checking: label changes and the row stays non-destructive.
        app.update_checking = true;
        assert!(row(&mut app).value.contains("checking"));
        // A failed check offers a retry and explains why in a toast.
        app.update_checking = false;
        app.update_manual = true;
        app.tx
            .send(Msg::UpdateCheckFailed("connect timed out".into()))
            .unwrap();
        app.drain_messages();
        assert_eq!(app.toast, "no connection - can't check for updates");
        assert!(app.update_error.is_some());
        assert!(row(&mut app).value.contains("retry"));
    }

    #[test]
    fn update_notes_scroll_render_and_close() {
        let mut app = App::new(Config::default());
        let notes = (0..80)
            .map(|i| format!("- change {}", i))
            .collect::<Vec<_>>()
            .join("\n");
        app.update = Some(UpdateInfo {
            version: "9.9.9".into(),
            tag: "v9.9.9".into(),
            asset_name: String::new(),
            asset_url: String::new(),
            notes,
        });
        app.action("update_apply");
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let text = dump(&terminal);
        assert!(text.contains("What's new in v9.9.9"));
        assert!(text.contains("- change 0"));
        assert!(text.contains("Update"));
        assert!(text.contains("Close"));
        assert!(app.notes_max > 0, "long notes must be scrollable");
        app.scroll_notes(5);
        assert_eq!(app.update_notes.as_ref().unwrap().scroll, 5);
        // Reading to the end then closing leaves nothing behind on disk.
        app.scroll_notes(app.notes_max as isize);
        app.close_notes();
        assert!(app.update_notes.is_none());
    }

    #[test]
    fn all_views_render() {
        let mut app = App::new(Config::default());
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        for (view, _, _) in NAV {
            app.goto(*view);
            terminal.draw(|f| render(f, &mut app)).unwrap();
            assert!(
                !app.row_rects.is_empty(),
                "view {:?} must have clickable rows",
                view
            );
        }
    }

    #[test]
    fn dashboard_minimal_status_layout() {
        let mut app = App::new(Config::default());
        app.goto(View::Dash);
        let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };

        // Offline: calm state, only start/backup/console actions.
        app.snapshot = Snapshot::default();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let offline = dump(&terminal);
        assert!(offline.contains("OFFLINE"));
        assert!(offline.contains("server is not running"));
        assert!(offline.contains("[ start ]"));
        assert!(!offline.contains("[ stop ]"));

        // While a start request is in flight, start is replaced by stop.
        app.starting_since = Some(Instant::now());
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let starting = dump(&terminal);
        assert!(!starting.contains("[ start ]"));
        assert!(starting.contains("[ stop ]"));
        assert!(!starting.contains("[ restart ]"));
        app.starting_since = None;
        terminal.draw(|f| render(f, &mut app)).unwrap();

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        app.snapshot = Snapshot {
            procs: vec![ProcInfo {
                pid: 48211,
                cmd: "java".into(),
                rss_kb: 1_900_000,
                started: now.saturating_sub(3 * 3600 + 14 * 60),
                cwd: String::new(),
            }],
            ping: Ping {
                ok: true,
                online: 2,
                max: 20,
                players: vec!["Steve".into(), "Alex".into()],
                version: "1.21.1".into(),
                motd: "Hello".into(),
                latency_ms: 4,
                error: String::new(),
            },
            agents: Arc::new(vec![Agent {
                pid: 1,
                name: "MC-Agent-01".into(),
                kind: "agent".into(),
                ports: vec![25565],
                ..Default::default()
            }]),
            events: vec![PlayerEvent {
                time: "21:32".into(),
                player: "Steve".into(),
                action: "joined".into(),
            }],
            mod_count: 148,
            backups: Arc::new(vec![BackupInfo {
                name: "b1".into(),
                created: (Local::now() - chrono::Duration::hours(2))
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string(),
                size: 0,
                path: std::path::PathBuf::new(),
                full: false,
            }]),
            urls: Arc::new(vec![]),
        };
        app.remember_events(&app.snapshot.events.clone());
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let online = dump(&terminal);
        println!("{}", online);
        assert!(online.contains("ONLINE"));
        assert!(online.contains("1.21.1"));
        assert!(online.contains("Fabric"));
        assert!(online.contains("ping 4 ms"));
        assert!(online.contains("2 / 20"));
        assert!(online.contains("3h 14m"));
        assert!(online.contains("1.8 GB"));
        assert!(online.contains("148"));
        assert!(online.contains("MC-Agent-01"));
        assert!(online.contains("latest 2h ago"));
        assert!(!online.contains("[ start ]"));
        assert!(online.contains("[ stop ]"));
        assert!(online.contains("[ restart ]"));
        assert!(online.contains("[ console ]"));
        assert!(online.contains("Steve joined"));

        // Clicking an action chip runs it: console chip navigates away.
        let row_idx = app
            .sections()
            .into_iter()
            .flat_map(|s| s.rows)
            .position(|r| r.action.as_deref() == Some("console"))
            .unwrap();
        let rect = app.row_rects.iter().find(|(i, _)| *i == row_idx).unwrap().1;
        app.click_at(Position {
            x: rect.x + rect.width / 2,
            y: rect.y,
        });
        assert_eq!(app.view, View::Console);
    }

    #[test]
    fn console_prompt_output_and_scroll() {
        let mut app = App::new(Config::default());
        app.goto(View::Console);
        assert_eq!(
            app.input,
            InputTarget::Console,
            "opening the console must focus the prompt"
        );
        app.snapshot = Snapshot {
            procs: vec![ProcInfo {
                pid: 1,
                cmd: "java".into(),
                rss_kb: 1024,
                started: 1,
                cwd: String::new(),
            }],
            ..Default::default()
        };
        app.console_lines = (1..=50)
            .map(|i| {
                if i % 10 == 0 {
                    format!("[12:00:{:02}] [Server thread/ERROR]: boom {}", i, i)
                } else {
                    format!("[12:00:{:02}] [Server thread/INFO]: line {}", i, i)
                }
            })
            .collect();
        // Echoed commands are listed as "> /cmd".
        app.console_lines.push_back("> /say hi".into());
        app.console_input = "list".into();

        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let text = dump(&terminal);
        println!("{}", text);
        assert!(text.contains("Console"));
        assert!(text.contains("51 lines"));
        assert!(text.contains("online"));
        assert!(text.contains("› list█"));
        assert!(text.contains("> /say hi"), "latest line must be visible");
        assert!(
            text.contains("ERROR"),
            "older scrolled-off line must be hidden"
        );

        // Typing goes straight into the prompt; Esc blurs, Enter refocuses.
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert_eq!(app.console_input, "lists");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.input, InputTarget::None);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.input, InputTarget::Console);

        // Wheel scrolls up through history and back down to the bottom.
        app.scroll_by(-3);
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let scrolled = dump(&terminal);
        assert!(scrolled.contains("↑ 3 scrolled"));
        assert!(
            !scrolled.contains("> /say hi"),
            "bottom line must scroll off when looking up"
        );
        app.scroll_by(3);
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(dump(&terminal).contains("> /say hi"));
        assert_eq!(app.list_scroll, 0);
    }

    #[test]
    fn players_view_header_list_and_activity() {
        let mut app = App::new(Config::default());
        app.goto(View::Players);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };

        // Offline + no data: calm placeholders.
        app.snapshot = Snapshot::default();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let offline = dump(&terminal);
        assert!(offline.contains("Players"));
        assert!(offline.contains("0 / 0"));
        assert!(offline.contains("offline"));
        assert!(offline.contains("server is offline"));
        assert!(offline.contains("no player events yet"));

        // Online with players and activity.
        app.snapshot = Snapshot {
            procs: vec![ProcInfo {
                pid: 1,
                cmd: "java".into(),
                rss_kb: 1024,
                started: 1,
                cwd: String::new(),
            }],
            ping: Ping {
                ok: true,
                online: 2,
                max: 20,
                players: vec!["Steve".into(), "Alex".into()],
                version: "1.21.1".into(),
                ..Default::default()
            },
            events: vec![
                PlayerEvent {
                    time: "21:32".into(),
                    player: "Steve".into(),
                    action: "joined".into(),
                },
                PlayerEvent {
                    time: "21:28".into(),
                    player: "Alex".into(),
                    action: "left".into(),
                },
            ],
            ..Default::default()
        };
        app.remember_events(&app.snapshot.events.clone());
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let online = dump(&terminal);
        println!("{}", online);
        assert!(online.contains("2 / 20"));
        assert!(online.contains("online"));
        let dot = format!("{} Steve", app.icon("online"));
        assert!(online.contains(&dot));
        assert!(online.contains(&format!("{} Alex", app.icon("online"))));
        assert!(online.contains("recent activity"));
        assert!(online.contains("Steve joined"));
        assert!(online.contains("Alex left"));

        // Clicking a player selects that row.
        let rect = app
            .row_rects
            .iter()
            .find(|(i, _)| *i == 1)
            .expect("player rows must be clickable")
            .1;
        app.click_at(Position {
            x: rect.x + 5,
            y: rect.y,
        });
        assert_eq!(app.list_selected, 1);

        // Long activity lists scroll and follow the selection.
        app.snapshot.events = (0..12)
            .map(|i| PlayerEvent {
                time: format!("21:{:02}", i),
                player: format!("P{}", i),
                action: "joined".into(),
            })
            .collect();
        let mut small = Terminal::new(TestBackend::new(100, 10)).unwrap();
        small.draw(|f| render(f, &mut app)).unwrap();
        for _ in 0..6 {
            app.move_selection(1);
        }
        small.draw(|f| render(f, &mut app)).unwrap();
        assert!(app.list_scroll > 0, "players activity must scroll");
        assert!(app.list_selected < app.row_count);
    }

    #[test]
    fn agents_view_header_list_urls_and_rescan() {
        let mut app = App::new(Config::default());
        app.goto(View::Agents);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };

        // Nothing detected: calm placeholders + rescan chip.
        app.snapshot = Snapshot::default();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let empty = dump(&terminal);
        assert!(empty.contains("Agents"));
        assert!(empty.contains("0 detected"));
        assert!(empty.contains("no agents detected"));
        assert!(empty.contains("no public URLs"));
        assert!(empty.contains("[ rescan ]"));

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        app.snapshot = Snapshot {
            agents: Arc::new(vec![
                Agent {
                    pid: 48211,
                    name: "MC-Agent-01".into(),
                    kind: "agent".into(),
                    ports: vec![25565],
                    cwd: "/home/neil/Minecraft Server".into(),
                    rss_kb: 184_320,
                    started: now.saturating_sub(2 * 3600 + 5 * 60),
                    ..Default::default()
                },
                Agent {
                    pid: 9,
                    name: "playit".into(),
                    kind: "tunnel".into(),
                    ports: vec![25565, 8080],
                    ..Default::default()
                },
            ]),
            urls: Arc::new(vec![
                "https://example.playit.gg".into(),
                "https://mc.example.com".into(),
            ]),
            ..Default::default()
        };
        app.remember_events(&app.snapshot.events.clone());
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let text = dump(&terminal);
        println!("{}", text);
        assert!(text.contains("2 detected"));
        assert!(text.contains("2 urls"));
        assert!(text.contains("MC-Agent-01"));
        assert!(text.contains("pid 48211"));
        assert!(text.contains(":25565"));
        assert!(text.contains("playit"));
        assert!(text.contains("tunnel"));
        assert!(text.contains(":8080"));
        assert!(text.contains("https://example.playit.gg"));
        assert!(text.contains("https://mc.example.com"));
        assert!(text.contains("[ copy ]"));
        assert!(text.contains("[ rescan ]"));
        // Selected agent expands with cwd, memory and uptime details.
        assert!(text.contains("cwd  /home/neil/Minecraft Server"));
        assert!(text.contains("180 MB mem"));
        assert!(text.contains("up 2h 5m"));

        // URLs are wired to the copy action with their payload.
        let copy_rows: Vec<Row> = app
            .sections()
            .into_iter()
            .flat_map(|s| s.rows)
            .filter(|r| r.action.as_deref() == Some("url_copy"))
            .collect();
        assert_eq!(copy_rows.len(), 2);
        assert_eq!(
            copy_rows[0].payload.as_deref(),
            Some("https://example.playit.gg")
        );

        // Agent rows are selectable; the rescan row is clickable.
        let rect = app
            .row_rects
            .iter()
            .find(|(i, _)| *i == 1)
            .expect("agent rows must be clickable")
            .1;
        app.click_at(Position {
            x: rect.x + 5,
            y: rect.y,
        });
        assert_eq!(app.list_selected, 1);
        let rescan_idx = app
            .sections()
            .into_iter()
            .flat_map(|s| s.rows)
            .position(|r| r.action.as_deref() == Some("scan"))
            .unwrap();
        assert!(
            app.row_rects.iter().any(|(i, _)| *i == rescan_idx),
            "rescan chip must be clickable"
        );
    }

    #[test]
    fn logs_view_toolbar_filters_and_follow() {
        let mut app = App::new(Config::default());
        app.goto(View::Logs);
        app.log_lines = vec![
            "[12:00:01] [Server thread/INFO]: server started".into(),
            "[12:00:02] [Server thread/WARN]: slow tick".into(),
            "[12:00:03] [Server thread/ERROR]: failed thing".into(),
            "[12:00:04] [Server thread/INFO]: player joined".into(),
        ]
        .into();
        app.log_level = 0;
        app.log_pattern.clear();
        app.log_follow = true;
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let text = dump(&terminal);
        println!("{}", text);
        assert!(text.contains("Logs"));
        assert!(text.contains("4 lines"));
        assert!(text.contains("[ ALL ▾ ]"));
        assert!(text.contains("[ none ]"));
        assert!(text.contains("[ on ]"));
        assert!(text.contains(&format!("{} live", app.icon("online"))));
        assert!(text.contains("server started"));
        assert!(text.contains("failed thing"));
        assert!(text.contains("player joined"));

        // Level dropdown filters to ERROR only.
        app.list_selected = 0;
        app.activate();
        assert_eq!(
            app.dropdown.clone().unwrap(),
            vec!["ALL", "INFO", "WARN", "ERROR"]
        );
        app.dropdown_index = 3;
        app.choose_dropdown();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let errors = dump(&terminal);
        assert!(errors.contains("1 line"));
        assert!(errors.contains("failed thing"));
        assert!(!errors.contains("server started"));
        assert!(errors.contains("[ ERROR ▾ ]"));

        // Search filters by pattern while typing in the toolbar chip.
        app.log_level = 0;
        app.list_selected = 1;
        app.activate();
        assert_eq!(app.input, InputTarget::Search);
        for ch in "player".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(dump(&terminal).contains("[ player█ ]"));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.log_pattern, "player");
        assert_eq!(app.input, InputTarget::None);
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let searched = dump(&terminal);
        assert!(searched.contains("1 line"));
        assert!(searched.contains("player joined"));
        assert!(!searched.contains("failed thing"));

        // Wheel up pauses live follow; scrolling back down resumes it.
        app.log_lines = (0..30)
            .map(|i| format!("[12:00:{:02}] [Server thread/INFO]: line {}", i, i))
            .collect();
        app.log_level = 0;
        app.log_pattern.clear();
        app.log_follow = true;
        let mut small = Terminal::new(TestBackend::new(100, 10)).unwrap();
        small.draw(|f| render(f, &mut app)).unwrap();
        app.scroll_by(-1);
        assert!(!app.log_follow, "scrolling up must pause follow");
        small.draw(|f| render(f, &mut app)).unwrap();
        let scrolled = {
            let buf = small.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect::<String>()
        };
        assert!(scrolled.contains("↑ 1 scrolled"));
        assert!(!scrolled.contains(&format!("{} live", app.icon("online"))));
        app.scroll_by(1);
        assert!(
            app.log_follow,
            "scrolling back to the bottom resumes follow"
        );
        small.draw(|f| render(f, &mut app)).unwrap();
        let buf = small.backend().buffer();
        let resumed: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(resumed.contains(&format!("{} live", app.icon("online"))));
    }

    #[test]
    fn backups_view_header_actions_and_rows() {
        let mut app = App::new(Config::default());
        app.goto(View::Backups);
        let mut terminal = Terminal::new(TestBackend::new(110, 20)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };

        // Empty state keeps the pinned action chips.
        app.snapshot = Snapshot::default();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let empty = dump(&terminal);
        assert!(empty.contains("Backups"));
        assert!(empty.contains("0 saved"));
        assert!(empty.contains("keep"));
        assert!(empty.contains("[ new backup ]"));
        assert!(empty.contains("[ no backups yet ]"));
        assert!(empty.contains("[ nothing to prune ]"));
        assert!(empty.contains("no backups yet"));

        let two_hours_ago = (Local::now() - chrono::Duration::hours(2))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        app.snapshot = Snapshot {
            backups: Arc::new(vec![
                BackupInfo {
                    name: "20261217-210000".into(),
                    created: two_hours_ago.clone(),
                    size: 4096,
                    path: std::path::PathBuf::new(),
                    full: false,
                },
                BackupInfo {
                    name: "20261210-090000-full".into(),
                    created: "2026-12-10 09:00:00".into(),
                    size: 2 * 1024 * 1024,
                    path: std::path::PathBuf::new(),
                    full: true,
                },
            ]),
            ..Default::default()
        };
        app.remember_events(&app.snapshot.events.clone());
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let text = dump(&terminal);
        println!("{}", text);
        assert!(text.contains("2 saved"));
        let keep = app.cfg().backup_keep;
        assert!(text.contains(&format!("keep {}", keep)));
        assert!(text.contains("4.0 KB"));
        assert!(text.contains("20261217-210000"));
        assert!(text.contains("world"));
        assert!(text.contains("2h ago"));
        assert!(text.contains("20261210-090000-full"));
        assert!(text.contains("full"));
        assert!(text.contains("[ new backup ]"));

        // Action chips and backup rows are clickable; backup rows restore.
        for i in 0..5 {
            assert!(
                app.row_rects.iter().any(|(idx, _)| *idx == i),
                "backup row {i} must be clickable"
            );
        }
        let restore_rows: Vec<Row> = app
            .sections()
            .into_iter()
            .flat_map(|s| s.rows)
            .filter(|r| r.action.as_deref() == Some("restore") && r.payload.is_some())
            .collect();
        assert_eq!(restore_rows.len(), 2);
        assert_eq!(restore_rows[0].payload.as_deref(), Some("20261217-210000"));
    }

    #[test]
    fn mod_chip_targets_last_selected_mod() {
        let dir = std::env::temp_dir().join(format!("mcctl-mod-action-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        std::fs::write(dir.join("mods/foo-1.0.jar"), vec![0u8; 8]).unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Mods);
        // Selecting a mod row remembers it...
        app.action("mod_select:foo-1.0.jar");
        // ...even when the cursor later sits on the ACTIONS chip row.
        app.list_selected = 999;
        assert_eq!(app.selected_mod().unwrap().file, "foo-1.0.jar");
        app.action("mod_toggle");
        assert_eq!(app.mod_scan.mods[0].file, "foo-1.0.jar.disabled");
        assert!(!app.mod_scan.mods[0].enabled);
        // Toggling again re-enables it.
        app.action("mod_toggle");
        assert_eq!(app.mod_scan.mods[0].file, "foo-1.0.jar");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn marks_toggle_multiple_mods() {
        let dir = std::env::temp_dir().join(format!("mcctl-mod-marks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        std::fs::write(dir.join("mods/a-1.0.jar"), vec![0u8; 8]).unwrap();
        std::fs::write(dir.join("mods/b-2.0.jar"), vec![0u8; 8]).unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Mods);
        // Ctrl+click marks one, Shift+click marks the range from the anchor.
        app.mark_mod(0, false);
        app.mark_mod(1, true);
        assert_eq!(app.mod_marks.len(), 2);
        app.action("mod_toggle");
        assert!(app.mod_scan.mods.iter().all(|m| !m.enabled));
        assert!(app.mod_marks.is_empty(), "marks are cleared after applying");
        let titles: Vec<&str> = app.sections().iter().map(|s| s.title).collect();
        assert!(titles.contains(&"DISABLED MODS"), "{:?}", titles);
        assert!(!titles.contains(&"ENABLED MODS"), "{:?}", titles);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_mod_jar(path: &Path, entry: &str, content: &str) {
        use std::io::Write;
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(entry, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(content.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn profile_switch_follows_server_java_and_mods() {
        let dir = std::env::temp_dir().join(format!("mcctl-profile-switch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paper = dir.join("paper");
        let forge = dir.join("forge");
        for (root, motd) in [(&paper, "Paper server"), (&forge, "Forge server")] {
            std::fs::create_dir_all(root.join("world")).unwrap();
            std::fs::create_dir_all(root.join("mods")).unwrap();
            std::fs::write(root.join("world/level.dat"), "world").unwrap();
            std::fs::write(
                root.join("server.properties"),
                format!("level-name=world\nmotd={}\n", motd),
            )
            .unwrap();
        }
        write_mod_jar(
            &paper.join("mods/paper-plugin-1.0.jar"),
            "fabric.mod.json",
            r#"{"id":"paper_plugin","name":"Paper Plugin","version":"1.0"}"#,
        );
        write_mod_jar(
            &forge.join("mods/forge-mod-2.5.jar"),
            "META-INF/mods.toml",
            "[[mods]]\nmodId=\"forge_mod\"\nversion=\"2.5\"\ndisplayName=\"Forge Mod\"\n",
        );

        let mut app = App::new(Config {
            server_dir: paper.to_string_lossy().into_owned(),
            backup_dir: paper.join("backups").to_string_lossy().into_owned(),
            ..Default::default()
        });
        // Build two distinct profiles (edits belong to the active profile).
        {
            let mut cfg = app.cfg.write().unwrap_or_else(|e| e.into_inner());
            cfg.add_profile("paper");
            cfg.add_profile("forge");
            cfg.switch_profile("paper");
            cfg.set("server_dir", paper.to_string_lossy().into_owned());
            cfg.set(
                "backup_dir",
                paper.join("backups").to_string_lossy().into_owned(),
            );
            cfg.set("java", "java-paper".into());
            cfg.switch_profile("forge");
            cfg.set("server_dir", forge.to_string_lossy().into_owned());
            cfg.set(
                "backup_dir",
                forge.join("backups").to_string_lossy().into_owned(),
            );
            cfg.set("java", "java-forge".into());
            cfg.set("jvm_args", "-Xmx8G".into());
            assert!(cfg.switch_profile("paper"));
        }
        app.after_profile_switch();
        assert_eq!(app.cfg().server_dir, paper.to_string_lossy());
        assert_eq!(app.cfg().java, "java-paper");
        assert!(
            app.props
                .iter()
                .any(|(k, v)| k == "motd" && v == "Paper server")
        );
        assert!(
            app.mod_scan
                .mods
                .iter()
                .any(|m| m.file == "paper-plugin-1.0.jar" && m.version == "1.0")
        );

        // Switch to the Forge server: folder, Java, JVM args and mods follow.
        {
            let mut cfg = app.cfg.write().unwrap_or_else(|e| e.into_inner());
            assert!(cfg.switch_profile("forge"));
        }
        app.after_profile_switch();
        assert_eq!(app.cfg().server_dir, forge.to_string_lossy());
        assert_eq!(app.cfg().java, "java-forge");
        assert_eq!(app.cfg().jvm_args, "-Xmx8G");
        assert!(
            app.props
                .iter()
                .any(|(k, v)| k == "motd" && v == "Forge server")
        );
        let forge_mod = app
            .mod_scan
            .mods
            .iter()
            .find(|m| m.file == "forge-mod-2.5.jar")
            .expect("forge mod must be scanned after the switch");
        assert_eq!(forge_mod.id, "forge_mod");
        assert_eq!(forge_mod.version, "2.5");
        assert!(
            !app.mod_scan
                .mods
                .iter()
                .any(|m| m.file == "paper-plugin-1.0.jar"),
            "the previous server's mods must be gone"
        );
        // UI preferences are global, not per server.
        assert_eq!(app.palette, app.cfg().ui_theme);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dashboard_shows_monitoring_history() {
        let mut app = App::new(Config::default());
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1) as f32;
        for (cpu, rss) in [(10.0, 100_000), (55.0, 120_000), (100.0 * cores, 140_000)] {
            app.perf_history.push_back(monitoring::Sample {
                cpu,
                rss_kb: rss,
                tps: Some(19.8),
            });
        }
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(text.contains("cpu"), "{}", text);
        // Per-core CPU is normalized to machine-wide percent, with the
        // raw figure shown in cores.
        assert!(text.contains("100%"), "{}", text);
        assert!(text.contains("cores"), "{}", text);
        assert!(text.contains("tps"), "{}", text);
        assert!(text.contains("19.8"), "{}", text);
        assert!(
            text.contains('█') || text.contains('▅'),
            "sparkline glyphs must render"
        );
    }

    #[test]
    fn player_history_dedupes_repeated_snapshots() {
        let mut app = App::new(Config::default());
        let events = vec![
            PlayerEvent {
                time: "12:00".into(),
                player: "Steve".into(),
                action: "joined".into(),
            },
            PlayerEvent {
                time: "11:59".into(),
                player: "Alex".into(),
                action: "left".into(),
            },
        ];
        app.remember_events(&events);
        app.remember_events(&events); // the same tail again
        assert_eq!(app.player_history.len(), 2);
        let newer = vec![
            PlayerEvent {
                time: "12:01".into(),
                player: "Steve".into(),
                action: "left".into(),
            },
            events[0].clone(),
        ];
        app.remember_events(&newer);
        assert_eq!(app.player_history.len(), 3);
        assert_eq!(app.player_history.back().unwrap().time, "12:01");
    }

    #[test]
    fn perf_history_is_capped() {
        let mut app = App::new(Config::default());
        for i in 0..200 {
            app.tx
                .send(Msg::Sample(monitoring::Sample {
                    cpu: i as f32,
                    rss_kb: 1,
                    tps: None,
                }))
                .unwrap();
            app.drain_messages();
        }
        assert_eq!(app.perf_history.len(), 150);
        assert_eq!(app.perf_history.back().unwrap().cpu, 199.0);
    }

    #[test]
    fn input_supports_word_editing_shortcuts() {
        let mut app = App::new(Config::default());
        app.input = InputTarget::Console;
        app.console_input = "say hello world".into();
        // Ctrl+Backspace is often sent as Ctrl+H: delete the previous word.
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
        assert_eq!(app.console_input, "say hello ");
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(app.console_input, "say ");
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(app.console_input, "");
        // Arrows move the cursor; typing inserts at it.
        app.console_input = "abc".into();
        app.input_cursor = None;
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(app.console_input, "abXc");
        // A control chord must never insert its letter.
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
        assert!(!app.console_input.contains('h'));
    }

    #[test]
    fn mod_search_filters_rows_live() {
        let dir = std::env::temp_dir().join(format!("mcctl-mod-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        std::fs::write(dir.join("mods/sodium-0.5.11.jar"), vec![0u8; 8]).unwrap();
        std::fs::write(dir.join("mods/lithium-0.12.jar"), vec![0u8; 8]).unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Mods);
        // The chip pinned at the top opens the search prompt.
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let rect = app.mod_search_rect.expect("search chip must be drawn");
        app.click_at(Position {
            x: rect.x + 1,
            y: rect.y,
        });
        assert_eq!(app.input, InputTarget::ModSearch);
        for ch in "sod".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.mod_search, "sod");
        assert_eq!(app.mod_filter.indices().len(), 1);
        // Enter closes the prompt but keeps the filter.
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.input, InputTarget::None);
        assert_eq!(app.mod_search, "sod");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mods_view_header_and_rows() {
        let dir = std::env::temp_dir().join("mcctl-v2-mods");
        let mods = dir.join("mods");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("fabric-api-0.92.2.jar"), vec![0u8; 100]).unwrap();
        std::fs::write(mods.join("sodium-0.5.11.jar"), vec![0u8; 60]).unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Mods);
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let text = dump(&terminal);
        println!("{}", text);
        assert!(text.contains("Mods"));
        assert!(text.contains("2 installed"));
        assert!(text.contains("mods/"));
        // Metadata falls back to the file name when the jar is not a zip.
        assert!(text.contains("fabric-api"));
        assert!(text.contains("0.92.2"));
        assert!(text.contains("sodium"));
        assert!(text.contains("0.5.11"));
        assert!(app.row_rects.iter().any(|(i, _)| *i == 1));

        // Empty mods folder shows a calm placeholder.
        let empty_dir = std::env::temp_dir().join("mcctl-v2-mods-empty");
        let _ = std::fs::remove_dir_all(&empty_dir);
        std::fs::create_dir_all(empty_dir.join("mods")).unwrap();
        let empty_cfg = Config {
            server_dir: empty_dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut empty_app = App::new(empty_cfg);
        empty_app.goto(View::Mods);
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        terminal.draw(|f| render(f, &mut empty_app)).unwrap();
        let buf = terminal.backend().buffer();
        let empty_text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(empty_text.contains("0 installed"));
        assert!(empty_text.contains("no mods found in mods/"));
    }

    #[test]
    fn doctor_settings_setup_minimal_layout() {
        let mut app = App::new(Config::default());
        let mut terminal = Terminal::new(TestBackend::new(110, 26)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };

        // Doctor: pinned pass/fail header and styled check rows.
        app.goto(View::Doctor);
        app.doctor = vec![
            ("server.properties".into(), true, "present".into()),
            ("EULA".into(), false, "missing".into()),
        ];
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let doctor = dump(&terminal);
        println!("{}", doctor);
        assert!(doctor.contains("Doctor"));
        assert!(doctor.contains("1/2 passed"));
        assert!(doctor.contains("1 failed"));
        assert!(doctor.contains("checks"));
        let check = app.icon("check");
        let cross = app.icon("close");
        assert!(doctor.contains(&format!("{} server.properties", check)));
        assert!(doctor.contains(&format!("{} EULA", cross)));
        assert!(doctor.contains("[ run checks again ]"));
        // Check row 1 is the EULA row, action chip is row 2.
        assert!(app.row_rects.iter().any(|(i, _)| *i == 1));
        assert!(app.row_rects.iter().any(|(i, _)| *i == 2));

        // Settings: human labels, inline dropdown chevrons, action chips.
        app.goto(View::Settings);
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let settings = dump(&terminal);
        println!("{}", settings);
        assert!(settings.contains("App Settings"));
        assert!(settings.contains("profiles"));
        assert!(settings.contains("server"));
        assert!(settings.contains("appearance"));
        assert!(settings.contains("Server folder"));
        assert!(settings.contains("Java binary"));
        assert!(settings.contains("Server jar"));
        assert!(settings.contains("Theme"));
        assert!(settings.contains("▾"));
        assert!(settings.contains("[ reset all settings… ]"));
        assert!(settings.contains("advanced"));
        // Session and backup controls live under Advanced, opened on demand.
        assert!(!settings.contains("JVM arguments"));
        assert!(!settings.contains("tmux session"));
        app.action("advanced_toggle");
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let settings = dump(&terminal);
        assert!(settings.contains("session"));
        assert!(settings.contains("JVM arguments"));
        assert!(settings.contains("tmux session"));
        assert!(settings.contains("backups"));
        let adv_rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(adv_rows.iter().any(|r| r.label == "Backups to keep"));
        app.action("advanced_toggle");
        let reset_idx = app
            .sections()
            .iter()
            .flat_map(|s| s.rows.iter())
            .position(|r| r.action.as_deref() == Some("reset"))
            .unwrap();
        app.list_selected = reset_idx;
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let settings = dump(&terminal);
        assert!(settings.contains("[ reset all settings… ]"));
        // Dropdown rows still open their inline options.
        let theme_idx = app
            .sections()
            .iter()
            .flat_map(|s| s.rows.iter())
            .position(|r| r.action.as_deref() == Some("theme"))
            .unwrap();
        app.list_selected = theme_idx;
        app.activate();
        assert!(
            app.dropdown
                .as_ref()
                .unwrap()
                .contains(&"synthwave".to_string())
        );
        app.dropdown = None;

        // Setup: quick-start guide and action chips.
        app.goto(View::Setup);
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let setup = dump(&terminal);
        println!("{}", setup);
        assert!(setup.contains("Setup"));
        assert!(setup.contains("quick start"));
        assert!(setup.contains("guide"));
        assert!(setup.contains("Set the server folder"));
        assert!(setup.contains("Back up before updates"));
        assert!(setup.contains("[ detect server folder ]"));
        assert!(setup.contains("[ test connection ]"));
        assert!(setup.contains("[ open settings ]"));
        assert!(!app.row_rects.is_empty());

        // Properties keeps its pinned header above the advanced switch.
        app.goto(View::Props);
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let props = dump(&terminal);
        assert!(props.contains("Properties"));
        assert!(props.contains("key"));
        let bar = app.advanced_rect.expect("switch must be pinned");
        let first_row_y = app.row_rects.iter().map(|(_, r)| r.y).min().unwrap();
        assert!(bar.y < first_row_y);
    }

    #[test]
    fn sidebar_keeps_the_active_page_visible_when_short() {
        let mut app = App::new(Config::default());
        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();

        // The last page scrolls the nav to the bottom...
        app.goto(View::Setup);
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(app.nav_rects.iter().any(|(view, _)| *view == View::Setup));

        // ...and a page near the top scrolls it back up.
        app.goto(View::Console);
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(app.nav_rects.iter().any(|(view, _)| *view == View::Console));
    }

    #[test]
    fn sidebar_groups_and_active_row() {
        let mut app = App::new(Config::default());
        app.goto(View::Dash);
        let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let text = dump(&terminal);
        println!("{}", text);
        assert!(text.contains("mcctl"));
        assert!(text.contains("main"));
        assert!(text.contains("server"));
        assert!(text.contains("diagnostics"));
        assert!(text.contains("lifecycle"));
        assert!(text.contains("system"));
        assert!(text.contains("Dashboard"));
        assert!(text.contains("Properties"));
        assert!(text.contains("App Settings"));
        assert!(text.contains("Setup"));
        assert_eq!(app.nav_rects.len(), NAV.len());

        // Active nav row uses the subtle background + accent bar.
        let (_, dash_rect) = app
            .nav_rects
            .iter()
            .find(|(view, _)| *view == View::Dash)
            .unwrap();
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(dash_rect.x, dash_rect.y)].symbol(), "▌");
        assert_eq!(
            buf[(dash_rect.x + 2, dash_rect.y)].bg,
            Color::Rgb(0x1A, 0x0B, 0x3D)
        );

        // Sidebar rows remain clickable.
        let (_, console_rect) = app
            .nav_rects
            .iter()
            .find(|(view, _)| *view == View::Console)
            .unwrap();
        let pos = Position {
            x: console_rect.x + 4,
            y: console_rect.y,
        };
        app.click_at(pos);
        assert_eq!(app.view, View::Console);
    }

    #[test]
    fn header_shows_server_status_and_identity() {
        let cfg = Config {
            server_dir: "/games/My Server".into(),
            ping_host: "mc.example.com".into(),
            ping_port: 25565,
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Dash);
        let mut terminal = Terminal::new(TestBackend::new(110, 26)).unwrap();
        let dump = |terminal: &Terminal<TestBackend>| -> String {
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };

        app.snapshot = Snapshot::default();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let offline = dump(&terminal);
        assert!(offline.contains("My Server"));
        assert!(offline.contains("offline"));
        assert!(offline.contains("mc.example.com:25565"));
        assert!(offline.contains("synthwave"));
        assert!(!offline.contains("players"));

        app.snapshot = Snapshot {
            procs: vec![ProcInfo {
                pid: 1,
                cmd: "java".into(),
                rss_kb: 1024,
                started: 1,
                cwd: String::new(),
            }],
            ping: Ping {
                ok: true,
                online: 2,
                max: 20,
                players: vec!["Steve".into(), "Alex".into()],
                version: "1.21.1".into(),
                ..Default::default()
            },
            mod_count: 148,
            ..Default::default()
        };
        app.remember_events(&app.snapshot.events.clone());
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let online = dump(&terminal);
        assert!(online.contains("online"));
        assert!(online.contains("2/20 players"));
        assert!(online.contains("1.21.1"));
        assert!(online.contains("Fabric"));
        assert!(online.contains("mc.example.com:25565"));

        // Narrow headers stay well formed.
        let mut narrow = Terminal::new(TestBackend::new(60, 16)).unwrap();
        narrow.draw(|f| render(f, &mut app)).unwrap();
    }

    #[test]
    fn settings_edits_target_real_config_keys() {
        let mut app = App::new(Config::default());
        app.goto(View::Settings);
        app.action("advanced_toggle");
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        for (label, action, key) in [
            ("Server folder", "set_server_dir", "server_dir"),
            ("Java binary", "set_java", "java"),
            ("JVM arguments", "set_jvm_args", "jvm_args"),
            ("tmux session", "set_tmux_session", "tmux_session"),
            ("Ping host", "set_ping_host", "ping_host"),
            ("Ping port", "set_ping_port", "ping_port"),
        ] {
            let row = rows
                .iter()
                .find(|r| r.label == label)
                .unwrap_or_else(|| panic!("missing row {label}"));
            assert_eq!(row.action.as_deref(), Some(action));
            let field = action.strip_prefix("set_").unwrap();
            assert_eq!(field, key);
            assert!(
                !field_value(&app.cfg(), field).is_empty(),
                "field_value must know {field}"
            );
        }
        // Every editable field updates the real config field.
        let mut cfg = Config::default();
        cfg.set("tmux_session", "newsession".into());
        assert_eq!(cfg.tmux_session, "newsession");
        cfg.set("ping_host", "mc.example.com".into());
        assert_eq!(cfg.ping_host, "mc.example.com");
        cfg.set("ping_port", "25566".into());
        assert_eq!(cfg.ping_port, 25566);
        let old_backup_dir = cfg.backup_dir.clone();
        assert!(old_backup_dir.ends_with("backups"));
        cfg.set("server_dir", "/tmp/other-server".into());
        assert_eq!(cfg.server_dir, "/tmp/other-server");
        assert_eq!(
            Path::new(&cfg.backup_dir),
            Path::new("/tmp/other-server").join("backups")
        );
        assert!(cfg.extra.is_empty(), "edits must not fall into extra");
    }

    #[test]
    fn long_dropdown_scrolls_to_selected_option() {
        let mut app = App::new(Config::default());
        app.goto(View::Settings);
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let theme_idx = app
            .sections()
            .iter()
            .flat_map(|s| s.rows.iter())
            .position(|r| r.action.as_deref() == Some("theme"))
            .unwrap();
        app.list_selected = theme_idx;
        app.activate();
        let options = app.dropdown.clone().unwrap();
        assert!(options.len() > 10, "theme list should be long");
        app.dropdown_index = options.len() - 1;
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        let last = options.last().unwrap();
        assert!(
            text.contains(last.as_str()),
            "selected option at the end of the list must be visible"
        );
    }

    #[test]
    fn logs_pause_buffers_lines_and_keeps_view_anchored() {
        let mut app = App::new(Config::default());
        app.goto(View::Logs);
        app.log_lines = (0..20)
            .map(|i| format!("[12:00:{:02}] [Server thread/INFO]: line {}", i, i))
            .collect();
        app.log_level = 0;
        app.log_pattern.clear();
        app.log_follow = true;
        app.list_scroll = 0;
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        app.scroll_by(-2);
        assert!(!app.log_follow);
        assert_eq!(app.list_scroll, 2);
        app.apply_log_lines(vec!["[12:00:30] [Server thread/INFO]: fresh line".into()]);
        assert_eq!(app.log_lines.len(), 21, "paused logs must still buffer");
        assert_eq!(app.list_scroll, 3, "offset grows so the view stays put");
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(!text.contains("fresh line"), "paused view stays anchored");
        // Resuming follow jumps back to the bottom including buffered lines.
        app.scroll_by(10);
        assert!(app.log_follow);
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let resumed: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(resumed.contains("fresh line"));
    }

    #[test]
    fn confirm_modal_renders_on_short_terminal() {
        let mut app = App::new(Config::default());
        app.confirm = Some(("Restore backup?".into(), "restore:x".into()));
        let mut terminal = Terminal::new(TestBackend::new(50, 5)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
    }

    #[test]
    fn server_icon_preview_modal_opens_and_closes() {
        let dir = std::env::temp_dir().join("mcctl-v2-icon-missing");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("server.properties"), "motd=Test\n").unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Props);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let icon_idx = app
            .sections()
            .iter()
            .flat_map(|s| s.rows.iter())
            .position(|r| r.label == "Server icon")
            .unwrap();
        assert_eq!(
            app.sections()[0].rows[icon_idx].action.as_deref(),
            Some("server_icon")
        );
        app.list_selected = icon_idx;
        app.activate();
        let preview = app.icon_preview.clone().unwrap();
        assert!(!preview.exists);
        assert!(
            !preview.pixels.is_empty(),
            "missing icon must still show a placeholder preview"
        );
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(text.contains("Server icon"));
        assert!(text.contains("no server-icon.png"));
        assert!(text.contains('▀'), "placeholder preview must be drawn");
        assert!(text.contains("[ choose file ]"));
        assert!(text.contains("[ close ]"));
        // Modal swallows view shortcuts until closed.
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert_eq!(app.view, View::Props);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.icon_preview.is_none());
    }

    fn write_test_png(path: &Path, w: u32, h: u32, rgba: [u8; 4]) {
        let file = std::fs::File::create(path).unwrap();
        let mut enc = png::Encoder::new(file, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        let data: Vec<u8> = (0..w * h).flat_map(|_| rgba).collect();
        writer.write_image_data(&data).unwrap();
    }

    #[test]
    fn rgba_scaling_averages_and_upscales() {
        let src = [
            (255, 0, 0, 255),
            (0, 255, 0, 255),
            (0, 0, 255, 255),
            (255, 255, 255, 255),
        ];
        assert_eq!(scale_rgba(&src, 2, 2, 1, 1), vec![(127, 127, 127, 255)]);
        let up = scale_rgba(&src, 2, 2, 4, 4);
        assert_eq!(up.len(), 16);
        assert_eq!(up[0], (255, 0, 0, 255));
        assert!(scale_rgba(&src, 2, 2, 0, 4).is_empty());
    }

    #[test]
    fn server_icon_preview_renders_pixels_and_close_button() {
        let dir = std::env::temp_dir().join("mcctl-v2-icon-png");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("server.properties"), "motd=Test\n").unwrap();
        let png = dir.join("server-icon.png");
        write_test_png(&png, 64, 64, [255, 0, 0, 255]);
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Props);
        let mut terminal = Terminal::new(TestBackend::new(100, 32)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let icon_idx = app
            .sections()
            .iter()
            .flat_map(|s| s.rows.iter())
            .position(|r| r.label == "Server icon")
            .unwrap();
        app.list_selected = icon_idx;
        app.activate();
        let preview = app.icon_preview.clone().unwrap();
        assert!(preview.exists);
        assert!(!preview.pixels.is_empty());
        assert_eq!(preview.source_size, Some((64, 64)));
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(text.contains('▀'));
        assert!(text.contains("server-icon.png"));
        assert!(text.contains("64×64"));
        // Clicking the close chip dismisses the popup.
        let close = app
            .icon_preview_rects
            .iter()
            .find(|(which, _)| *which == "close")
            .unwrap()
            .1;
        app.click_at(Position {
            x: close.x + 1,
            y: close.y,
        });
        assert!(app.icon_preview.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_view_renders_on_tiny_terminals() {
        let dir = std::env::temp_dir().join("mcctl-v2-tiny");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("world")).unwrap();
        std::fs::write(dir.join("server.properties"), "motd=Tiny\n").unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        let views = [
            View::Dash,
            View::Console,
            View::Players,
            View::Agents,
            View::Logs,
            View::Backups,
            View::Mods,
            View::Props,
            View::Doctor,
            View::Settings,
            View::Setup,
        ];
        for view in views {
            app.goto(view);
            for (w, h) in [(1, 1), (12, 4), (20, 6), (40, 10), (80, 24)] {
                let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                terminal
                    .draw(|f| render(f, &mut app))
                    .unwrap_or_else(|e| panic!("{view:?} at {w}x{h} failed: {e}"));
            }
        }
        // Modals must survive the same squeeze.
        app.goto(View::Props);
        app.open_icon_preview();
        for (w, h) in [(1, 1), (10, 6), (30, 12)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| render(f, &mut app)).unwrap();
        }
        app.close_icon_preview();
        app.confirm = Some(("Really?".into(), "force_stop".into()));
        for (w, h) in [(1, 1), (12, 4), (40, 10)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| render(f, &mut app)).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_backup_dir_tracks_server_dir() {
        let cfg = Config::default();
        assert_eq!(
            std::path::Path::new(&cfg.backup_dir),
            std::path::Path::new(&cfg.server_dir).join("backups"),
            "a fresh config must not mix two detected server folders"
        );
    }

    #[test]
    fn paused_logs_do_not_scroll_other_views() {
        let mut app = App::new(Config::default());
        app.goto(View::Logs);
        app.log_follow = false;
        app.list_scroll = 2;
        app.goto(View::Dash);
        assert_eq!(app.list_scroll, 0);
        app.apply_log_lines(vec!["[12:00:00] [Server thread/INFO]: fresh".into()]);
        assert_eq!(
            app.list_scroll, 0,
            "a paused logs viewport must not shift the dashboard scroll"
        );
    }

    #[test]
    fn render_is_fast_and_clickable() {
        let mut app = App::new(Config::default());
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let start = Instant::now();
        for _ in 0..100 {
            terminal.draw(|f| render(f, &mut app)).unwrap();
        }
        let per = start.elapsed().as_micros() / 100;
        assert_eq!(app.nav_rects.len(), NAV.len());
        assert!(!app.row_rects.is_empty(), "rows must be clickable");
        println!("render: {} µs/frame (120x40)", per);
        // Debug builds are much slower and the test runs in parallel with the
        // rest of the suite, so keep the tight budget for release only.
        let budget = if cfg!(debug_assertions) {
            25_000
        } else {
            5_000
        };
        assert!(per < budget, "render: {} µs/frame (budget {})", per, budget);
    }

    #[test]
    fn arrows_scroll_and_select() {
        let dir = temp_server_dir("arrows");
        let mut app = App::new(Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        });
        app.goto(View::Props); // many keys, guarantees scrolling
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(app.row_count > 20);
        for _ in 0..60 {
            app.move_selection(1);
        }
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(app.list_selected < app.row_count);
        assert!(app.list_scroll > 0, "long lists must scroll");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wheel_scrolls_without_snapping_back() {
        let dir = temp_server_dir("wheel");
        let mut app = App::new(Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        });
        app.goto(View::Props);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert_eq!(app.list_scroll, 0);

        // Several wheel/touchpad ticks scroll the list even though the
        // selected row stays at the top.
        for _ in 0..4 {
            app.scroll_by(1);
            terminal.draw(|f| render(f, &mut app)).unwrap();
        }
        assert_eq!(app.list_scroll, 4, "wheel scroll must not snap back");

        // Scrolling back up returns to the top and clamps.
        for _ in 0..20 {
            app.scroll_by(-1);
            terminal.draw(|f| render(f, &mut app)).unwrap();
        }
        assert_eq!(app.list_scroll, 0);

        // Keyboard navigation resumes following the selection.
        app.scroll_by(5);
        app.move_selection(1);
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(
            app.list_scroll < 5,
            "keyboard must follow the selection again"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn properties_dropdown_has_inline_options() {
        let dir = std::env::temp_dir().join("mcctl-v2-props");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(
            dir.join("server.properties"),
            "online-mode=true\nmax-players=4\n",
        )
        .unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Props);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();

        // Rows are grouped by section, so find the row index by its payload key.
        let row_index = |app: &App, key: &str| {
            app.sections()
                .iter()
                .flat_map(|s| s.rows.iter())
                .position(|r| r.payload.as_deref() == Some(key))
                .unwrap()
        };

        // Boolean key -> true/false dropdown.
        app.list_selected = row_index(&app, "online-mode");
        app.activate();
        assert_eq!(
            app.dropdown.clone().unwrap(),
            vec!["true".to_string(), "false".to_string()]
        );
        app.dropdown_index = 1; // choose "false"
        app.choose_dropdown();
        let text = std::fs::read_to_string(dir.join("server.properties")).unwrap();
        assert!(text.contains("online-mode=false"), "{}", text);

        // Numeric key -> numeric presets, never true/false.
        terminal.draw(|f| render(f, &mut app)).unwrap();
        app.list_selected = row_index(&app, "max-players");
        app.activate();
        let numeric = app.dropdown.clone().unwrap();
        assert!(
            numeric.contains(&"4".to_string()) && numeric.contains(&"Custom…".to_string()),
            "{:?}",
            numeric
        );
        assert!(!numeric.contains(&"true".to_string()), "{:?}", numeric);
        app.dropdown_index = numeric.iter().position(|o| o == "8").unwrap();
        app.choose_dropdown();
        let text = std::fs::read_to_string(dir.join("server.properties")).unwrap();
        assert!(text.contains("max-players=8"), "{}", text);
    }

    #[test]
    fn properties_are_grouped_by_importance() {
        let dir = std::env::temp_dir().join("mcctl-v2-props-order");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(
            dir.join("server.properties"),
            "motd=My Server\nserver-ip=127.0.0.1\nserver-port=25565\nview-distance=10\nsimulation-distance=10\n\
             gamemode=survival\nlevel-name=world\nenable-rcon=false\nrcon.port=25575\nweird-key=1\n",
        )
        .unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Props);
        let sections = app.sections();
        let titles: Vec<&str> = sections.iter().map(|s| s.title).collect();
        assert_eq!(titles[0], "SERVER");
        assert!(titles.contains(&"PERFORMANCE"));
        assert!(titles.contains(&"GAMEPLAY"));
        assert!(titles.contains(&"REMOTE CONSOLE"));
        // Less-known categories are hidden until the ADVANCED toggle is opened.
        assert!(!titles.contains(&"ADVANCED"));
        assert!(!titles.contains(&"MANAGEMENT"));
        assert!(!titles.contains(&"DISPLAY")); // switch is pinned above the list
        let server = &sections[0].rows;
        assert_eq!(server[0].payload.as_deref(), Some("motd"));
        assert_eq!(server[0].label, "Server name");
        assert_eq!(server[1].label, "Server icon");
        assert_eq!(server[2].payload.as_deref(), Some("server-ip"));
        assert_eq!(server[3].payload.as_deref(), Some("server-port"));
        let perf = sections.iter().find(|s| s.title == "PERFORMANCE").unwrap();
        assert_eq!(perf.rows[0].payload.as_deref(), Some("view-distance"));
        assert_eq!(perf.rows[1].payload.as_deref(), Some("simulation-distance"));
    }

    #[test]
    fn advanced_switch_reveals_inline_settings() {
        let dir = std::env::temp_dir().join("mcctl-v2-advanced");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(
            dir.join("server.properties"),
            "enable-jmx-monitoring=false\nbug-report-link=\nmanagement-server-enabled=false\nmotd=Server\n",
        )
        .unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Props);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(!app.sections().iter().any(|s| s.title == "ADVANCED"));

        let bar = app.advanced_rect.expect("switch bar must be drawn");
        let first_row_y = app.row_rects.iter().map(|(_, r)| r.y).min().unwrap();
        assert!(bar.y < first_row_y, "switch must be pinned above the list");
        app.click_at(Position {
            x: bar.x + 5,
            y: bar.y,
        });
        assert!(app.dropdown.is_none(), "the switch must not open a popup");
        assert!(app.is_advanced(View::Props));
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let sections = app.sections();
        assert!(sections.iter().any(|s| s.title == "ADVANCED"));
        assert!(sections.iter().any(|s| s.title == "MANAGEMENT"));
        let advanced = sections.iter().find(|s| s.title == "ADVANCED").unwrap();
        assert!(advanced.rows.iter().any(|r| r.label == "JMX monitoring"));
        assert!(advanced.rows.iter().any(|r| r.label == "Bug report link"));

        // Toggle again hides them, still using the pinned bar.
        let bar = app.advanced_rect.unwrap();
        app.click_at(Position {
            x: bar.x + 5,
            y: bar.y,
        });
        assert!(!app.is_advanced(View::Props));
    }

    #[test]
    fn advanced_is_remembered_per_page_and_reset_confirms() {
        let mut app = App::new(Config::default());
        app.goto(View::Settings);
        let basic: Vec<&str> = app.sections().iter().map(|s| s.title).collect();
        assert!(!basic.contains(&"SESSION"));
        app.action("advanced_toggle");
        assert!(app.is_advanced(View::Settings));
        let advanced: Vec<&str> = app.sections().iter().map(|s| s.title).collect();
        assert!(advanced.contains(&"SESSION"));

        // Another page keeps its own Basic/Advanced choice.
        app.goto(View::Props);
        assert!(!app.is_advanced(View::Props));
        app.goto(View::Settings);
        assert!(app.is_advanced(View::Settings));

        // Reset is destructive and asks before touching settings.
        app.action("reset");
        let (question, action) = app.confirm.clone().expect("reset must confirm");
        assert_eq!(action, "reset");
        assert!(question.to_lowercase().contains("reset"));
        assert!(confirm_is_destructive(&action));
        app.confirm_action(false);
        assert!(app.confirm.is_none());
    }

    #[test]
    fn backups_advanced_reveals_storage_controls() {
        let mut app = App::new(Config::default());
        app.goto(View::Backups);
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(app.advanced_rect.is_some());
        let basic: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(!basic.iter().any(|r| r.label == "Backup folder"));
        app.action("advanced_toggle");
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let rows: Vec<Row> = app.sections().into_iter().flat_map(|s| s.rows).collect();
        assert!(
            rows.iter()
                .any(|r| r.action.as_deref() == Some("set_backup_dir"))
        );
        assert!(rows.iter().any(|r| r.label == "Backups to keep"));
        // Storage rows are reachable by keyboard and drawn in the frame.
        app.list_selected = app.row_count - 1;
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert_eq!(app.list_selected, app.row_count - 1);
    }

    #[test]
    fn text_properties_stay_text_when_value_looks_boolean_or_numeric() {
        assert_eq!(prop_kind("motd", "true"), PropKind::Text);
        assert_eq!(prop_kind("level-seed", "12345"), PropKind::Text);
        assert_eq!(prop_kind("text-filtering-version", "1"), PropKind::Text);
        assert_eq!(prop_kind("online-mode", "false"), PropKind::Bool);
        assert_eq!(prop_kind("max-players", "4"), PropKind::Number);
        assert_eq!(prop_kind("difficulty", "normal"), PropKind::Choice);
        assert_eq!(prop_kind("some-future-bool", "true"), PropKind::Bool);
        assert_eq!(prop_kind("some-future-number", "7"), PropKind::Number);
        assert_eq!(prop_kind("some-future-text", "hello"), PropKind::Text);
    }

    #[test]
    fn console_completion_keeps_slash_and_argument_spacing() {
        let mut app = App::new(Config::default());
        app.console_input = "give st".into();
        app.complete_command();
        assert_eq!(app.console_input, "give stop");
        app.console_input = "/gi".into();
        app.complete_command();
        assert_eq!(app.console_input, "/give");
        app.console_input = "give ".into();
        app.complete_command();
        assert_eq!(app.console_input, "give ", "trailing space has no token");
    }

    #[test]
    fn restore_action_uses_last_selected_backup() {
        let dir = std::env::temp_dir().join(format!("mcctl-restore-sel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Backups);
        app.snapshot.backups = Arc::new(vec![BackupInfo {
            name: "20260101-000000".into(),
            created: "2026-01-01 00:00:00".into(),
            size: 1,
            path: dir.join("backups/20260101-000000"),
            full: false,
        }]);
        // Cursor is on the "restore selected" action row after moving off the
        // backup row; the remembered backup must still be restored.
        app.list_selected = 1;
        app.selected_backup = Some("20260101-000000".into());
        app.action("restore");
        let (question, action) = app.confirm.clone().expect("restore confirmation");
        assert!(question.contains("20260101-000000"));
        assert_eq!(action, "restore:20260101-000000");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn string_property_opens_editor_not_boolean_dropdown() {
        let dir = std::env::temp_dir().join("mcctl-v2-props-string");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(
            dir.join("server.properties"),
            "initial-disabled-packs=betterend\\:nourish_extensions,betternether\\:vanillaexcavators_extensions\n",
        )
        .unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Props);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        app.list_selected = app
            .sections()
            .iter()
            .flat_map(|s| s.rows.iter())
            .position(|r| r.payload.as_deref() == Some("initial-disabled-packs"))
            .unwrap();
        app.activate();
        assert!(
            app.dropdown.is_none(),
            "strings must not open a boolean dropdown"
        );
        assert!(
            matches!(app.input, InputTarget::Field(ref k) if k.starts_with("prop:initial-disabled-packs"))
        );
    }
}
#[cfg(test)]
mod interactions {
    use super::*;
    use ratatui::backend::TestBackend;

    #[test]
    fn click_chevron_opens_dropdown() {
        let dir = std::env::temp_dir().join("mcctl-click-debug");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(
            dir.join("server.properties"),
            "enable-status=true\nmax-players=4\n",
        )
        .unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Props);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        // enable-status is a boolean row: clicking anywhere on it opens the dropdown.
        let bool_row = app
            .sections()
            .iter()
            .flat_map(|s| s.rows.iter())
            .position(|r| r.payload.as_deref() == Some("enable-status"))
            .unwrap();
        let rect = app
            .row_rects
            .iter()
            .find(|(i, _)| *i == bool_row)
            .unwrap()
            .1;
        app.click_at(Position {
            x: rect.x + rect.width / 2,
            y: rect.y,
        });
        assert!(
            app.dropdown.is_some(),
            "clicking a value row must open the dropdown"
        );

        // A text row opens the editor instead.
        app.dropdown = None;
        let text_row = app
            .sections()
            .iter()
            .flat_map(|s| s.rows.iter())
            .position(|r| r.payload.as_deref() == Some("motd"));
        if let Some(text_row) = text_row {
            let rect = app
                .row_rects
                .iter()
                .find(|(i, _)| *i == text_row)
                .unwrap()
                .1;
            app.click_at(Position {
                x: rect.x + rect.width / 2,
                y: rect.y,
            });
            assert!(matches!(app.input, InputTarget::Field(_)));
            app.input = InputTarget::None;
        }
    }

    #[test]
    fn typed_text_is_visible() {
        let dir = std::env::temp_dir().join("mcctl-typing-debug");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("server.properties"), "motd=hello\n").unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut app = App::new(cfg);
        app.goto(View::Props);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        app.activate(); // motd is text -> edit field
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        println!(
            "{}",
            text.lines()
                .find(|l| l.contains("motd") || l.contains("hello"))
                .unwrap_or("(motd row missing)")
        );
        assert!(
            text.contains("hellox") || text.contains("xhello"),
            "typed text must be visible"
        );
    }
}
