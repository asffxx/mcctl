//! Fast core: server ping, process scan (Linux /proc, Windows sysinfo), tmux
//! console on Linux, RCON console, logs and properties.
use crate::config::Config;
use serde_json::Value;
use std::io::{Read, Seek, Write};
use std::net::{TcpStream, ToSocketAddrs};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Protocol data retained for future JSON export / agent API.
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct Ping {
    pub ok: bool,
    pub online: u32,
    pub max: u32,
    pub players: Vec<String>,
    pub version: String,
    pub motd: String,
    pub latency_ms: i64,
    pub error: String,
}

fn strip_codes(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '§' {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

fn put_varint(mut n: usize, out: &mut Vec<u8>) {
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        out.push(if n == 0 { b } else { b | 0x80 });
        if n == 0 {
            break;
        }
    }
}

fn get_varint(stream: &mut TcpStream) -> std::io::Result<usize> {
    let mut value = 0usize;
    for i in 0..5 {
        let mut b = [0u8; 1];
        stream.read_exact(&mut b)?;
        value |= ((b[0] & 0x7f) as usize) << (7 * i);
        if b[0] & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "varint too long",
    ))
}

fn get_string(stream: &mut TcpStream) -> std::io::Result<String> {
    let len = get_varint(stream)?;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn slp_ping(host: &str, port: u16, timeout_ms: u64) -> Ping {
    let started = Instant::now();
    let timeout = Duration::from_millis(timeout_ms);
    let result = (|| -> std::io::Result<Value> {
        let addrs: Vec<_> = (host, port).to_socket_addrs()?.collect();
        let mut last_err = None;
        let mut stream = None;
        for addr in &addrs {
            match TcpStream::connect_timeout(addr, timeout) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let mut stream = match stream {
            Some(s) => s,
            None => {
                return Err(last_err.unwrap_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::AddrNotAvailable, "no address resolved")
                }));
            }
        };
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let mut handshake = Vec::new();
        put_varint(0, &mut handshake);
        put_varint(47, &mut handshake);
        let host_bytes = host.as_bytes();
        put_varint(host_bytes.len(), &mut handshake);
        handshake.extend_from_slice(host_bytes);
        handshake.extend_from_slice(&port.to_be_bytes());
        put_varint(1, &mut handshake);
        let mut packet = Vec::new();
        put_varint(handshake.len(), &mut packet);
        packet.extend_from_slice(&handshake);
        stream.write_all(&packet)?;
        stream.write_all(&[0x01, 0x00])?;
        let _len = get_varint(&mut stream)?;
        let id = get_varint(&mut stream)?;
        if id != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "bad packet",
            ));
        }
        let text = get_string(&mut stream)?;
        serde_json::from_str(&text)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    })();
    match result {
        Ok(data) => {
            let players_obj = data.get("players").cloned().unwrap_or(Value::Null);
            let sample = players_obj
                .get("sample")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let names = sample
                .iter()
                .filter_map(|p| p.get("name").and_then(Value::as_str))
                .map(strip_codes)
                .collect();
            let version = data
                .get("version")
                .and_then(|v| v.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            let motd = match data.get("description") {
                Some(Value::String(s)) => strip_codes(s),
                Some(Value::Object(o)) => {
                    let mut text = String::new();
                    if let Some(extra) = o.get("extra").and_then(Value::as_array) {
                        for item in extra {
                            if let Some(t) = item.get("text").and_then(Value::as_str) {
                                text.push_str(&strip_codes(t));
                            }
                        }
                    }
                    if let Some(t) = o.get("text").and_then(Value::as_str) {
                        text.push_str(&strip_codes(t));
                    }
                    text
                }
                _ => String::new(),
            };
            Ping {
                ok: true,
                online: players_obj
                    .get("online")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32,
                max: players_obj.get("max").and_then(Value::as_u64).unwrap_or(0) as u32,
                players: names,
                version,
                motd: motd.trim().to_string(),
                latency_ms: started.elapsed().as_millis() as i64,
                error: String::new(),
            }
        }
        Err(e) => Ping {
            error: e.to_string(),
            ..Ping::default()
        },
    }
}

