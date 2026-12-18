//! Tunnel/proxy agent detection across platforms (Linux /proc, Windows
//! sysinfo) plus URL search in logs/configs.
use crate::config::Config;
use std::collections::HashMap;
use std::process::Command;

#[derive(Debug, Clone, Default)]
pub struct Agent {
    pub pid: u32,
    pub name: String,
    pub kind: String,
    pub ports: Vec<u16>,
    /// Full command line of the agent process.
    pub cmd: String,
    /// Working directory of the agent process.
    pub cwd: String,
    /// Resident memory in KiB.
    pub rss_kb: u64,
    /// Process start time (unix seconds), 0 if unknown.
    pub started: u64,
}

const SIGNATURES: &[(&str, &str, &[&str])] = &[
    ("playit", "tunnel", &["playit"]),
    ("ngrok", "tunnel", &["ngrok"]),
    ("cloudflared", "tunnel", &["cloudflared"]),
    ("frp", "tunnel", &["frpc"]),
    ("tailscale", "vpn", &["tailscale", "tailscaled"]),
    ("zerotier", "vpn", &["zerotier-one", "zerotier"]),
    ("bore", "tunnel", &["bore"]),
    ("localtunnel", "tunnel", &["localtunnel"]),
    (
        "SSH tunnel",
        "tunnel",
        &["ssh -r", "localhost.run", "serveo.net"],
    ),
    ("Velocity", "proxy", &["velocity"]),
    ("BungeeCord", "proxy", &["bungeecord", "waterfall"]),
];

const SHELLS: &[&str] = &[
    "bash", "sh", "zsh", "fish", "dash", "python", "python3", "node",
];
const BINARIES: &[&str] = &[
    "playit",
    "ngrok",
    "cloudflared",
    "frpc",
    "tailscale",
    "tailscaled",
    "zerotier-one",
    "bore",
    "lt",
    "ssh",
    "localtunnel",
];

/// Listening TCP ports for every process, keyed by PID. One `ss` call per
/// scan instead of one per detected agent.
#[cfg(unix)]
fn listening_ports() -> HashMap<u32, Vec<u16>> {
    let mut map: HashMap<u32, Vec<u16>> = HashMap::new();
    let out = match Command::new("ss").args(["-H", "-tlnp"]).output() {
        Ok(o) => o,
        Err(_) => return map,
    };
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let Some(port) = line
            .split_whitespace()
            .nth(3)
            .and_then(|addr| addr.rsplit(':').next())
            .and_then(|p| p.parse::<u16>().ok())
        else {
            continue;
        };
        let mut rest = line;
        while let Some(i) = rest.find("pid=") {
            rest = &rest[i + 4..];
            let pid: u32 = rest
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .unwrap_or(0);
            if pid == 0 {
                continue;
            }
            let ports = map.entry(pid).or_default();
            if !ports.contains(&port) && ports.len() < 8 {
                ports.push(port);
            }
        }
    }
    map
}

#[cfg(windows)]
fn listening_ports() -> HashMap<u32, Vec<u16>> {
    let mut map: HashMap<u32, Vec<u16>> = HashMap::new();
    let out = match Command::new("netstat").args(["-ano", "-p", "TCP"]).output() {
        Ok(o) => o,
        Err(_) => return map,
    };
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 || !cols[0].eq_ignore_ascii_case("TCP") {
            continue;
        }
        if cols[3] != "LISTENING" {
            continue;
        }
        let (Ok(pid), Some(port)) = (
            cols[4].parse::<u32>(),
            cols[1]
                .rsplit(':')
                .next()
                .and_then(|p| p.parse::<u16>().ok()),
        ) else {
            continue;
        };
        let ports = map.entry(pid).or_default();
        if !ports.contains(&port) && ports.len() < 8 {
            ports.push(port);
        }
    }
    map
}

/// Match one process against the known agent signatures.
fn match_agent(exe: &str, args: &[String], lower: &str) -> Option<(&'static str, &'static str)> {
    // A shell that merely mentions an agent is not the agent itself; the
    // binary must appear as a real argument (by basename, like the Python CLI).
    if SHELLS.contains(&exe)
        && !args
            .iter()
            .any(|a| BINARIES.contains(&crate::core::base_exe(a).as_str()))
    {
        return None;
    }
    for (agent_name, kind, needles) in SIGNATURES {
        if needles.iter().any(|n| lower.contains(n)) {
            return Some((*agent_name, *kind));
        }
    }
    let ssh = exe == "ssh"
        || args
            .first()
            .is_some_and(|a| crate::core::base_exe(a) == "ssh");
    if ssh
        && args
            .iter()
            .skip(1)
            .any(|a| a == "-R" || a.starts_with("-R"))
    {
        return Some(("SSH tunnel", "tunnel"));
    }
    None
}

pub fn detect_agents(_cfg: &Config) -> Vec<Agent> {
    let ports = listening_ports();
    let mut found: Vec<Agent> = Vec::new();
    for p in crate::core::raw_processes() {
        if p.argv.is_empty() {
            continue;
        }
        let cmd = p.argv.join(" ");
        let lower = cmd.to_lowercase();
        if let Some((agent_name, kind)) = match_agent(&p.exe, &p.argv, &lower) {
            found.push(Agent {
                pid: p.pid,
                name: agent_name.to_string(),
                kind: kind.to_string(),
                ports: ports.get(&p.pid).cloned().unwrap_or_default(),
                cmd,
                cwd: p.cwd,
                rss_kb: p.rss_kb,
                started: p.started,
            });
        }
    }
    found.sort_by_key(|a| (a.started, a.pid));
    found
}

