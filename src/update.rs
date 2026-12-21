//! Check GitHub releases for a newer mcctl and replace the running binary.

use crate::config::Config;
use serde_json::Value;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// GitHub repository that publishes releases.
pub const REPO: &str = "asffxx/mcctl";

/// The background update check hits the network; once a day is plenty.
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

fn check_stamp_path() -> PathBuf {
    Config::path().with_file_name("last_update_check")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// True when the last automatic check is recent enough to skip this launch.
pub fn recently_checked() -> bool {
    let Ok(text) = std::fs::read_to_string(check_stamp_path()) else {
        return false;
    };
    let Ok(at) = text.trim().parse::<u64>() else {
        return false;
    };
    now_secs().saturating_sub(at) < CHECK_INTERVAL.as_secs()
}

/// Record a successful check so the next launches stay quiet.
pub fn mark_checked() {
    let path = check_stamp_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, now_secs().to_string());
}

fn notes_path() -> PathBuf {
    Config::path().with_file_name("update_notes.json")
}

/// Keep release notes the user closed before reading, so Settings can show
/// them again later.
pub fn save_notes(version: &str, notes: &str) {
    let path = notes_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let data = serde_json::json!({ "version": version, "notes": notes });
    let _ = std::fs::write(path, data.to_string());
}

pub fn load_notes() -> Option<(String, String)> {
    let text = std::fs::read_to_string(notes_path()).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let version = value.get("version")?.as_str()?.to_string();
    let notes = value.get("notes")?.as_str()?.to_string();
    Some((version, notes))
}