/// Process metadata kept for the planned inspector view.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct ProcInfo {
    pub pid: u32,
    pub cmd: String,
    pub rss_kb: u64,
    pub started: u64,
    pub cwd: String,
}
impl ProcInfo {
    pub fn uptime(&self) -> u64 {
        if self.started == 0 {
            return 0;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        now.saturating_sub(self.started)
    }
}

/// Convert a process start time to a Unix timestamp in seconds.
/// Returns `None` if it cannot be read.
#[cfg(unix)]
pub fn process_start_unix(pid: u32) -> Option<u64> {
    // Linux: `/proc/<pid>/stat` field 22 is clock ticks since boot.
    let stat = read_proc_string(PathBuf::from(format!("/proc/{}/stat", pid)))?;
    let rest = stat.rsplit_once(')').map(|(_, r)| r).unwrap_or(&stat);
    let ticks: u64 = rest.split_whitespace().nth(19)?.parse().ok()?;
    let uptime_text = std::fs::read_to_string("/proc/uptime").ok()?;
    let uptime: f64 = uptime_text.split_whitespace().next()?.parse().ok()?;
    // Linux USER_HZ is 100 on all mainstream architectures.
    let age = (uptime - ticks as f64 / 100.0).max(0.0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(now.saturating_sub(age as u64))
}

#[cfg(windows)]
#[cfg_attr(windows, allow(dead_code))]
pub fn process_start_unix(pid: u32) -> Option<u64> {
    use sysinfo::{Pid, System};
    let system = System::new_all().ok()?;
    system.process(Pid::from_u32(pid)).map(|p| p.start_time())
}

#[cfg(unix)]
fn read_proc_string(path: PathBuf) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(
        String::from_utf8_lossy(&bytes)
            .replace('\0', " ")
            .trim()
            .to_string(),
    )
}

/// One process as reported by the OS, before any filtering.
#[derive(Debug, Clone)]
pub(crate) struct RawProc {
    pub pid: u32,
    /// Executable basename, lowercased, without `.exe`.
    pub exe: String,
    pub argv: Vec<String>,
    pub cwd: String,
    pub rss_kb: u64,
    pub started: u64,
}

/// Lowercase basename of an executable path, without a `.exe` suffix.
pub(crate) fn base_exe(path: &str) -> String {
    let name = std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
        .to_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// Normalize a Windows path for comparison: drop the `\\?\` verbatim
/// prefix (canonicalize adds it), unify separators and lowercase it.
fn normalize_dir(path: &str) -> String {
    let path = path.trim_end_matches(['/', '\\']);
    let path = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    };
    path.replace('/', "\\").to_lowercase()
}

/// Compare two absolute directory paths (case-insensitively on Windows).
pub(crate) fn same_dir(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        normalize_dir(a) == normalize_dir(b)
    } else {
        a.trim_end_matches('/') == b.trim_end_matches('/')
    }
}

#[cfg(unix)]
pub(crate) fn raw_processes() -> Vec<RawProc> {
    let mut out = Vec::new();
    let entries = match std::fs::read_dir("/proc") {
        Ok(e) => e,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let raw = match std::fs::read(entry.path().join("cmdline")) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let argv: Vec<String> = raw
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        if argv.is_empty() {
            continue;
        }
        let exe = std::fs::read_link(entry.path().join("exe"))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| argv[0].clone());
        let cwd = std::fs::read_link(entry.path().join("cwd"))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        // statm field 2 is resident pages; mainstream pages are 4 KiB.
        let rss_kb = read_proc_string(entry.path().join("statm"))
            .and_then(|s| {
                s.split_whitespace()
                    .nth(1)
                    .and_then(|v| v.parse::<u64>().ok())
            })
            .map(|pages| pages * 4)
            .unwrap_or(0);
        let started = process_start_unix(pid).unwrap_or(0);
        out.push(RawProc {
            pid,
            exe: base_exe(&exe),
            argv,
            cwd,
            rss_kb,
            started,
        });
    }
    out
}

