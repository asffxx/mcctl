//! Server installer: Vanilla, Paper, Fabric, Forge and NeoForge from official
//! sources, with a preview (disk/memory/Java/steps), resumable downloads and
//! cleanup of interrupted installations.
use crate::config::Config;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const SOFTWARE: &[&str] = &["Vanilla", "Paper", "Fabric", "Forge", "NeoForge"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Software {
    Vanilla,
    Paper,
    Fabric,
    Forge,
    NeoForge,
}

impl Software {
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_lowercase().as_str() {
            "vanilla" => Some(Self::Vanilla),
            "paper" => Some(Self::Paper),
            "fabric" => Some(Self::Fabric),
            "forge" => Some(Self::Forge),
            "neoforge" => Some(Self::NeoForge),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Vanilla => "Vanilla",
            Self::Paper => "Paper",
            Self::Fabric => "Fabric",
            Self::Forge => "Forge",
            Self::NeoForge => "NeoForge",
        }
    }

    pub fn source(self) -> &'static str {
        match self {
            Self::Vanilla => "Mojang (piston-meta.mojang.com)",
            Self::Paper => "PaperMC (api.papermc.io)",
            Self::Fabric => "FabricMC (meta.fabricmc.net)",
            Self::Forge => "MinecraftForge (maven.minecraftforge.net)",
            Self::NeoForge => "NeoForged (maven.neoforged.net)",
        }
    }

    /// File placed in the target folder (Forge/NeoForge get an installer).
    pub fn artifact(self) -> &'static str {
        match self {
            Self::Vanilla => "server.jar",
            Self::Paper => "paper.jar",
            Self::Fabric => "fabric-server-launch.jar",
            Self::Forge => "forge-installer.jar",
            Self::NeoForge => "neoforge-installer.jar",
        }
    }

    pub fn needs_installer(self) -> bool {
        matches!(self, Self::Forge | Self::NeoForge)
    }

    /// Rough download footprint in bytes (jar/installer + generated files).
    pub fn estimate_bytes(self) -> u64 {
        match self {
            Self::Vanilla => 70 * 1024 * 1024,
            Self::Paper => 70 * 1024 * 1024,
            Self::Fabric => 90 * 1024 * 1024,
            Self::Forge => 280 * 1024 * 1024,
            Self::NeoForge => 280 * 1024 * 1024,
        }
    }
}

/// Java major version required by a Minecraft version string like `1.20.4`.
pub fn required_java(mc_version: &str) -> u32 {
    let parts: Vec<u32> = mc_version
        .trim()
        .trim_start_matches('v')
        .split(['.', '-'])
        .take_while(|p| p.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|p| p.parse().ok())
        .collect();
    match parts.as_slice() {
        [1, minor, ..] if *minor >= 21 => 21,
        [1, 20, patch, ..] if *patch >= 5 => 21,
        [1, minor, ..] if *minor >= 18 => 17,
        [1, 17, ..] => 16,
        _ => 8,
    }
}

fn parse_java_version(part: &str) -> Option<u32> {
    let mut fields = part.split(['.', '_', '-', '+']);
    let first: u32 = fields.next()?.trim_start_matches('v').parse().ok()?;
    if first == 1 {
        fields.next()?.parse().ok()
    } else {
        Some(first)
    }
}

/// Parse `java -version` output (stderr) into a major version.
pub fn parse_java_major(output: &str) -> Option<u32> {
    for line in output.lines() {
        if let Some(idx) = line.find("version \"") {
            let rest = &line[idx + "version \"".len()..];
            if let Some(version) = rest.split('"').next() {
                return parse_java_version(version);
            }
        }
    }
    for token in output.split_whitespace() {
        let token = token.trim_matches(|c: char| c == '"' || c == ',' || c == '\'');
        if token.chars().next().is_some_and(|c| c.is_ascii_digit())
            && let Some(major) = parse_java_version(token)
        {
            return Some(major);
        }
    }
    None
}