pub fn clear_notes() {
    let _ = std::fs::remove_file(notes_path());
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Version without the leading `v`, e.g. `1.0.1`.
    pub version: String,
    /// Release tag, e.g. `v1.0.1`.
    pub tag: String,
    pub asset_name: String,
    pub asset_url: String,
    pub notes: String,
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Dev builds must never be replaced by a release binary.
pub fn is_dev_build() -> bool {
    current_version().contains("-dev")
}

#[derive(Debug, PartialEq, Eq)]
enum Identifier {
    Number(u64),
    Text(String),
}

#[derive(Debug, PartialEq, Eq)]
struct Version {
    core: Vec<u64>,
    pre: Vec<Identifier>,
}

/// Parse `v1.2.3-rc.1+build` following Semantic Versioning 2.0.0.
/// Build metadata is ignored for precedence.
fn parse_version(text: &str) -> Version {
    let text = text.trim().trim_start_matches('v');
    let text = text.split('+').next().unwrap_or(text);
    let (core, pre) = text.split_once('-').unwrap_or((text, ""));
    Version {
        core: core.split('.').map(|p| p.parse().unwrap_or(0)).collect(),
        pre: pre
            .split('.')
            .filter(|p| !p.is_empty())
            .map(|p| match p.parse::<u64>() {
                Ok(n) => Identifier::Number(n),
                Err(_) => Identifier::Text(p.to_string()),
            })
            .collect(),
    }
}

fn compare_versions(a: &Version, b: &Version) -> Ordering {
    let len = a.core.len().max(b.core.len());
    let mut a_core = a.core.clone();
    let mut b_core = b.core.clone();
    a_core.resize(len, 0);
    b_core.resize(len, 0);
    match a_core.cmp(&b_core) {
        Ordering::Equal => {}
        other => return other,
    }
    match (a.pre.is_empty(), b.pre.is_empty()) {
        (true, true) => Ordering::Equal,
        // A release outranks any pre-release of the same version.
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            for (x, y) in a.pre.iter().zip(b.pre.iter()) {
                let ord = match (x, y) {
                    (Identifier::Number(n), Identifier::Number(m)) => n.cmp(m),
                    // Numeric identifiers sort before text ones.
                    (Identifier::Number(_), Identifier::Text(_)) => Ordering::Less,
                    (Identifier::Text(_), Identifier::Number(_)) => Ordering::Greater,
                    (Identifier::Text(x), Identifier::Text(y)) => x.cmp(y),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            a.pre.len().cmp(&b.pre.len())
        }
    }
}

/// `latest` is strictly newer than `current`, using semver precedence.
pub fn is_newer(latest: &str, current: &str) -> bool {
    compare_versions(&parse_version(latest), &parse_version(current)) == Ordering::Greater
}

fn asset_matches(name: &str) -> bool {
    if cfg!(windows) {
        name.contains("windows") && name.ends_with(".zip")
    } else {
        name.contains("linux") && name.ends_with(".tar.gz")
    }
}

/// Parse a GitHub release payload against an arbitrary current version.
fn parse_release_for(json: &str, current: &str) -> Result<Option<UpdateInfo>, String> {
    let value: Value =
        serde_json::from_str(json).map_err(|e| format!("bad release data: {}", e))?;
    let tag = value
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if tag.is_empty() {
        return Err("release has no tag".into());
    }
    let version = tag.trim_start_matches('v').to_string();
    if !is_newer(&version, current) {
        return Ok(None);
    }
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let asset = assets
        .iter()
        .find(|a| {
            a.get("name")
                .and_then(Value::as_str)
                .is_some_and(asset_matches)
        })
        .ok_or_else(|| "release has no build for this platform".to_string())?;
    Ok(Some(UpdateInfo {
        version,
        tag,
        asset_name: asset
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        asset_url: asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        notes: value
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    }))
}

/// Parse a GitHub release payload. `Ok(None)` means it is not newer.
pub fn parse_release(json: &str) -> Result<Option<UpdateInfo>, String> {
    parse_release_for(json, current_version())
}

/// Run a command without letting it write over the TUI.
fn quiet(cmd: &mut Command) -> Option<std::process::Output> {
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    Some(out)
}

fn release_json() -> Result<String, String> {
    // gh handles private repos and stored auth.
    if let Some(out) =
        quiet(Command::new("gh").args(["api", &format!("repos/{}/releases/latest", REPO)]))
        && out.status.success()
    {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let out = quiet(Command::new("curl").args([
        "-fsSL",
        "-m",
        "15",
        "-H",
        "Accept: application/vnd.github+json",
        &format!("https://api.github.com/repos/{}/releases/latest", REPO),
    ]))
    .ok_or_else(|| "curl is not available".to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "release check failed".into()
        } else {
            format!("release check failed: {}", err)
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Ask GitHub for the latest release. `Ok(None)` means mcctl is up to date.
pub fn check_for_updates() -> Result<Option<UpdateInfo>, String> {
    parse_release(&release_json()?)
}

fn download(info: &UpdateInfo, dir: &Path) -> Result<PathBuf, String> {
    let target = dir.join(&info.asset_name);
    if let Some(out) = quiet(
        Command::new("gh")
            .args([
                "release",
                "download",
                &info.tag,
                "--repo",
                REPO,
                "--pattern",
                &info.asset_name,
                "--dir",
            ])
            .arg(dir)
            .arg("--clobber"),
    ) && out.status.success()
        && target.is_file()
    {
        return Ok(target);
    }
    if info.asset_url.is_empty() {
        return Err("no download URL for this release".into());
    }
    let out = quiet(
        Command::new("curl")
            .args(["-fL", "-m", "120", "-o"])
            .arg(&target)
            .arg(&info.asset_url),
    )
    .ok_or_else(|| "curl is not available".to_string())?;
    if !out.status.success() || !target.is_file() {
        return Err(format!(
            "download failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(target)
}

#[cfg(windows)]
fn ps_quote(value: &str) -> String {
    value.replace('\'', "''")
}

fn extract(archive: &Path, dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let out = quiet(Command::new("powershell").args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &format!(
            "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
            ps_quote(&archive.to_string_lossy()),
            ps_quote(&dir.to_string_lossy())
        ),
    ]));
    #[cfg(not(windows))]
    let out = quiet(
        Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(dir),
    );
    let out = out.ok_or_else(|| "could not run the extractor".to_string())?;
    if !out.status.success() {
        return Err(format!(
            "extract failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

fn find_binary(dir: &Path) -> Option<PathBuf> {
    let wanted = if cfg!(windows) {
        "mcctl-rs.exe"
    } else {
        "mcctl-rs"
    };
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .file_name()
                .is_some_and(|name| name.to_string_lossy() == wanted)
            {
                return Some(path);
            }
        }
    }
    None
}

/// Put `new_bin` in place of `current`. Split out so it can be tested on a
/// throwaway path instead of the running executable.
fn replace_exe_at(new_bin: &Path, current: &Path) -> Result<(), String> {
    let dir = current.parent().ok_or("current exe has no parent folder")?;
    let name = current
        .file_name()
        .ok_or("current exe has no name")?
        .to_string_lossy()
        .into_owned();
    let staged = dir.join(format!(".{}.new", name));
    std::fs::copy(new_bin, &staged)
        .map_err(|e| format!("cannot write {}: {}", staged.display(), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        std::fs::rename(&staged, current)
            .map_err(|e| format!("cannot replace {}: {}", current.display(), e))?;
    }
    #[cfg(windows)]
    {
        // Windows cannot overwrite a running exe, but it can rename it.
        let old = dir.join(format!("{}.old", name));
        let _ = std::fs::remove_file(&old);
        std::fs::rename(current, &old).map_err(|e| format!("cannot move old exe: {}", e))?;
        if let Err(e) = std::fs::rename(&staged, current) {
            let _ = std::fs::rename(&old, current);
            return Err(format!("cannot install new exe: {}", e));
        }
    }
    Ok(())
}

fn replace_current_exe(new_bin: &Path) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    replace_exe_at(new_bin, &current)
}

/// Linux appends " (deleted)" to `/proc/self/exe` once an update has renamed
/// over the running binary. The original path now holds the new binary, so
/// strip the suffix before restarting.
fn restart_path(exe: PathBuf) -> PathBuf {
    #[cfg(unix)]
    if let Some(path) = exe.to_string_lossy().strip_suffix(" (deleted)") {
        return PathBuf::from(path);
    }
    exe
}

/// Path to exec/spawn after a self-update.
pub fn restart_exe() -> std::io::Result<PathBuf> {
    std::env::current_exe().map(restart_path)
}

/// Download and install the release. The running process keeps the old code;
/// the new binary is used on the next start.
pub fn apply_update(info: &UpdateInfo) -> Result<String, String> {
    if is_dev_build() {
        return Err("this is a dev build - not replacing it with a release".into());
    }
    let tmp = std::env::temp_dir().join(format!("mcctl-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let result = (|| {
        let archive = download(info, &tmp)?;
        let extracted = tmp.join("extract");
        std::fs::create_dir_all(&extracted).map_err(|e| e.to_string())?;
        extract(&archive, &extracted)?;
        let binary = find_binary(&extracted).ok_or("new binary not found in the archive")?;
        replace_current_exe(&binary)?;
        Ok(format!("updated to v{} - restart mcctl", info.version))
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

/// Remove files left behind by a previous update.
pub fn cleanup_leftovers() {
    let Ok(current) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = current.parent() else {
        return;
    };
    let Some(name) = current
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
    else {
        return;
    };
    let _ = std::fs::remove_file(dir.join(format!(".{}.new", name)));
    let _ = std::fs::remove_file(dir.join(format!("{}.old", name)));
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = r#"{
      "tag_name": "v9.9.9",
      "body": "notes",
      "assets": [
        {"name": "mcctl-linux-x86_64.tar.gz", "browser_download_url": "https://example.com/linux"},
        {"name": "mcctl-windows-x86_64.zip", "browser_download_url": "https://example.com/windows"}
      ]
    }"#;

    #[test]
    fn version_compare_handles_prefixes_and_gaps() {
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(is_newer("v1.10.0", "1.9.9"));
        assert!(is_newer("2", "1.9.9"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("0.9.9", "1.0.0"));
        // Pre-releases rank below the final release (semver 2.0.0).
        assert!(is_newer("1.0.1", "1.0.1-rc1"));
        assert!(!is_newer("1.0.1-rc1", "1.0.1"));
        assert!(is_newer("1.0.1-rc2", "1.0.1-rc1"));
        assert!(is_newer("1.0.1-beta", "1.0.1-alpha"));
        assert!(is_newer("1.0.1-alpha.2", "1.0.1-alpha.1"));
        assert!(!is_newer("1.0.1-alpha", "1.0.1-alpha.1"));
        // Build metadata never affects precedence.
        assert!(!is_newer("1.0.0+build2", "1.0.0+build1"));
    }

    #[test]
    fn release_parsing_picks_the_platform_asset() {
        let info = parse_release(RELEASE).unwrap().unwrap();
        assert_eq!(info.version, "9.9.9");
        assert_eq!(info.tag, "v9.9.9");
        assert_eq!(info.notes, "notes");
        assert_eq!(
            info.asset_name,
            if cfg!(windows) {
                "mcctl-windows-x86_64.zip"
            } else {
                "mcctl-linux-x86_64.tar.gz"
            }
        );
        assert!(info.asset_url.starts_with("https://example.com/"));
    }

    #[test]
    fn up_to_date_release_is_ignored() {
        let json = format!(r#"{{"tag_name":"v{}","assets":[]}}"#, current_version());
        assert_eq!(parse_release(&json).unwrap(), None);
    }

    #[test]
    fn dev_version_is_never_offered_an_older_release() {
        // A dev build carries a version above the last release, so the latest
        // release must not be offered as an update.
        let json = r#"{"tag_name":"v1.2.0","assets":[]}"#;
        assert_eq!(parse_release_for(json, "1.3.0-dev").unwrap(), None);
    }

    #[test]
    fn broken_release_json_is_an_error() {
        assert!(parse_release("not json").is_err());
        assert!(parse_release(r#"{"assets":[]}"#).is_err());
    }

    #[test]
    fn restart_path_strips_the_deleted_suffix() {
        let normal = PathBuf::from("/tmp/mcctl-rs");
        assert_eq!(restart_path(normal.clone()), normal);
        #[cfg(unix)]
        assert_eq!(
            restart_path(PathBuf::from("/tmp/mcctl-rs (deleted)")),
            PathBuf::from("/tmp/mcctl-rs")
        );
    }

    #[test]
    fn replace_exe_swaps_the_file() {
        let dir = std::env::temp_dir().join(format!("mcctl-update-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let current = dir.join(if cfg!(windows) {
            "mcctl-rs.exe"
        } else {
            "mcctl-rs"
        });
        let new = dir.join("downloaded-bin");
        std::fs::write(&current, "old").unwrap();
        std::fs::write(&new, "new").unwrap();
        replace_exe_at(&new, &current).unwrap();
        assert_eq!(std::fs::read_to_string(&current).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_binary_in_nested_archive_layout() {
        let dir = std::env::temp_dir().join(format!("mcctl-update-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nested = dir.join("mcctl-linux-x86_64");
        std::fs::create_dir_all(&nested).unwrap();
        let name = if cfg!(windows) {
            "mcctl-rs.exe"
        } else {
            "mcctl-rs"
        };
        std::fs::write(nested.join(name), "bin").unwrap();
        assert_eq!(find_binary(&dir), Some(nested.join(name)));
        assert_eq!(find_binary(&dir.join("missing")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