#[cfg(windows)]
pub(crate) fn raw_processes() -> Vec<RawProc> {
    use sysinfo::System;
    let Ok(system) = System::new_all() else {
        return Vec::new();
    };
    system
        .processes()
        .iter()
        .map(|(pid, p)| {
            let mut argv: Vec<String> = p
                .cmd()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let name = p.name().to_string_lossy().into_owned();
            if argv.is_empty() {
                argv.push(name.clone());
            }
            let exe = p
                .exe()
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap_or_else(|| argv[0].clone());
            RawProc {
                pid: pid.as_u32(),
                exe: base_exe(&exe),
                argv,
                cwd: p
                    .cwd()
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                rss_kb: p.memory() / 1024,
                started: p.start_time(),
            }
        })
        .collect()
}

pub fn find_server_processes(cfg: &Config) -> Vec<ProcInfo> {
    let server_path = cfg.sp(&[]);
    let server_dir = std::fs::canonicalize(&server_path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| server_path.to_string_lossy().into_owned());
    let mut found: Vec<ProcInfo> = raw_processes()
        .into_iter()
        .filter(|p| p.exe.contains("java"))
        .filter(|p| {
            let has_jar = p
                .argv
                .iter()
                .skip(1)
                .any(|a| a.to_lowercase().ends_with(".jar"));
            let in_dir = !p.cwd.is_empty() && same_dir(&p.cwd, &server_dir);
            in_dir || (p.cwd.is_empty() && has_jar)
        })
        .map(|p| ProcInfo {
            pid: p.pid,
            cmd: p.argv.join(" "),
            rss_kb: p.rss_kb,
            started: p.started,
            cwd: p.cwd,
        })
        .collect();
    found.sort_by_key(|p| (p.started, p.pid));
    found
}

pub fn read_properties(cfg: &Config) -> std::collections::BTreeMap<String, String> {
    let mut props = std::collections::BTreeMap::new();
    if let Ok(text) = std::fs::read_to_string(cfg.sp(&["server.properties"])) {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                props.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
    }
    props
}

pub fn set_property(cfg: &Config, key: &str, value: &str) -> std::io::Result<()> {
    let path = cfg.sp(&["server.properties"]);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut replaced = false;
    for line in lines.iter_mut() {
        if line.trim_start().starts_with(&format!("{}=", key)) {
            *line = format!("{}={}", key, value);
            replaced = true;
            break;
        }
    }
    if !replaced {
        lines.push(format!("{}={}", key, value));
    }
    std::fs::write(path, lines.join("\n") + "\n")
}

pub fn latest_log(cfg: &Config) -> PathBuf {
    cfg.sp(&["logs", "latest.log"])
}

pub fn tail_lines(path: &PathBuf, n: usize) -> Vec<String> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    // Read backwards in growing chunks instead of loading the whole file:
    // latest.log can be many megabytes on a long session.
    let mut chunk = 64 * 1024u64;
    loop {
        let start = len.saturating_sub(chunk);
        if file.seek(std::io::SeekFrom::Start(start)).is_err() {
            return Vec::new();
        }
        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() {
            return Vec::new();
        }
        let mut slice: &[u8] = &buf;
        if start > 0 {
            // We began mid-file: drop the partial first line.
            match slice.iter().position(|&b| b == b'\n') {
                Some(i) => slice = &slice[i + 1..],
                None => slice = &[],
            }
        }
        let text = String::from_utf8_lossy(slice);
        let count = text.lines().count();
        if count >= n || start == 0 {
            return text
                .lines()
                .skip(count.saturating_sub(n))
                .map(str::to_string)
                .collect();
        }
        chunk *= 4;
    }
}