pub fn public_urls(cfg: &Config) -> Vec<String> {
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    for path in [
        dirs::home_dir()
            .unwrap_or_default()
            .join(".config/playit/playit.toml"),
        dirs::home_dir()
            .unwrap_or_default()
            .join("playit/playit.toml"),
        cfg.sp(&["playit.toml"]),
        dirs::home_dir()
            .unwrap_or_default()
            .join(".config/ngrok/ngrok.yml"),
        dirs::home_dir()
            .unwrap_or_default()
            .join(".cloudflared/config.yml"),
    ] {
        if path.is_file() {
            paths.push(path);
        }
    }
    if let Ok(entries) = std::fs::read_dir(cfg.sp(&["logs"])) {
        let mut logs: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        logs.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
        logs.reverse();
        paths.extend(logs.into_iter().take(5));
    }
    let mut urls: Vec<String> = Vec::new();
    for path in paths {
        for candidate in cached_urls(&path) {
            if !urls.contains(&candidate) {
                urls.push(candidate);
                if urls.len() >= 12 {
                    return urls;
                }
            }
        }
    }
    urls
}

/// URLs mentioned in one file, cached on its mtime: the worker rescans every
/// few seconds but log files only change while a tunnel is active.
type UrlCache = std::sync::Mutex<HashMap<std::path::PathBuf, (u64, Vec<String>)>>;

fn cached_urls(path: &std::path::Path) -> Vec<String> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<UrlCache> = OnceLock::new();
    let stamp = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = match cache.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if let Some((cached_stamp, urls)) = guard.get(path)
        && *cached_stamp == stamp
    {
        return urls.clone();
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    let urls = scan_urls(&text);
    guard.insert(path.to_path_buf(), (stamp, urls.clone()));
    urls
}

fn scan_urls(text: &str) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    for keyword in [
        "playit.gg",
        "trycloudflare.com",
        "ngrok",
        "loca.lt",
        "localhostrun.org",
        "bore.pub",
        "frp.cloud",
        "theworkpc.com",
    ] {
        let mut rest = text;
        while let Some(idx) = rest.find(keyword) {
            let after = idx + keyword.len();
            // Only treat it as a URL when an http token sits immediately
            // before the keyword. Checking the gap prevents an unrelated
            // link ("see https://example.com for ngrok notes") from being
            // glued to the keyword.
            if let Some(start) = rest[..idx].rfind("http") {
                let gap = &rest[start..idx];
                let same_token = !gap
                    .chars()
                    .any(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '(' || c == ')');
                if same_token {
                    let end = rest[start..]
                        .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ')')
                        .map(|e| start + e)
                        .unwrap_or(rest.len());
                    let candidate = rest[start..end]
                        .trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '"', '\''])
                        .to_string();
                    if candidate.contains(keyword) && !urls.contains(&candidate) {
                        urls.push(candidate);
                    }
                }
            }
            rest = &rest[after..];
            if rest.is_empty() {
                break;
            }
        }
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_matching_handles_shells_and_ssh_tunnels() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // A direct agent binary matches.
        let a = args(&["ngrok", "http", "25565"]);
        assert_eq!(
            match_agent("ngrok", &a, &a.join(" ").to_lowercase()),
            Some(("ngrok", "tunnel"))
        );
        // A shell only matches when the agent is a real argument.
        let quiet = args(&["bash", "-c", "echo hello"]);
        assert_eq!(
            match_agent("bash", &quiet, &quiet.join(" ").to_lowercase()),
            None
        );
        let wrapped = args(&["bash", "-c", "/usr/local/bin/playit", "--secret-path", "x"]);
        assert_eq!(
            match_agent("bash", &wrapped, &wrapped.join(" ").to_lowercase()),
            Some(("playit", "tunnel"))
        );
        // ssh -N -R ... is a reverse tunnel even with flags in between.
        let ssh = args(&["ssh", "-N", "-R", "8080:localhost:25565", "user@host"]);
        assert_eq!(
            match_agent("ssh", &ssh, &ssh.join(" ").to_lowercase()),
            Some(("SSH tunnel", "tunnel"))
        );
    }

    #[test]
    fn public_urls_finds_real_tunnel_links_only() {
        let dir = std::env::temp_dir().join(format!("mcctl-urls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(
            dir.join("logs/latest.log"),
            "[12:00:00] [Server thread/INFO]: tunnel https://abc.ngrok-free.app online\n\
             [12:00:01] [Server thread/INFO]: see https://example.com for ngrok docs\n",
        )
        .unwrap();
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let urls = public_urls(&cfg);
        assert!(
            urls.iter().any(|u| u == "https://abc.ngrok-free.app"),
            "real tunnel link must be found: {urls:?}"
        );
        assert!(
            !urls.iter().any(|u| u.contains("example.com")),
            "unrelated links near a keyword must not be treated as tunnel URLs: {urls:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
