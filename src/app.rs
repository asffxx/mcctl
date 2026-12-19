//! mcctl UI v2 — OpenCode-inspired shell: one scrollable column of labelled sections.
use crate::agents::{self, Agent};
use crate::backups::{self, BackupInfo};
use crate::config::Config;
use crate::core::{self, Ping, PlayerEvent, ProcInfo};
use crate::dialog::{self, FileFilter};
use crate::icons;
use crate::themes::{self, Palette};
use crate::update::{self, UpdateInfo};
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
use std::collections::VecDeque;
use std::io::Stdout;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

type Term = Terminal<CrosstermBackend<Stdout>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
    Settings,
    Setup,
}

const NAV: &[(View, &str, &str)] = &[
    (View::Dash, "Dashboard", "1"),
    (View::Console, "Console", "2"),
    (View::Players, "Players", "3"),
    (View::Agents, "Agents", "4"),
    (View::Logs, "Logs", "5"),
    (View::Backups, "Backups", "6"),
    (View::Mods, "Mods", "7"),
    (View::Props, "Properties", "8"),
    (View::Doctor, "Doctor", "9"),
    (View::Settings, "Settings", "0"),
    (View::Setup, "Setup", "s"),
];

#[derive(Clone)]
struct Row {
    label: String,
    value: String,
    action: Option<String>,
    dropdown: bool,
    /// Identifier the action operates on (e.g. the exact property key).
    payload: Option<String>,
}
impl Row {
    fn plain(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            action: None,
            dropdown: false,
            payload: None,
        }
    }
    fn action(label: impl Into<String>, value: impl Into<String>, id: &str) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            action: Some(id.into()),
            dropdown: false,
            payload: None,
        }
    }
    fn dropdown(label: impl Into<String>, value: impl Into<String>, id: &str) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            action: Some(id.into()),
            dropdown: true,
            payload: None,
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
        }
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
    Setting(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InputTarget {
    None,
    Console,
    Search,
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
    /// Self-update finished.
    UpdateDone(Result<String, String>),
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
    show_advanced: bool,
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
    /// Keys hidden behind the ADVANCED section, in display order.
    fn advanced_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = PROP_META
            .iter()
            .filter(|(_, category, _)| ADVANCED_CATEGORIES.contains(category))
            .filter(|(key, _, _)| self.props.iter().any(|(k, _)| k == key))
            .map(|(key, _, _)| key.to_string())
            .collect();
        // Unknown/future keys also land in ADVANCED, so count them too.
        for (key, _) in &self.props {
            if ADVANCED_CATEGORIES.contains(&prop_category(key).0) && !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        keys
    }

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
            show_advanced: false,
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
        if view == View::Console {
            // Opening the console puts you straight at the prompt.
            self.input = InputTarget::Console;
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
                actions.push(Row::action("backup", "create backup", "backup_new"));
                actions.push(Row::action("console", "open console", "console"));
                if let Some(info) = &self.update {
                    actions.push(Row::action(
                        "update",
                        format!("update to v{}", info.version),
                        "update_apply",
                    ));
                }
                let activity = if self.snapshot.events.is_empty() {
                    vec![Row::plain("activity", "no player events yet")]
                } else {
                    self.snapshot
                        .events
                        .iter()
                        .take(12)
                        .map(|e| Row::plain(e.time.clone(), format!("{} {}", e.player, e.action)))
                        .collect()
                };
                vec![
                    Section {
                        title: "ACTIONS",
                        rows: actions,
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
                    vec![Row::plain(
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
                let activity: Vec<Row> = if self.snapshot.events.is_empty() {
                    vec![Row::plain("", "no player events yet")]
                } else {
                    self.snapshot
                        .events
                        .iter()
                        .take(12)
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
                    vec![Row::plain("", "no agents detected")]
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
                    vec![Row::plain("", "no public URLs")]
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
                let mut rows: Vec<Row> = self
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
                    })
                    .collect();
                if rows.is_empty() {
                    rows.push(Row::plain("backups", "none yet"));
                }
                let out = vec![
                    Section {
                        title: "ACTIONS",
                        rows: vec![
                            Row::action("create", "new backup", "backup_new"),
                            Row::action("restore", "restore selected", "restore"),
                            Row::action("prune", "prune old", "prune"),
                        ],
                    },
                    Section {
                        title: "BACKUPS",
                        rows,
                    },
                ];
                out
            }
            View::Mods => {
                let cfg = self.cfg();
                let mut names: Vec<String> = std::fs::read_dir(cfg.sp(&["mods"]))
                    .map(|d| {
                        d.flatten()
                            .filter_map(|e| {
                                e.path()
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                            })
                            .filter(|n| n.ends_with(".jar"))
                            .collect()
                    })
                    .unwrap_or_default();
                names.sort();
                let rows: Vec<Row> = if names.is_empty() {
                    vec![Row::plain("", "no mods found in mods/")]
                } else {
                    names
                        .into_iter()
                        .map(|n| Row::plain(n.clone(), crate::app::mod_version(&n)))
                        .collect()
                };
                vec![Section {
                    title: "INSTALLED MODS",
                    rows,
                }]
            }
            View::Props => {
                // Group by category, ordered by importance (see CATEGORY_ORDER).
                type RankedRows = Vec<(usize, String, Row)>;
                let mut categories: Vec<&'static str> = CATEGORY_ORDER.to_vec();
                if self.show_advanced {
                    categories.extend(ADVANCED_CATEGORIES.iter().copied());
                }
                let mut grouped: Vec<(&'static str, RankedRows)> = categories
                    .into_iter()
                    .map(|title| (title, Vec::new()))
                    .collect();
                for (key, value) in &self.props {
                    let (title, rank) = prop_category(key);
                    if !self.show_advanced && ADVANCED_CATEGORIES.contains(&title) {
                        continue;
                    }
                    let editing = matches!(&self.input,
                        InputTarget::Field(field) if field == &format!("prop:{}", key));
                    let shown = if editing {
                        format!("{}█", self.edit_buffer)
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
            View::Settings => {
                let mut sections = vec![
                    Section {
                        title: "SERVER",
                        rows: vec![
                            Row::action(
                                "Server folder",
                                self.cfg().server_dir.clone(),
                                "set_server_dir",
                            ),
                            Row::action("Java binary", self.cfg().java.clone(), "set_java"),
                            Row::action(
                                "JVM arguments",
                                self.cfg().jvm_args.clone(),
                                "set_jvm_args",
                            ),
                            Row::dropdown("Server jar", self.cfg().jar.clone(), "set_jar"),
                        ],
                    },
                    Section {
                        title: "SESSION",
                        rows: vec![
                            Row::action(
                                "tmux session",
                                self.cfg().tmux_session.clone(),
                                "set_tmux_session",
                            ),
                            Row::action("Ping host", self.cfg().ping_host.clone(), "set_ping_host"),
                            Row::action(
                                "Ping port",
                                self.cfg().ping_port.to_string(),
                                "set_ping_port",
                            ),
                            Row::dropdown(
                                "Console mode",
                                self.cfg().console_mode.clone(),
                                "set_mode",
                            ),
                        ],
                    },
                    Section {
                        title: "BACKUPS & UI",
                        rows: vec![
                            Row::action(
                                "Backup folder",
                                self.cfg().backup_dir.clone(),
                                "set_backup_dir",
                            ),
                            Row::dropdown(
                                "Backups to keep",
                                self.cfg().backup_keep.to_string(),
                                "keep",
                            ),
                            Row::dropdown("Theme", self.palette.clone(), "theme"),
                            Row::dropdown("Icons", self.cfg().ui_icons.clone(), "icons"),
                        ],
                    },
                    Section {
                        title: "ACTIONS",
                        rows: vec![
                            Row::action("save", "save settings", "save"),
                            Row::action("reset", "reset to detected defaults", "reset"),
                        ],
                    },
                ];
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
                                row.value = format!("{}█", self.edit_buffer);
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
            Some("advanced_toggle") => {
                // A switch, not a popup: toggle inline so all rows stay visible.
                self.show_advanced = !self.show_advanced;
                self.notify(format!(
                    "advanced  {}",
                    if self.show_advanced { "on" } else { "off" }
                ));
            }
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
            "console" => self.goto(View::Console),
            "scan" => self.refresh_agents(),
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
            "advanced_toggle" => {
                self.show_advanced = !self.show_advanced;
                self.notify(format!(
                    "advanced  {}",
                    if self.show_advanced { "on" } else { "off" }
                ));
            }
            "save" => {
                let result = { self.cfg().save() };
                self.notify(match result {
                    Ok(_) => "settings saved".into(),
                    Err(e) => e.to_string(),
                });
            }
            "reset" => {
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
        if action == "force_stop" {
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
        if let Some(key) = field.strip_prefix("prop:") {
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
        // Keep the prompt focused so several commands can be sent in a row.
        self.input = InputTarget::Console;
        self.list_scroll = 0;
        self.dirty = true;
    }

    // ---------- events ----------

    fn click_at(&mut self, pos: Position) {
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
        if self.view == View::Props
            && self
                .advanced_rect
                .is_some_and(|r| pos.y == r.y && pos.x >= r.x && pos.x < r.x + r.width)
        {
            self.action("advanced_toggle");
            return;
        }
        if let Some((index, _)) = closest(&self.row_rects, pos) {
            // Any click on a row selects and activates it (dropdown rows open
            // their value menu, action rows run, plain rows do nothing).
            self.follow_selection = true;
            self.list_selected = *index;
            self.activate();
            return;
        }
        if self.view == View::Console {
            self.input = InputTarget::Console;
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
                    self.dirty = true;
                }
                KeyCode::Enter => {
                    let target = self.input.clone();
                    match target {
                        InputTarget::Console => self.send_console(),
                        InputTarget::Search => {
                            self.log_pattern = self.edit_buffer.clone();
                            self.input = InputTarget::None;
                            self.dirty = true;
                        }
                        InputTarget::Field(field) => {
                            let value = self.edit_buffer.clone();
                            self.commit_field(field, value);
                        }
                        InputTarget::None => {}
                    }
                }
                KeyCode::Backspace => {
                    if self.input == InputTarget::Console {
                        self.console_input.pop();
                    } else {
                        self.edit_buffer.pop();
                    }
                    self.dirty = true;
                }
                KeyCode::Char(c) => {
                    if self.input == InputTarget::Console {
                        self.console_input.push(c);
                    } else {
                        self.edit_buffer.push(c);
                    }
                    self.dirty = true;
                }
                KeyCode::Tab if self.input == InputTarget::Console => self.complete_command(),
                KeyCode::End if self.input == InputTarget::Console => {
                    self.list_scroll = 0;
                    self.dirty = true;
                }
                _ => {}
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
            KeyCode::Char('a') if self.view == View::Props => self.action("advanced_toggle"),
            KeyCode::Char('a') if self.view == View::Setup => self.action("autodetect"),
            KeyCode::Tab if self.view == View::Console => self.complete_command(),
            KeyCode::Char('r') if self.view == View::Backups => self.action("backup_new"),
            KeyCode::Char('c') if self.view == View::Backups => self.action("backup_new"),
            KeyCode::Char('r') if self.view == View::Agents => self.action("scan"),
            KeyCode::Char('r') if self.view == View::Doctor => self.action("doctor_rerun"),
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
            self.open_notes(info.version, info.notes, true);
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
        self.dirty = true;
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
                    self.snapshot.events = s.events;
                    self.snapshot.mod_count = s.mod_count;
                    self.dirty = true;
                }
                Msg::Agents(found, urls) => {
                    self.snapshot.agents = found;
                    self.snapshot.urls = urls;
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
                        MouseEventKind::Down(MouseButton::Left) => self.click_at(pos),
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

fn mod_version(filename: &str) -> String {
    let stem = filename.strip_suffix(".jar").unwrap_or(filename);
    stem.split('-')
        .rev()
        .find(|p| {
            p.chars()
                .next()
                .map(|c| c.is_ascii_digit())
                .unwrap_or(false)
        })
        .unwrap_or("—")
        .to_string()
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
    let mut log_pos = {
        let g = cfg.read().unwrap_or_else(|e| e.into_inner());
        std::fs::metadata(core::latest_log(&g))
            .map(|m| m.len())
            .unwrap_or(0)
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
    loop {
        let (events, log_file) = {
            let g = cfg.read().unwrap_or_else(|e| e.into_inner());
            (core::player_events(&g, 12), core::latest_log(&g))
        };
        // /proc only changes when the server starts or stops; 2 s is plenty.
        if last_procs.elapsed() >= Duration::from_secs(2) {
            let g = cfg.read().unwrap_or_else(|e| e.into_inner());
            procs = core::find_server_processes(&g);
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
        let (lines, pos) = core::read_from(&log_file, log_pos);
        log_pos = pos;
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

fn render(f: &mut Frame, app: &mut App) {
    let c = Colors::new(app.theme());
    let area = f.area();
    f.render_widget(Block::default().style(Style::new().bg(c.background)), area);
    let shell = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(area);
    render_header(f, app, shell[0], &c);
    let body = Layout::horizontal([Constraint::Length(26), Constraint::Min(0)]).split(shell[1]);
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
                        .fg(c.success)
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
        Span::styled(fit(server_name, 28), bold(c.foreground)),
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
        View::Backups | View::Mods | View::Props | View::Doctor => "server",
        View::Settings | View::Setup => "system",
    }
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
    let compact = area.height < 20;
    let mut y = area.y + 4;
    let mut last_group = "";
    for (view, label, key) in NAV.iter() {
        let group = nav_group(*view);
        if group != last_group {
            if !last_group.is_empty() && !compact {
                y += 1;
            }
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
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(group, heading_style)))
                    .style(Style::new().bg(c.surface)),
                Rect::new(area.x + 2, y, area.width.saturating_sub(4), 1),
            );
            y += 1;
            last_group = group;
        }
        let active = *view == app.view;
        let rect = Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1);
        let base = Style::new().bg(if active { c.background } else { c.surface });
        if active {
            f.render_widget(Paragraph::new(" ").style(base), rect);
        }
        let label_cap = rect.width.saturating_sub(7) as usize;
        let content = Rect::new(rect.x, y, rect.width.saturating_sub(3), 1);
        let line = Line::from(vec![
            Span::styled(
                if active { "▏" } else { " " },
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
                fit(*label, label_cap),
                if active {
                    bold(c.foreground)
                } else {
                    style(c.muted)
                },
            ),
        ]);
        f.render_widget(Paragraph::new(line).style(base), content);
        let key_rect = Rect::new(rect.x + rect.width.saturating_sub(3), y, 2, 1);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                *key,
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
        app.nav_rects.push((*view, rect));
        y += 1;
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
        "Doctor" => "doctor",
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
        View::Settings => " ↑↓: move · Enter: value ▾ · wheel: scroll · Ctrl+C: quit",
        View::Backups => {
            " ↑↓: move · Enter: restore · c: new backup · wheel: scroll · Ctrl+C: quit"
        }
        View::Doctor => " ↑↓: move · Enter/r: rerun checks · wheel: scroll · Ctrl+C: quit",
        View::Setup => " ↑↓: move · Enter: run action · a: autodetect · wheel: scroll",
        View::Mods => " ↑↓: move · wheel: scroll · Ctrl+T: theme · Ctrl+C: quit",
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
    let action_rows: Vec<Row> = sections.first().map(|s| s.rows.clone()).unwrap_or_default();
    let activity_rows: Vec<Row> = sections.get(1).map(|s| s.rows.clone()).unwrap_or_default();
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
        let max_w = area.width.saturating_sub(5) as usize;
        let mut text = app.console_input.clone();
        if text.chars().count() > max_w {
            let skip = text.chars().count() - max_w;
            text = text.chars().skip(skip).collect();
        }
        vec![
            Span::styled(" › ", bold(c.accent)),
            Span::styled(text, bold(c.foreground)),
            Span::styled("█", bold(c.accent)),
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
        format!("[ {}█ ]", fit(app.edit_buffer.clone(), 18))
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
fn sel_bar(c: &Colors, selected: bool) -> Span<'static> {
    Span::styled(
        if selected { " ▏" } else { "  " },
        bold(if selected { c.accent } else { c.muted }),
    )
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
    f.render_widget(Paragraph::new(Line::from(header)), parts[0]);
    render_divider(f, parts[1], c);
    parts[2]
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
        lines.push((
            None,
            Line::from(Span::styled(
                format!(" {}", section.title.to_lowercase()),
                bold(c.accent),
            )),
        ));
        if section.title == "ACTIONS" {
            for row in &section.rows {
                let i = index;
                index += 1;
                let sel = i == selected;
                lines.push((
                    Some(i),
                    Line::from(vec![
                        Span::styled("  ", style(c.muted)),
                        Span::styled(format!("[ {} ]", row.value), chip_style(c, sel)),
                    ]),
                ));
            }
        } else if section.rows.iter().all(|r| r.label.is_empty()) {
            for row in &section.rows {
                let i = index;
                index += 1;
                let sel = i == selected;
                lines.push((
                    Some(i),
                    Line::from(vec![
                        sel_bar(c, sel),
                        Span::styled(
                            fit(row.value.clone(), width.saturating_sub(3)),
                            if sel {
                                bold(c.accent)
                            } else {
                                style(c.foreground)
                            },
                        ),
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
                    Span::styled(
                        padded,
                        if sel {
                            bold(c.accent)
                        } else {
                            style(c.foreground)
                        },
                    ),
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
        lines.push((None, Line::from("")));
    }
    (lines, index)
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
    let parts = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(body);
    let toolbar = parts[0];
    let list_area = parts[1];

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
            let detail_w = (area.width as usize).saturating_sub(row.label.chars().count() + 9);
            lines.push((
                Some(i),
                Line::from(vec![
                    sel_bar(c, selected),
                    Span::styled(
                        row.label.clone(),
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

    app.row_count = action_rows.len() + if has_backups { backup_rows.len() } else { 0 };
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }
    if app.list_selected >= action_rows.len()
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
        spans.push(Span::styled(chip, chip_style(c, i == app.list_selected)));
        spans.push(Span::styled("  ", style(c.muted)));
        app.row_rects.push((i, Rect::new(x, toolbar.y, w, 1)));
        x = x.saturating_add(w + 2);
    }
    f.render_widget(Paragraph::new(Line::from(spans)), toolbar);
}

/// Mods — pinned header with count and total size, then the installed jar list
/// with extracted versions, or a calm empty state.
fn render_mods(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let sections = app.sections();
    let rows: Vec<Row> = sections.first().map(|s| s.rows.clone()).unwrap_or_default();
    let has_mods = rows.first().map(|r| !r.label.is_empty()).unwrap_or(false);
    let count = if has_mods { rows.len() } else { 0 };
    let mods_dir = app.cfg().sp(&["mods"]);
    let total: u64 = rows
        .iter()
        .filter(|r| !r.label.is_empty())
        .map(|r| {
            std::fs::metadata(mods_dir.join(&r.label))
                .map(|m| m.len())
                .unwrap_or(0)
        })
        .sum();
    let mut header = vec![
        Span::styled(" Mods", bold(c.accent)),
        Span::styled(format!("   {} installed", count), bold(c.foreground)),
    ];
    if has_mods {
        header.push(Span::styled(
            format!("   ·   {}", backups::human_size(total)),
            style(c.muted),
        ));
    }
    let body = page_header(f, area, c, header, Some(("mods/ ".into(), bold(c.muted))));

    let mut lines: Vec<(Option<usize>, Line<'static>)> =
        vec![(None, Line::from(Span::styled(" installed", bold(c.accent))))];
    if has_mods {
        let version_w = rows
            .iter()
            .map(|r| r.value.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(4, 14);
        let name_w = (area.width as usize).saturating_sub(version_w + 8);
        for (i, row) in rows.iter().enumerate() {
            let selected = i == app.list_selected;
            let shown = fit(row.label.clone(), name_w);
            let pad = name_w.saturating_sub(shown.chars().count()) + 1;
            lines.push((
                Some(i),
                Line::from(vec![
                    sel_bar(c, selected),
                    Span::styled(
                        shown,
                        if selected {
                            bold(c.foreground)
                        } else {
                            style(c.foreground)
                        },
                    ),
                    Span::styled(" ".repeat(pad), style(c.muted)),
                    Span::styled(
                        fit(row.value.clone(), version_w),
                        if selected {
                            bold(c.accent)
                        } else {
                            style(c.muted)
                        },
                    ),
                ]),
            ));
        }
        app.row_count = rows.len();
    } else {
        let msg = rows
            .first()
            .map(|r| r.value.clone())
            .unwrap_or_else(|| "no mods found in mods/".into());
        lines.push((
            Some(0),
            Line::from(vec![
                Span::styled("  ", style(c.muted)),
                Span::styled(msg, style(c.muted).add_modifier(Modifier::ITALIC)),
            ]),
        ));
        app.row_count = 1;
    }
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }
    paint_lines(f, app, body, lines);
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
        Span::styled(" Properties", bold(c.accent)),
        Span::styled(
            format!("   {} key{}", keys, if keys == 1 { "" } else { "s" }),
            bold(c.foreground),
        ),
    ]);
    f.render_widget(Paragraph::new(header), parts[0]);
    render_divider(f, parts[1], c);
    render_props_switch(f, app, parts[2], c);
    let (lines, index) = form_lines(&sections, app.list_selected, area.width as usize, c);
    app.row_count = index;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }
    paint_lines(f, app, parts[3], lines);
}

/// Pinned switch at the top of Properties: reveals the less-known settings
/// inline without leaving the tab.
fn render_props_switch(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let hidden = app.advanced_keys().len();
    let (mark, state, state_color) = if app.show_advanced {
        ("[x]", "on", c.success)
    } else {
        ("[ ]", "off", c.muted)
    };
    let line = Line::from(vec![
        Span::styled(" advanced settings", bold(c.accent)),
        Span::styled(format!("   {} {}", mark, state), bold(state_color)),
        Span::styled(
            if app.show_advanced {
                "   showing all".to_string()
            } else {
                format!("   {} hidden", hidden)
            },
            style(c.muted),
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
    app.advanced_rect = Some(area);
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

/// Settings — pinned header and grouped key/value form with inline value
/// dropdowns and action chips.
fn render_settings(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let sections = app.sections();
    let path = Config::path().to_string_lossy().into_owned();
    let body = page_header(
        f,
        area,
        c,
        vec![
            Span::styled(" Settings", bold(c.accent)),
            Span::styled(format!("   {}", fit(path, 44)), style(c.muted)),
        ],
        Some(("Ctrl+S save ".into(), bold(c.muted))),
    );
    let (lines, index) = form_lines(&sections, app.list_selected, area.width as usize, c);
    app.row_count = index;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }
    paint_lines(f, app, body, lines);
}

/// Setup — pinned header, quick-start guide and clickable action chips.
fn render_setup(f: &mut Frame, app: &mut App, area: Rect, c: &Colors) {
    let sections = app.sections();
    let body = page_header(
        f,
        area,
        c,
        vec![
            Span::styled(" Setup", bold(c.accent)),
            Span::styled("   quick start", bold(c.foreground)),
        ],
        Some(("a: autodetect ".into(), bold(c.muted))),
    );
    let (lines, index) = form_lines(&sections, app.list_selected, area.width as usize, c);
    app.row_count = index;
    if app.list_selected >= app.row_count {
        app.list_selected = app.row_count.saturating_sub(1);
    }
    paint_lines(f, app, body, lines);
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
                        .bg(c.error)
                        .fg(c.background)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::new().bg(c.surface).fg(c.foreground)
                }),
            r,
        );
    }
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
        assert!(empty.contains("[ restore selected ]"));
        assert!(empty.contains("[ prune old ]"));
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
        assert!(text.contains("fabric-api-0.92.2.jar"));
        assert!(text.contains("0.92.2"));
        assert!(text.contains("sodium-0.5.11.jar"));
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
        assert!(settings.contains("Settings"));
        assert!(settings.contains("server"));
        assert!(settings.contains("session"));
        assert!(settings.contains("backups & ui"));
        assert!(settings.contains("Server folder"));
        assert!(settings.contains("Java binary"));
        assert!(settings.contains("Server jar"));
        assert!(settings.contains("Theme"));
        assert!(settings.contains("▾"));
        assert!(settings.contains("[ save settings ]"));
        assert!(settings.contains("[ reset to detected defaults ]"));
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
        assert!(text.contains("system"));
        assert!(text.contains("Dashboard"));
        assert!(text.contains("Setup"));
        assert_eq!(app.nav_rects.len(), NAV.len());

        // Active nav row uses the subtle background + accent bar.
        let (_, dash_rect) = app
            .nav_rects
            .iter()
            .find(|(view, _)| *view == View::Dash)
            .unwrap();
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(dash_rect.x, dash_rect.y)].symbol(), "▏");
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
        assert!(app.show_advanced);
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
        assert!(!app.show_advanced);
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