pub fn read_from(path: &PathBuf, pos: u64) -> (Vec<String>, u64) {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return (Vec::new(), pos),
    };
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(pos);
    if size < pos {
        // Log rotated/truncated: restart reading from the beginning.
        return (Vec::new(), 0);
    }
    if file.seek(std::io::SeekFrom::Start(pos)).is_err() {
        return (Vec::new(), pos);
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return (Vec::new(), pos);
    }
    // Only consume complete lines. A server can be mid-write when we read,
    // and swallowing the partial line would drop the start of the next one.
    let consumed = match buf.iter().rposition(|&b| b == b'\n') {
        Some(i) => i + 1,
        None => 0,
    };
    let text = String::from_utf8_lossy(&buf[..consumed]);
    (
        text.lines().map(str::to_string).collect(),
        pos + consumed as u64,
    )
}

#[derive(Debug, Clone)]
pub struct PlayerEvent {
    pub time: String,
    pub player: String,
    pub action: String,
}

fn player_name(raw: &str) -> String {
    let raw = raw.trim();
    let name = raw.split('[').next().unwrap_or(raw);
    if name.is_empty() || name.contains(char::is_whitespace) || name.starts_with('<') {
        String::new()
    } else {
        name.to_string()
    }
}

pub fn player_events(cfg: &Config, n: usize) -> Vec<PlayerEvent> {
    let mut events = Vec::new();
    for line in tail_lines(&latest_log(cfg), 500).into_iter().rev() {
        let time = line.get(1..9).unwrap_or("").to_string();
        let Some((_, msg)) = line.split_once("]: ") else {
            continue;
        };
        let (player, action) = if let Some(before) = msg.strip_suffix(" joined the game") {
            (player_name(before), "joined")
        } else if let Some(idx) = msg.find(" logged in with entity id") {
            let name = player_name(&msg[..idx]);
            // Vanilla logs both "joined the game" and "logged in..." for one join.
            if events
                .last()
                .is_some_and(|e: &PlayerEvent| e.player == name && e.action == "joined")
            {
                continue;
            }
            (name, "joined")
        } else if let Some(before) = msg.strip_suffix(" left the game") {
            (player_name(before), "left")
        } else {
            continue;
        };
        if player.is_empty() {
            continue;
        }
        let event = PlayerEvent {
            time,
            player,
            action: action.to_string(),
        };
        if events
            .last()
            .map(|e: &PlayerEvent| e.player == event.player && e.action == event.action)
            .unwrap_or(false)
        {
            continue;
        }
        events.push(event);
        if events.len() >= n {
            break;
        }
    }
    events
}

#[cfg(unix)]
pub fn session_exists(cfg: &Config) -> bool {
    Command::new("tmux")
        .args(["has-session", "-t", &cfg.tmux_session])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Windows has no tmux session; the server runs as a detached process.
#[cfg(windows)]
pub fn session_exists(_cfg: &Config) -> bool {
    false
}

#[cfg(unix)]
fn shell_quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-./:".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

pub fn pick_jar(cfg: &Config) -> String {
    if cfg.jar != "auto" {
        return cfg.jar.clone();
    }
    for jar in [
        "fabric-server-launch.jar",
        "server.jar",
        "paper.jar",
        "purpur.jar",
        "spigot.jar",
    ] {
        if cfg.sp(&[jar]).is_file() {
            return jar.to_string();
        }
    }
    "server.jar".into()
}

/// Split a JVM argument string like a shell would, honouring single and
/// double quotes so `-Dfoo="a b"` stays one argument.
fn split_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in input.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    escaped = true;
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                '\\' => escaped = true,
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        args.push(std::mem::take(&mut cur));
                    }
                }
                c => cur.push(c),
            },
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    args
}