/// Run `<java> -version` and return its major version.
pub fn detect_java(binary: &str) -> Option<u32> {
    let out = Command::new(binary)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_java_major(&text)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanStep {
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub software: Software,
    pub mc_version: String,
    pub target: String,
    pub java_required: u32,
    pub java_detected: Option<u32>,
    pub memory: String,
    pub disk_need: u64,
    pub disk_free: Option<u64>,
    pub steps: Vec<PlanStep>,
    pub warnings: Vec<String>,
    pub resumable: bool,
    pub can_install: bool,
}

#[cfg(unix)]
fn available_space(path: &Path) -> Option<u64> {
    let mut probe: &Path = path;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    let out = Command::new("df")
        .args(["-kP", "--"])
        .arg(probe)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().nth(1)?;
    let kb: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
    Some(kb * 1024)
}

#[cfg(not(unix))]
fn available_space(_path: &Path) -> Option<u64> {
    None
}

fn artifact_bytes(target: &Path, software: Software) -> u64 {
    std::fs::metadata(target.join(software.artifact()))
        .map(|m| m.len())
        .unwrap_or(0)
}

/// Preview an installation without downloading anything.
pub fn plan(cfg: &Config, software: Software, mc_version: &str, target: &str) -> Plan {
    plan_with_java(cfg, software, mc_version, target, detect_java(&cfg.java))
}

pub fn plan_with_java(
    cfg: &Config,
    software: Software,
    mc_version: &str,
    target: &str,
    java_detected: Option<u32>,
) -> Plan {
    let version = mc_version.trim().to_string();
    let target_trimmed = target.trim().to_string();
    let java_required = if version.is_empty() {
        0
    } else {
        required_java(&version)
    };
    let target_path = Path::new(&target_trimmed);
    let disk_need = software.estimate_bytes();
    let disk_free = if target_trimmed.is_empty() {
        None
    } else {
        available_space(target_path)
    };
    let resumable = !target_trimmed.is_empty()
        && Path::new(&target_trimmed).is_dir()
        && load_state(target_path).is_some_and(|s| {
            s.status != "complete"
                && s.software.eq_ignore_ascii_case(software.name())
                && s.mc_version == version
        });
    let non_empty = target_path.is_dir()
        && std::fs::read_dir(target_path)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false);

    let artifact = software.artifact();
    let mut steps = vec![
        PlanStep {
            title: "prepare".into(),
            detail: format!("create target folder {}", target_trimmed),
        },
        PlanStep {
            title: "resolve".into(),
            detail: format!(
                "look up the latest {} build for Minecraft {} on {}",
                software.name(),
                version,
                software.source()
            ),
        },
        PlanStep {
            title: "download".into(),
            detail: format!(
                "download {} to {} (resumable .part file)",
                artifact, artifact
            ),
        },
    ];
    if software.needs_installer() {
        steps.push(PlanStep {
            title: "run installer".into(),
            detail: format!("{} -jar {} --installServer", cfg.java, artifact),
        });
    }
    steps.push(PlanStep {
        title: "finalize".into(),
        detail: "write eula.txt if missing (review and set eula=true) and save a profile".into(),
    });

    let mut warnings: Vec<String> = Vec::new();
    let mut blocking = false;
    if version.is_empty() {
        warnings.push("Enter a Minecraft version (for example 1.20.4).".into());
        blocking = true;
    }
    if target_trimmed.is_empty() {
        warnings.push("Enter a target folder.".into());
        blocking = true;
    }
    if non_empty && !resumable {
        warnings.push(format!(
            "Target folder is not empty: {} (choose an empty/new folder)",
            target_trimmed
        ));
        blocking = true;
    }
    if !version.is_empty() {
        match java_detected {
            Some(found) if found < java_required => {
                warnings.push(format!(
                    "Minecraft {} needs Java {} (found Java {} from {}).",
                    version, java_required, found, cfg.java
                ));
                if software.needs_installer() {
                    blocking = true;
                }
            }
            None => {
                warnings.push(format!(
                    "Could not detect Java from '{}' (needs Java {}).",
                    cfg.java, java_required
                ));
                if software.needs_installer() {
                    blocking = true;
                }
            }
            _ => {}
        }
    }
    if let Some(free) = disk_free
        && !target_trimmed.is_empty()
        && free < disk_need
    {
        warnings.push(format!(
            "Only {} free at the target, about {} is needed.",
            crate::backups::human_size(free),
            crate::backups::human_size(disk_need)
        ));
        blocking = true;
    }
    if resumable {
        warnings.push("An interrupted installation was found and will be resumed.".into());
    }

    Plan {
        software,
        mc_version: version,
        target: target_trimmed,
        java_required,
        java_detected,
        memory: cfg.jvm_args.clone(),
        disk_need,
        disk_free,
        steps,
        warnings,
        resumable,
        can_install: !blocking,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallState {
    pub software: String,
    pub mc_version: String,
    pub target: String,
    /// in_progress, complete or failed
    pub status: String,
    pub message: String,
    pub url: String,
    pub filename: String,
    pub installer: bool,
    #[serde(default)]
    pub steps_done: Vec<String>,
}

pub fn state_path(target: &Path) -> PathBuf {
    target.join(".mcctl-install.json")
}

pub fn load_state(target: &Path) -> Option<InstallState> {
    let text = std::fs::read_to_string(state_path(target)).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_state(target: &Path, state: &InstallState) -> Result<(), String> {
    let path = state_path(target);
    let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    std::fs::write(&path, text + "\n")
        .map_err(|e| format!("save install state {}: {}", path.display(), e))
}

#[derive(Debug, Clone)]
struct Source {
    url: String,
    filename: String,
    installer: bool,
}

pub(crate) fn http_get(url: &str) -> Result<String, String> {
    let out = Command::new("curl")
        .args(["-fsSL", "-m", "30", "-H", "User-Agent: mcctl"])
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("curl is not available: {}", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("request failed: {}", url)
        } else {
            format!("request failed ({}): {}", url, err)
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn curl_download(url: &str, part: &Path, resume: bool) -> Result<(), String> {
    let mut cmd = Command::new("curl");
    cmd.args(["-fL", "--retry", "2", "-m", "900"]);
    if resume {
        cmd.args(["-C", "-"]);
    }
    let out = cmd
        .arg("-o")
        .arg(part)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("curl is not available: {}", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("download failed: {}", err));
    }
    Ok(())
}

// ---- official-source payload parsers (pure, unit-tested) ----

pub fn parse_vanilla_manifest(json: &str, version: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .get("versions")?
        .as_array()?
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(version))?
        .get("url")?
        .as_str()
        .map(str::to_string)
}

pub fn parse_vanilla_server_url(json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .pointer("/downloads/server/url")?
        .as_str()
        .map(str::to_string)
}

pub fn parse_paper_builds(json: &str) -> Option<u32> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .get("builds")?
        .as_array()?
        .iter()
        .filter_map(Value::as_u64)
        .max()
        .map(|n| n as u32)
}

pub fn parse_paper_download(json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .pointer("/downloads/application/name")?
        .as_str()
        .map(str::to_string)
}

pub fn parse_fabric_loader(json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .as_array()?
        .first()?
        .pointer("/loader/version")?
        .as_str()
        .map(str::to_string)
}

pub fn parse_fabric_installer(json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    value
        .as_array()?
        .first()?
        .get("version")?
        .as_str()
        .map(str::to_string)
}

pub fn parse_forge_promo(json: &str, mc_version: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    let promos = value.get("promos")?.as_object()?;
    let recommended = promos
        .get(&format!("{}-recommended", mc_version))
        .and_then(Value::as_str);
    let latest = promos
        .get(&format!("{}-latest", mc_version))
        .and_then(Value::as_str);
    recommended.or(latest).map(str::to_string)
}

fn version_key(version: &str) -> Vec<u64> {
    version
        .trim()
        .trim_start_matches('v')
        .split(['.', '-', '_'])
        .map(|part| {
            part.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse::<u64>()
                .unwrap_or(0)
        })
        .collect()
}

pub fn parse_neoforge_version(xml: &str, mc_version: &str) -> Option<String> {
    let parts: Vec<&str> = mc_version
        .trim()
        .trim_start_matches('v')
        .split('.')
        .collect();
    let minor: &str = parts.get(1).copied().unwrap_or("0");
    let patch: &str = parts.get(2).copied().unwrap_or("0");
    let prefix = format!("{}.{}.", minor, patch);
    let mut versions: Vec<String> = xml
        .split("<version>")
        .skip(1)
        .filter_map(|chunk| chunk.split("</version>").next())
        .map(|v| v.trim().to_string())
        .filter(|v| v.starts_with(&prefix))
        .collect();
    if versions.is_empty() {
        return None;
    }
    let stable: Vec<String> = versions
        .iter()
        .filter(|v| !v.contains("beta") && !v.contains("alpha"))
        .cloned()
        .collect();
    if !stable.is_empty() {
        versions = stable;
    }
    versions.sort_by_key(|v| version_key(v));
    versions.pop()
}

fn resolve(software: Software, version: &str) -> Result<Source, String> {
    match software {
        Software::Vanilla => {
            let manifest =
                http_get("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")?;
            let url = parse_vanilla_manifest(&manifest, version).ok_or_else(|| {
                format!(
                    "Minecraft {} was not found in Mojang's version manifest",
                    version
                )
            })?;
            let meta = http_get(&url)?;
            let jar = parse_vanilla_server_url(&meta)
                .ok_or_else(|| format!("Minecraft {} has no server download", version))?;
            Ok(Source {
                url: jar,
                filename: "server.jar".into(),
                installer: false,
            })
        }
        Software::Paper => {
            let builds_json = http_get(&format!(
                "https://api.papermc.io/v2/projects/paper/versions/{}",
                version
            ))?;
            let build = parse_paper_builds(&builds_json)
                .ok_or_else(|| format!("Paper has no builds for Minecraft {}", version))?;
            let build_json = http_get(&format!(
                "https://api.papermc.io/v2/projects/paper/versions/{}/builds/{}",
                version, build
            ))?;
            let name = parse_paper_download(&build_json)
                .ok_or_else(|| format!("Paper build {} has no download", build))?;
            let url = format!(
                "https://api.papermc.io/v2/projects/paper/versions/{}/builds/{}/downloads/{}",
                version, build, name
            );
            Ok(Source {
                url,
                filename: "paper.jar".into(),
                installer: false,
            })
        }
        Software::Fabric => {
            let loader_json = http_get(&format!(
                "https://meta.fabricmc.net/v2/versions/loader/{}",
                version
            ))?;
            let loader = parse_fabric_loader(&loader_json)
                .ok_or_else(|| format!("Fabric has no loader for Minecraft {}", version))?;
            let installer_json = http_get("https://meta.fabricmc.net/v2/versions/installer")?;
            let installer =
                parse_fabric_installer(&installer_json).ok_or("Fabric has no installer version")?;
            let url = format!(
                "https://meta.fabricmc.net/v2/versions/loader/{}/{}/{}/server/jar",
                version, loader, installer
            );
            Ok(Source {
                url,
                filename: "fabric-server-launch.jar".into(),
                installer: false,
            })
        }
        Software::Forge => {
            let promos = http_get(
                "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json",
            )?;
            let forge = parse_forge_promo(&promos, version)
                .ok_or_else(|| format!("Forge has no build for Minecraft {}", version))?;
            let url = format!(
                "https://maven.minecraftforge.net/net/minecraftforge/forge/{mc}-{forge}/forge-{mc}-{forge}-installer.jar",
                mc = version,
                forge = forge
            );
            Ok(Source {
                url,
                filename: "forge-installer.jar".into(),
                installer: true,
            })
        }
        Software::NeoForge => {
            let xml = http_get(
                "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml",
            )?;
            let ver = parse_neoforge_version(&xml, version)
                .ok_or_else(|| format!("NeoForge has no build for Minecraft {}", version))?;
            let url = format!(
                "https://maven.neoforged.net/releases/net/neoforged/neoforge/{ver}/neoforge-{ver}-installer.jar",
                ver = ver
            );
            Ok(Source {
                url,
                filename: "neoforge-installer.jar".into(),
                installer: true,
            })
        }
    }
}

/// Download and install a server. Safe to call again after an interruption:
/// completed steps are skipped and a partial download is resumed.
pub fn execute(
    cfg: &Config,
    software: Software,
    mc_version: &str,
    target: &str,
) -> Result<String, String> {
    let plan = plan(cfg, software, mc_version, target);
    if plan.mc_version.is_empty() {
        return Err("enter a Minecraft version".into());
    }
    if plan.target.is_empty() {
        return Err("enter a target folder".into());
    }
    let dir = Path::new(&plan.target);
    let existing = load_state(dir);
    if let Some(state) = &existing
        && state.status == "complete"
        && state.software.eq_ignore_ascii_case(software.name())
        && state.mc_version == plan.mc_version
    {
        return Ok(format!(
            "{} {} is already installed in {}",
            software.name(),
            plan.mc_version,
            dir.display()
        ));
    }
    let resumable = existing.as_ref().is_some_and(|s| {
        s.status != "complete"
            && s.software.eq_ignore_ascii_case(software.name())
            && s.mc_version == plan.mc_version
    });
    if dir.is_dir()
        && std::fs::read_dir(dir)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false)
        && !resumable
    {
        return Err(format!("target folder is not empty: {}", dir.display()));
    }
    if let (Some(free), Some(_)) = (plan.disk_free, Some(()))
        && free < plan.disk_need
    {
        return Err(format!(
            "not enough free disk space at {} (need about {}, have {})",
            dir.display(),
            crate::backups::human_size(plan.disk_need),
            crate::backups::human_size(free)
        ));
    }
    if software.needs_installer() {
        let detected = detect_java(&cfg.java);
        if detected.is_none_or(|v| v < plan.java_required) {
            return Err(format!(
                "{} needs Java {} (detected {})",
                software.name(),
                plan.java_required,
                detected
                    .map(|v| format!("Java {}", v))
                    .unwrap_or_else(|| format!("no usable '{}'", cfg.java))
            ));
        }
    }

    std::fs::create_dir_all(dir)
        .map_err(|e| format!("create target folder {}: {}", dir.display(), e))?;

    let mut state = existing.unwrap_or_else(|| InstallState {
        software: software.name().into(),
        mc_version: plan.mc_version.clone(),
        target: plan.target.clone(),
        status: "in_progress".into(),
        ..Default::default()
    });
    state.status = "in_progress".into();
    state.message = "resolving download source".into();
    save_state(dir, &state)?;

    let has = |state: &InstallState, step: &str| state.steps_done.iter().any(|s| s == step);

    if !has(&state, "resolve") {
        let source = resolve(software, &plan.mc_version).inspect_err(|e| {
            state.status = "failed".into();
            state.message = e.clone();
            let _ = save_state(dir, &state);
        })?;
        state.url = source.url;
        state.filename = source.filename;
        state.installer = source.installer;
        state.steps_done.push("resolve".into());
        state.message = format!("resolved {}", state.url);
        save_state(dir, &state)?;
    }

    let dest = dir.join(&state.filename);
    let part = dir.join(format!("{}.part", state.filename));
    if !has(&state, "download") {
        if !dest.is_file() {
            state.message = format!("downloading {}", state.url);
            save_state(dir, &state)?;
            let resume = part.metadata().map(|m| m.len() > 0).unwrap_or(false);
            if let Err(e) = curl_download(&state.url, &part, resume) {
                state.status = "failed".into();
                state.message = e.clone();
                let _ = save_state(dir, &state);
                return Err(e);
            }
            std::fs::rename(&part, &dest)
                .map_err(|e| format!("finish download {}: {}", dest.display(), e))?;
        }
        state.steps_done.push("download".into());
        state.message = format!("downloaded {}", state.filename);
        save_state(dir, &state)?;
    }

    if state.installer && !has(&state, "install_server") {
        state.message = format!("running {} installer", software.name());
        save_state(dir, &state)?;
        let out = Command::new(&cfg.java)
            .arg("-jar")
            .arg(&dest)
            .arg("--installServer")
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("run installer with '{}': {}", cfg.java, e))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let tail: String = format!("{}{}", stdout, stderr)
                .lines()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" | ");
            let msg = format!("installer failed: {}", tail);
            state.status = "failed".into();
            state.message = msg.clone();
            let _ = save_state(dir, &state);
            return Err(msg);
        }
        let _ = std::fs::remove_file(&dest);
        state.steps_done.push("install_server".into());
        state.message = "server installer finished".into();
        save_state(dir, &state)?;
    }

    if !has(&state, "finalize") {
        let eula = dir.join("eula.txt");
        if !eula.exists() {
            let _ = std::fs::write(
                &eula,
                "#By changing the setting below to TRUE you are indicating your agreement to our EULA (https://aka.ms/MinecraftEULA).\neula=false\n",
            );
        }
        state.steps_done.push("finalize".into());
        state.status = "complete".into();
        state.message = format!(
            "installed {} {} ({} downloaded, memory {})",
            software.name(),
            plan.mc_version,
            crate::backups::human_size(artifact_bytes(dir, software)),
            cfg.jvm_args
        );
        save_state(dir, &state)?;
    }
    Ok(format!(
        "installed {} {} in {}",
        software.name(),
        plan.mc_version,
        dir.display()
    ))
}