/// Forge/NeoForge installers generate a launcher script instead of a single
/// top-level server jar. Use it when no recognised jar is present and the
/// jar setting is still `auto`.
fn launcher_script(cfg: &Config) -> Option<String> {
    if cfg.jar != "auto" {
        return None;
    }
    for jar in [
        "fabric-server-launch.jar",
        "server.jar",
        "paper.jar",
        "purpur.jar",
        "spigot.jar",
    ] {
        if cfg.sp(&[jar]).is_file() {
            return None;
        }
    }
    #[cfg(windows)]
    if cfg.sp(&["run.bat"]).is_file() {
        return Some("run.bat".into());
    }
    if cfg.sp(&["run.sh"]).is_file() {
        return Some("run.sh".into());
    }
    None
}

#[cfg(unix)]
pub fn build_command(cfg: &Config) -> String {
    if let Some(script) = launcher_script(cfg) {
        let mut parts: Vec<String> = Vec::new();
        let jvm = cfg.jvm_args.trim();
        if !jvm.is_empty() {
            parts.push(format!("JAVA_TOOL_OPTIONS={}", shell_quote(jvm)));
        }
        parts.push("bash".into());
        parts.push(shell_quote(&script));
        parts.push("nogui".into());
        return parts.join(" ");
    }
    let mut parts = vec![cfg.java.clone()];
    parts.extend(split_args(&cfg.jvm_args));
    parts.push("-jar".into());
    parts.push(pick_jar(cfg));
    parts.push("nogui".into());
    parts
        .iter()
        .map(|p| shell_quote(p))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(unix)]