/// Remove leftover `.part` files, installer jars and state from an interrupted
/// installation. Installed server files are left untouched.
pub fn cleanup_partial(target: &str) -> Result<String, String> {
    let dir = Path::new(target.trim());
    if !dir.is_dir() {
        return Err(format!("target folder not found: {}", dir.display()));
    }
    let Some(state) = load_state(dir) else {
        let mut removed = 0;
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().ends_with(".part")
                    && std::fs::remove_file(entry.path()).is_ok()
                {
                    removed += 1;
                }
            }
        }
        return Ok(if removed == 0 {
            "no interrupted installation to clean".into()
        } else {
            format!("removed {} partial file(s)", removed)
        });
    };
    if state.status == "complete" {
        return Ok("installation is complete - nothing to clean".into());
    }
    let mut removed = 0;
    for name in [format!("{}.part", state.filename), state.filename.clone()] {
        if name.is_empty() {
            continue;
        }
        let path = dir.join(&name);
        if path.is_file() && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    if std::fs::remove_file(state_path(dir)).is_ok() {
        removed += 1;
    }
    Ok(format!(
        "cleaned up {} leftover file(s) from the interrupted install",
        removed
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_java_tracks_minecraft_versions() {
        assert_eq!(required_java("1.16.5"), 8);
        assert_eq!(required_java("1.17.1"), 16);
        assert_eq!(required_java("1.18"), 17);
        assert_eq!(required_java("1.20.4"), 17);
        assert_eq!(required_java("1.20.5"), 21);
        assert_eq!(required_java("1.21"), 21);
        assert_eq!(required_java("1.21.4"), 21);
    }

    #[test]
    fn parses_java_version_output() {
        assert_eq!(
            parse_java_major("openjdk version \"21.0.2\" 2024-01-16"),
            Some(21)
        );
        assert_eq!(
            parse_java_major("java version \"1.8.0_392\"\nJava(TM) SE Runtime"),
            Some(8)
        );
        assert_eq!(parse_java_major("garbage"), None);
    }

    #[test]
    fn parses_official_source_payloads() {
        let manifest = r#"{"versions":[{"id":"1.20.4","url":"https://example.com/1.20.4.json"}]}"#;
        assert_eq!(
            parse_vanilla_manifest(manifest, "1.20.4").as_deref(),
            Some("https://example.com/1.20.4.json")
        );
        assert_eq!(parse_vanilla_manifest(manifest, "1.19"), None);
        assert_eq!(
            parse_vanilla_server_url(
                r#"{"downloads":{"server":{"url":"https://example.com/server.jar"}}}"#
            )
            .as_deref(),
            Some("https://example.com/server.jar")
        );
        assert_eq!(parse_paper_builds(r#"{"builds":[1,10,7]}"#), Some(10));
        assert_eq!(
            parse_paper_download(r#"{"downloads":{"application":{"name":"paper-1.20.4-10.jar"}}}"#)
                .as_deref(),
            Some("paper-1.20.4-10.jar")
        );
        assert_eq!(
            parse_fabric_loader(r#"[{"loader":{"version":"0.15.11"}}]"#).as_deref(),
            Some("0.15.11")
        );
        assert_eq!(
            parse_fabric_installer(r#"[{"version":"1.0.1","url":"x"}]"#).as_deref(),
            Some("1.0.1")
        );
        let promos = r#"{"promos":{"1.20.4-recommended":"47.2.0","1.20.4-latest":"47.2.3","1.19-recommended":"43.2.0"}}"#;
        assert_eq!(
            parse_forge_promo(promos, "1.20.4").as_deref(),
            Some("47.2.0")
        );
        assert_eq!(parse_forge_promo(promos, "1.19").as_deref(), Some("43.2.0"));
        assert_eq!(parse_forge_promo(promos, "1.12"), None);
        let xml = "<metadata><versioning><versions>\
            <version>20.4.237</version><version>20.4.241-beta</version>\
            <version>21.1.1</version><version>21.1.0</version>\
            </versions></versioning></metadata>";
        assert_eq!(
            parse_neoforge_version(xml, "1.20.4").as_deref(),
            Some("20.4.237")
        );
        // 1.20.4's 20.4.241-beta is the only 20.4 build? no, 20.4.237 is stable.
        assert_eq!(
            parse_neoforge_version(xml, "1.21.1").as_deref(),
            Some("21.1.1")
        );
    }

    #[test]
    fn plan_previews_steps_disk_memory_and_java() {
        let dir = std::env::temp_dir().join(format!("mcctl-install-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = Config {
            server_dir: dir.to_string_lossy().into_owned(),
            java: "java".into(),
            jvm_args: "-Xmx4G".into(),
            ..Default::default()
        };
        let target = dir.join("new-server");
        let target_str = target.to_string_lossy().into_owned();
        let preview = plan_with_java(&cfg, Software::Paper, "1.20.4", &target_str, Some(21));
        assert_eq!(preview.java_required, 17);
        assert_eq!(preview.java_detected, Some(21));
        assert_eq!(preview.memory, "-Xmx4G");
        assert!(preview.disk_need > 0);
        assert!(preview.can_install);
        assert!(preview.steps.iter().any(|s| s.title == "download"));
        assert!(!preview.steps.iter().any(|s| s.title == "run installer"));
        assert!(preview.warnings.is_empty(), "{:?}", preview.warnings);

        let forge = plan_with_java(&cfg, Software::Forge, "1.20.4", &target_str, Some(17));
        assert!(forge.steps.iter().any(|s| s.title == "run installer"));
        assert!(forge.can_install, "{:?}", forge.warnings);

        let old_java = plan_with_java(&cfg, Software::Forge, "1.20.4", &target_str, Some(8));
        assert!(!old_java.can_install);
        assert!(
            old_java
                .warnings
                .iter()
                .any(|w| w.contains("needs Java 17"))
        );

        // Non-empty target blocks a fresh install.
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("existing.txt"), "x").unwrap();
        let blocked = plan_with_java(&cfg, Software::Paper, "1.20.4", &target_str, Some(21));
        assert!(!blocked.can_install);
        assert!(blocked.warnings.iter().any(|w| w.contains("not empty")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interrupted_state_resumes_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!("mcctl-install-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = InstallState {
            software: "Forge".into(),
            mc_version: "1.20.4".into(),
            target: dir.to_string_lossy().into_owned(),
            status: "failed".into(),
            message: "download failed".into(),
            url: "https://example.com/forge.jar".into(),
            filename: "forge-installer.jar".into(),
            installer: true,
            steps_done: vec!["resolve".into()],
        };
        save_state(&dir, &state).unwrap();
        assert_eq!(load_state(&dir).unwrap().mc_version, "1.20.4");
        std::fs::write(dir.join("forge-installer.jar.part"), "partial").unwrap();
        let msg = cleanup_partial(&dir.to_string_lossy()).unwrap();
        assert!(msg.contains("cleaned up"), "{}", msg);
        assert!(!dir.join("forge-installer.jar.part").exists());
        assert!(!state_path(&dir).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