pub fn start_server(cfg: &Config) -> Result<String, String> {
    if !find_server_processes(cfg).is_empty() {
        return Err("server is already running".into());
    }
    if session_exists(cfg) {
        let _ = Command::new("tmux")
            .args(["kill-session", "-t", &cfg.tmux_session])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let cmd = build_command(cfg);
    let dir = cfg.sp(&[]).to_string_lossy().into_owned();
    let status = Command::new("tmux")
        .args([
            "new-session",
            "-d",
            "-s",
            &cfg.tmux_session,
            "-c",
            &dir,
            &cmd,
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output();
    match status {
        Ok(out) if out.status.success() => Ok(format!("started in tmux ({})", cfg.tmux_session)),
        Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// Windows: run the server as a detached process with its output appended to
/// `logs/mcctl-console.log`. Console commands go through RCON.
#[cfg(windows)]
pub fn start_server(cfg: &Config) -> Result<String, String> {
    use std::process::Stdio;
    if !find_server_processes(cfg).is_empty() {
        return Err("server is already running".into());
    }
    let dir = cfg.sp(&[]);
    let logs = dir.join("logs");
    std::fs::create_dir_all(&logs).map_err(|e| e.to_string())?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(logs.join("mcctl-console.log"))
        .map_err(|e| e.to_string())?;
    let mut cmd = if let Some(script) = launcher_script(cfg) {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", &script, "nogui"]);
        if !cfg.jvm_args.trim().is_empty() {
            cmd.env("JAVA_TOOL_OPTIONS", cfg.jvm_args.trim());
        }
        cmd
    } else {
        let mut cmd = Command::new(&cfg.java);
        cmd.args(split_args(&cfg.jvm_args))
            .arg("-jar")
            .arg(pick_jar(cfg))
            .arg("nogui");
        cmd
    };
    cmd.current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP: no console window, and the
    // server keeps running after the TUI exits.
    cmd.creation_flags(0x0000_0008 | 0x0000_0200);
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    Ok(format!("started (pid {})", child.id()))
}

pub fn send_console(cfg: &Config, command: &str) -> Result<String, String> {
    let command = command.trim().trim_start_matches('/');
    if command.is_empty() {
        return Ok(String::new());
    }
    if find_server_processes(cfg).is_empty() {
        return Err("server is not running".into());
    }
    let props = read_properties(cfg);
    let mode = match cfg.console_mode.as_str() {
        "tmux" => "tmux",
        "rcon" => "rcon",
        _ => {
            if props
                .get("enable-rcon")
                .map(|v| v == "true")
                .unwrap_or(false)
                && !cfg.rcon.password.is_empty()
            {
                "rcon"
            } else {
                "tmux"
            }
        }
    };
    if mode == "rcon" {
        return rcon_command(cfg, command);
    }
    #[cfg(unix)]
    {
        if !session_exists(cfg) {
            return Err("tmux session not found — start with Start or enable RCON".into());
        }
        let status = Command::new("tmux")
            .args(["send-keys", "-t", &cfg.tmux_session, "-l", "--", command])
            .status()
            .map_err(|e| format!("tmux send failed: {}", e))?;
        if !status.success() {
            return Err("tmux send failed".into());
        }
        let status = Command::new("tmux")
            .args(["send-keys", "-t", &cfg.tmux_session, "Enter"])
            .status()
            .map_err(|e| format!("tmux send failed: {}", e))?;
        if !status.success() {
            return Err("tmux send failed".into());
        }
        Ok(format!("sent: {}", command))
    }
    #[cfg(windows)]
    {
        Err("console on Windows needs RCON (enable-rcon and set rcon.password)".into())
    }
}

#[cfg(unix)]
fn kill_process(pid: u32) {
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
}

#[cfg(windows)]
fn kill_process(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

fn kill_tmux_session(cfg: &Config) {
    #[cfg(unix)]
    if session_exists(cfg) {
        // The server may exit between the check and the kill; never leak
        // tmux's "can't find session" into the CLI/TUI output.
        let _ = Command::new("tmux")
            .args(["kill-session", "-t", &cfg.tmux_session])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(windows)]
    let _ = cfg;
}

/// Wait up to `secs` for every server process to exit. True when none remain.
fn wait_until_stopped(cfg: &Config, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline && !find_server_processes(cfg).is_empty() {
        std::thread::sleep(Duration::from_millis(200));
    }
    find_server_processes(cfg).is_empty()
}

/// Kill every remaining server process and give the OS a moment to reap them.
fn force_kill_all(cfg: &Config) {
    for p in find_server_processes(cfg) {
        kill_process(p.pid);
    }
    let wait_until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < wait_until && !find_server_processes(cfg).is_empty() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn stop_server(cfg: &Config, force: bool) -> Result<String, String> {
    if find_server_processes(cfg).is_empty() {
        if session_exists(cfg) {
            // A start may still be booting inside tmux; cancel it.
            kill_tmux_session(cfg);
            return Ok("server stopped".into());
        }
        return Ok("server was not running".into());
    }
    let mut force = force;
    if !force && send_console(cfg, "stop").is_err() {
        // No usable console (tmux/RCON gone) — fall through to a hard stop.
        force = true;
    }
    if !wait_until_stopped(cfg, 30) {
        if !force {
            return Err("did not stop in time; use force".into());
        }
        force_kill_all(cfg);
    }
    kill_tmux_session(cfg);
    Ok("server stopped".into())
}

/// CLI stop: try the console first and never escalate to a hard kill unless
/// `force` is set. Unlike `stop_server`, an unusable console is an error.
pub fn stop_server_checked(cfg: &Config, force: bool) -> Result<String, String> {
    if find_server_processes(cfg).is_empty() {
        if session_exists(cfg) {
            // No server process to kill; just close a leftover/booting session.
            kill_tmux_session(cfg);
            return Ok("server stopped".into());
        }
        return Ok("server was not running".into());
    }
    if let Err(e) = send_console(cfg, "stop") {
        if !force {
            return Err(format!(
                "could not send 'stop' to the server console: {} (retry with --force to kill)",
                e
            ));
        }
        force_kill_all(cfg);
        kill_tmux_session(cfg);
        return Ok("server stopped (forced)".into());
    }
    if !wait_until_stopped(cfg, 30) {
        if !force {
            return Err("server did not stop within 30s; retry with --force".into());
        }
        force_kill_all(cfg);
    }
    kill_tmux_session(cfg);
    Ok("server stopped".into())
}

pub fn wait_ready(cfg: &Config, timeout_secs: u64) -> (bool, String) {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let started = SystemTime::now();
    let log = latest_log(cfg);
    while Instant::now() < deadline {
        if find_server_processes(cfg).is_empty() {
            // tmux spawns a shell first, so the java process can appear a
            // moment later. Only treat it as a crash once the session is gone.
            if session_exists(cfg) {
                std::thread::sleep(Duration::from_millis(400));
                continue;
            }
            return (false, "server exited during startup".into());
        }
        // Ignore a "Done (" left over from the previous run: only trust the
        // log if it was written after this wait began (rotation or append).
        let fresh_log = std::fs::metadata(&log)
            .and_then(|m| m.modified())
            .map(|m| m >= started)
            .unwrap_or(false);
        if fresh_log
            && let Ok(text) = std::fs::read_to_string(&log)
            && text.contains("Done (")
        {
            return (true, "ready".into());
        }
        if slp_ping(&cfg.ping_host, cfg.ping_port, 400).ok {
            return (true, "ready".into());
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    (false, "timed out".into())
}

fn rcon_command(cfg: &Config, command: &str) -> Result<String, String> {
    let timeout = Duration::from_secs(3);
    let addrs: Vec<_> = (cfg.rcon.host.as_str(), cfg.rcon.port)
        .to_socket_addrs()
        .map_err(|e| format!("RCON resolve failed: {}", e))?
        .collect();
    let mut stream = None;
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let mut stream = stream.ok_or_else(|| {
        format!(
            "RCON connect failed: {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no address".into())
        )
    })?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    fn packet(id: i32, kind: i32, body: &str) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&id.to_le_bytes());
        payload.extend_from_slice(&kind.to_le_bytes());
        payload.extend_from_slice(body.as_bytes());
        payload.extend_from_slice(&[0, 0]);
        let mut out = Vec::new();
        out.extend_from_slice(&((payload.len() as i32).to_le_bytes()));
        out.extend_from_slice(&payload);
        out
    }
    fn recv(stream: &mut TcpStream) -> std::io::Result<(i32, String)> {
        let mut size = [0u8; 4];
        stream.read_exact(&mut size)?;
        let n = i32::from_le_bytes(size);
        if !(10..=1_048_576).contains(&n) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("bad RCON packet size {}", n),
            ));
        }
        let mut buf = vec![0u8; n as usize];
        stream.read_exact(&mut buf)?;
        let id = i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let body = String::from_utf8_lossy(&buf[8..buf.len().saturating_sub(2)]).into_owned();
        Ok((id, body))
    }
    let _ = stream.write_all(&packet(1, 3, &cfg.rcon.password));
    let (id, body) = recv(&mut stream).map_err(|e| e.to_string())?;
    if id == -1 || body.is_empty() && cfg.rcon.password.is_empty() {
        return Err("RCON auth failed".into());
    }
    let _ = stream.write_all(&packet(2, 2, command));
    let mut chunks = Vec::new();
    loop {
        let (rid, text) = recv(&mut stream).map_err(|e| e.to_string())?;
        if rid == 2 {
            if text.is_empty() {
                break;
            }
            chunks.push(text);
        }
    }
    Ok(chunks.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_start_time_is_epoch_seconds() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let started = process_start_unix(std::process::id()).expect("read own start time");
        assert!(started <= now + 1, "start time cannot be in the future");
        assert!(now - started < 6 * 3600, "test process cannot be days old");
        let proc = ProcInfo {
            pid: 1,
            cmd: String::new(),
            rss_kb: 0,
            started,
            cwd: String::new(),
        };
        assert!(proc.uptime() <= now - started + 1);
        let unknown = ProcInfo { started: 0, ..proc };
        assert_eq!(unknown.uptime(), 0);
    }

    #[test]
    fn windows_paths_compare_after_normalization() {
        assert_eq!(
            normalize_dir(r"\\?\C:\Users\Neil\Minecraft Server\"),
            normalize_dir(r"c:/users/neil/minecraft server")
        );
        assert_eq!(
            normalize_dir(r"\\?\UNC\server\share\mc"),
            normalize_dir(r"\\server\share\mc")
        );
        assert!(same_dir("/home/neil/server/", "/home/neil/server"));
        assert!(!same_dir("/home/neil/server", "/home/neil/other"));
    }

    #[test]
    fn jvm_args_keep_quoted_values_together() {
        assert_eq!(
            split_args("-Xms2G -Dfoo=\"a b\" '-Dbar=c d' -Dx=1"),
            vec!["-Xms2G", "-Dfoo=a b", "-Dbar=c d", "-Dx=1"]
        );
        assert_eq!(split_args("  -Xmx4G   "), vec!["-Xmx4G"]);
        assert!(split_args("").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn forge_launcher_script_is_used_without_a_jar() {
        let dir = std::env::temp_dir().join(format!("mcctl-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            jar: "auto".into(),
            jvm_args: "-Xms2G -Xmx2G".into(),
            ..Default::default()
        };
        let cmd = build_command(&cfg);
        assert!(cmd.contains("JAVA_TOOL_OPTIONS='-Xms2G -Xmx2G'"), "{}", cmd);
        assert!(cmd.contains("bash run.sh nogui"), "{}", cmd);
        // An explicit jar still wins over the script.
        let explicit = Config {
            jar: "server.jar".into(),
            ..cfg.clone()
        };
        assert!(build_command(&explicit).contains("-jar server.jar"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_from_waits_for_complete_lines() {
        let path = std::env::temp_dir().join(format!("mcctl-partial-{}", std::process::id()));
        std::fs::write(&path, "first\nsecond par").unwrap();
        let (lines, pos) = read_from(&path, 0);
        assert_eq!(lines, vec!["first".to_string()]);
        assert_eq!(pos, 6, "only the complete line is consumed");
        std::fs::write(&path, "first\nsecond partial\n").unwrap();
        let (lines, pos) = read_from(&path, pos);
        assert_eq!(lines, vec!["second partial".to_string()]);
        assert_eq!(pos, 21);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn read_from_rotated_log_restarts_without_truncating() {
        let path = std::env::temp_dir().join(format!("mcctl-log-{}", std::process::id()));
        std::fs::write(&path, "new line\n").unwrap();
        let (lines, pos) = read_from(&path, 200);
        assert!(lines.is_empty());
        assert_eq!(pos, 0);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "new line\n",
            "rotation must not truncate the log file"
        );
        let (lines, pos) = read_from(&path, 0);
        assert_eq!(lines, vec!["new line".to_string()]);
        assert_eq!(pos, 9);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn player_events_clean_names_and_dedupe_joins() {
        let dir = std::env::temp_dir().join(format!("mcctl-events-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(
            dir.join("logs/latest.log"),
            "[12:00:00] [Server thread/INFO]: Steve joined the game\n\
             [12:00:00] [Server thread/INFO]: Steve[/127.0.0.1] logged in with entity id 1 at (0,0,0)\n\
             [12:00:01] [Server thread/INFO]: <Alex> I joined the game\n\
             [12:00:05] [Server thread/INFO]: Steve left the game\n",
        )
        .unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let events = player_events(&cfg, 12);
        let summary: Vec<(String, String)> = events
            .iter()
            .map(|e| (e.player.clone(), e.action.clone()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("Steve".to_string(), "left".to_string()),
                ("Steve".to_string(), "joined".to_string()),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
