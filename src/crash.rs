//! Crash analyzer: match common failure patterns in `logs/latest.log` and
//! `crash-reports/`, explain them, and export a redacted diagnostic report.
use crate::config::Config;
use chrono::Local;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    Confirmed,
    Suspected,
}

impl Confidence {
    pub fn label(self) -> &'static str {
        match self {
            Confidence::Confirmed => "confirmed",
            Confidence::Suspected => "suspected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub cause: String,
    pub confidence: Confidence,
    pub detail: String,
    pub evidence: Vec<String>,
    pub advice: String,
}

struct Rule {
    cause: &'static str,
    patterns: &'static [&'static str],
    detail: &'static str,
    advice: &'static str,
}

const RULES: &[Rule] = &[
    Rule {
        cause: "Out of memory",
        patterns: &[
            "java.lang.outofmemoryerror",
            "outofmemoryerror",
            "gc overhead limit exceeded",
            "there is insufficient memory for the java runtime environment",
            "cannot allocate memory",
            "out of memory",
        ],
        detail: "The JVM ran out of memory (heap or native memory).",
        advice: "Raise -Xmx in JVM arguments or Settings, lower view-distance and \
                 max-players, or remove heavy mods/plugins.",
    },
    Rule {
        cause: "Missing dependency",
        patterns: &[
            "noclassdeffounderror",
            "classnotfoundexception",
            "missing or unsupported mandatory dependencies",
            "is missing but it is required",
            "missing dependency",
            "missing mod",
            "requires mod",
            "could not find or load main class",
            "unable to access jarfile",
        ],
        detail: "A mod, plugin, library or the server jar could not be found.",
        advice: "Install the missing dependency or jar it names, check the mods/ \
                 folder and server jar setting, then restart.",
    },
    Rule {
        cause: "Incompatible Java version",
        patterns: &[
            "unsupportedclassversionerror",
            "compiled by a more recent version of the java runtime",
            "class file version",
            "requires java",
            "requires at least java",
            "unsupported java version",
            "you are running an unsupported java version",
        ],
        detail: "The server jar or a mod needs a different Java version.",
        advice: "Install the Java version named in the error and select it as the \
                 Java binary in Settings.",
    },
];

fn looks_like_error(line: &str) -> bool {
    let low = line.to_lowercase();
    [
        "error",
        "exception",
        "fatal",
        "fail",
        "caused by",
        "crash",
        "missing",
        "unable",
        "could not",
        "out of memory",
        "outofmemory",
        "unsupported",
        "corrupt",
        "invalid",
    ]
    .iter()
    .any(|needle| low.contains(needle))
}

struct Source {
    label: String,
    lines: Vec<String>,
}

fn collect_sources(cfg: &Config) -> Vec<Source> {
    let mut sources = Vec::new();
    let log = crate::core::latest_log(cfg);
    let lines = crate::core::tail_lines(&log, 4000);
    if !lines.is_empty() {
        sources.push(Source {
            label: "latest.log".into(),
            lines,
        });
    }
    let crashes = cfg.sp(&["crash-reports"]);
    let mut reports: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&crashes)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .filter_map(|p| {
                    let at = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
                    Some((at, p))
                })
                .collect()
        })
        .unwrap_or_default();
    reports.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    for (_, path) in reports.into_iter().take(3) {
        let name = path
            .file_name()
            .map(|n| format!("crash-reports/{}", n.to_string_lossy()))
            .unwrap_or_else(|| "crash-report".into());
        let lines = crate::core::tail_lines(&path, 2000);
        if !lines.is_empty() {
            sources.push(Source { label: name, lines });
        }
    }
    sources
}

/// Scan the latest log and recent crash reports for known failure causes.
pub fn analyze(cfg: &Config) -> Vec<Finding> {
    let sources = collect_sources(cfg);
    let mut findings: Vec<Finding> = Vec::new();
    for rule in RULES {
        let mut confirmed = false;
        let mut evidence: Vec<String> = Vec::new();
        for source in &sources {
            for (number, line) in source.lines.iter().enumerate() {
                let low = line.to_lowercase();
                if !rule.patterns.iter().any(|p| low.contains(p)) {
                    continue;
                }
                if looks_like_error(line) {
                    confirmed = true;
                }
                let trimmed = line.trim();
                let entry = format!("{}:{} {}", source.label, number + 1, trimmed);
                if !evidence.iter().any(|e| e.ends_with(trimmed))
                    && evidence.len() < 5
                    && !trimmed.is_empty()
                {
                    evidence.push(entry);
                }
            }
        }
        if evidence.is_empty() {
            continue;
        }
        findings.push(Finding {
            cause: rule.cause.into(),
            confidence: if confirmed {
                Confidence::Confirmed
            } else {
                Confidence::Suspected
            },
            detail: rule.detail.into(),
            evidence,
            advice: rule.advice.into(),
        });
    }
    // Confirmed causes first; keep rule order within each group.
    findings.sort_by_key(|f| match f.confidence {
        Confidence::Confirmed => 0,
        Confidence::Suspected => 1,
    });
    findings
}

const SECRET_KEYS: &[&str] = &[
    "password",
    "passwd",
    "token",
    "secret",
    "api_key",
    "api-key",
    "authorization",
    "rcon.password",
];

/// Replace the value following any `key=value` / `key: value` / `"key": "value"`
/// whose key looks like a credential.
fn redact_secrets(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 16);
    let mut rest = line;
    loop {
        let low_rest = rest.to_lowercase();
        let hit = SECRET_KEYS
            .iter()
            .filter_map(|k| low_rest.find(k).map(|i| (i, k.len())))
            .min_by_key(|(i, _)| *i);
        let Some((idx, key_len)) = hit else {
            out.push_str(rest);
            break;
        };
        let key = &low_rest[idx..idx + key_len];
        let after_key = idx + key_len;
        let tail = &rest[after_key..];
        // Only treat it as a credential when a separator appears right after
        // the key (allowing spaces and quotes around it).
        let mut sep_pos = None;
        for (i, c) in tail.char_indices() {
            if i > 8 {
                break;
            }
            if c == '=' || c == ':' {
                sep_pos = Some((i, c));
                break;
            }
            if !(c.is_whitespace() || c == '"' || c == '\'') {
                break;
            }
        }
        let Some((rel_sep, sep)) = sep_pos else {
            out.push_str(&rest[..after_key]);
            rest = tail;
            continue;
        };
        let value_start = after_key + rel_sep + sep.len_utf8();
        out.push_str(&rest[..value_start]);
        if key == "authorization" {
            // The whole header value (including "Bearer ...") is secret.
            out.push_str(" [redacted]");
            break;
        }
        let mut vs = value_start;
        while let Some(c) = rest[vs..].chars().next() {
            if c.is_whitespace() {
                vs += c.len_utf8();
            } else {
                break;
            }
        }
        out.push_str(&rest[value_start..vs]);
        let quote = match rest[vs..].chars().next() {
            Some(c @ ('"' | '\'')) => Some(c),
            _ => None,
        };
        if let Some(q) = quote {
            out.push(q);
            out.push_str("[redacted]");
            let after = &rest[vs + q.len_utf8()..];
            if let Some(close) = after.find(q) {
                out.push(q);
                rest = &after[close + q.len_utf8()..];
            } else {
                rest = "";
            }
            continue;
        }
        out.push_str("[redacted]");
        let end_rel = rest[vs..]
            .char_indices()
            .find(|(_, c)| c.is_whitespace() || matches!(c, ',' | '}' | ']'))
            .map(|(i, _)| i)
            .unwrap_or(rest.len() - vs);
        rest = &rest[vs + end_rel..];
    }
    out
}

/// Redact credentials and personal home-directory paths from `text`.
pub fn redact_with_home(text: &str, home: &Path, rcon_password: &str) -> String {
    let home_str = home.to_string_lossy();
    let mut result = text
        .lines()
        .map(redact_secrets)
        .map(|line| {
            let mut line = line;
            if !rcon_password.is_empty() {
                line = line.replace(rcon_password, "[redacted]");
            }
            if !home_str.is_empty() {
                line = line.replace(&*home_str, "~");
                let alt = home_str.replace('\\', "/");
                if alt != home_str {
                    line = line.replace(&alt, "~");
                }
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.ends_with('\n') {
        result.push('\n');
    }
    result
}

pub fn redact(text: &str, rcon_password: &str) -> String {
    let home = dirs::home_dir().unwrap_or_default();
    redact_with_home(text, &home, rcon_password)
}

/// Build a self-contained diagnostic report (already redacted).
pub fn diagnostic_report(cfg: &Config, findings: &[Finding]) -> String {
    let mut out = String::new();
    out.push_str("mcctl diagnostic report\n");
    out.push_str(&format!(
        "generated: {}\n",
        Local::now().format("%Y-%m-%d %H:%M:%S")
    ));
    out.push_str(&format!("mcctl: {}\n", env!("CARGO_PKG_VERSION")));
    out.push_str(&format!(
        "server folder: {}\n",
        cfg.sp(&[]).to_string_lossy()
    ));
    out.push_str(&format!(
        "java binary: {} | jvm args: {}\n",
        cfg.java, cfg.jvm_args
    ));
    out.push_str("\n== Findings ==\n");
    if findings.is_empty() {
        out.push_str("No known failure pattern found in latest.log or crash reports.\n");
    }
    for finding in findings {
        out.push_str(&format!(
            "\n[{}] {}\n  {}\n  next: {}\n",
            finding.confidence.label(),
            finding.cause,
            finding.detail,
            finding.advice
        ));
        for line in &finding.evidence {
            out.push_str(&format!("  | {}\n", line));
        }
    }
    out.push_str("\n== Recent log tail ==\n");
    let log = crate::core::latest_log(cfg);
    let lines = crate::core::tail_lines(&log, 120);
    if lines.is_empty() {
        out.push_str("(no logs/latest.log found)\n");
    } else {
        for line in &lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    redact(&out, &cfg.rcon.password)
}

/// Analyze and write the redacted report into the server folder.
pub fn export_report(cfg: &Config) -> Result<(PathBuf, usize), String> {
    let findings = analyze(cfg);
    let report = diagnostic_report(cfg, &findings);
    let dir = cfg.sp(&[]);
    if !dir.is_dir() {
        return Err(format!("server folder not found: {}", dir.display()));
    }
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let path = dir.join(format!("mcctl-diagnostics-{}.txt", stamp));
    std::fs::write(&path, report)
        .map_err(|e| format!("write diagnostic report {}: {}", path.display(), e))?;
    Ok((path, findings.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config(tag: &str) -> Config {
        let dir = std::env::temp_dir().join(format!("mcctl-crash-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::create_dir_all(dir.join("crash-reports")).unwrap();
        Config {
            server_dir: dir.to_string_lossy().into_owned(),
            rcon: crate::config::Rcon {
                password: "hunter2".into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn confirms_out_of_memory_from_latest_log() {
        let cfg = temp_config("oom");
        std::fs::write(
            cfg.sp(&["logs/latest.log"]),
            "[12:00:00] [Server thread/ERROR]: Encountered an unexpected exception\n\
             java.lang.OutOfMemoryError: Java heap space\n\
             \tat net.minecraft.server.MinecraftServer.tick(MinecraftServer.java:1)\n",
        )
        .unwrap();
        let findings = analyze(&cfg);
        let oom = findings
            .iter()
            .find(|f| f.cause == "Out of memory")
            .expect("oom finding");
        assert_eq!(oom.confidence, Confidence::Confirmed);
        assert!(oom.evidence.iter().any(|e| e.contains("OutOfMemoryError")));
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn confirms_missing_dependency_from_crash_report() {
        let cfg = temp_config("dep");
        std::fs::write(
            cfg.sp(&["crash-reports/crash-2026-12-19.txt"]),
            "java.lang.NoClassDefFoundError: net/fabricmc/loader/impl/FabricLoader\n\
             Caused by: java.lang.ClassNotFoundException: foo.bar.Missing\n",
        )
        .unwrap();
        let findings = analyze(&cfg);
        let dep = findings
            .iter()
            .find(|f| f.cause == "Missing dependency")
            .expect("dependency finding");
        assert_eq!(dep.confidence, Confidence::Confirmed);
        assert!(dep.evidence.iter().any(|e| e.contains("crash-reports/")));
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn suspects_java_mismatch_when_only_hinted() {
        let cfg = temp_config("java");
        std::fs::write(
            cfg.sp(&["logs/latest.log"]),
            "[12:00:00] [main/INFO]: Mod foo requires Java 21 or newer\n",
        )
        .unwrap();
        let findings = analyze(&cfg);
        let java = findings
            .iter()
            .find(|f| f.cause == "Incompatible Java version")
            .expect("java finding");
        assert_eq!(java.confidence, Confidence::Suspected);
        // Add a hard failure and it becomes confirmed.
        std::fs::write(
            cfg.sp(&["logs/latest.log"]),
            "java.lang.UnsupportedClassVersionError: foo has been compiled by a more recent version of the Java Runtime\n",
        )
        .unwrap();
        let findings = analyze(&cfg);
        let java = findings
            .iter()
            .find(|f| f.cause == "Incompatible Java version")
            .unwrap();
        assert_eq!(java.confidence, Confidence::Confirmed);
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }

    #[test]
    fn redacts_passwords_tokens_and_home_paths() {
        let home = Path::new("/home/alice");
        let text = "\
server folder: /home/alice/server
rcon.password=supersecret
password = topsecret
\"token\": \"abc123\"
Authorization: Bearer eyJhbGciOi.payload.sig
safe line: level-name=world
";
        let redacted = redact_with_home(text, home, "supersecret");
        assert!(redacted.contains("~/server"), "{}", redacted);
        assert!(
            redacted.contains("rcon.password=[redacted]"),
            "{}",
            redacted
        );
        assert!(redacted.contains("password = [redacted]"), "{}", redacted);
        assert!(
            redacted.contains("\"token\": \"[redacted]\""),
            "{}",
            redacted
        );
        assert!(!redacted.contains("eyJhbGciOi"), "{}", redacted);
        assert!(
            redacted.contains("safe line: level-name=world"),
            "{}",
            redacted
        );
        for secret in ["supersecret", "topsecret", "abc123", "/home/alice"] {
            assert!(
                !redacted.contains(secret),
                "leaked {}: {}",
                secret,
                redacted
            );
        }
    }

    #[test]
    fn exported_report_is_written_redacted_and_lists_findings() {
        let cfg = temp_config("export");
        std::fs::write(
            cfg.sp(&["logs/latest.log"]),
            format!(
                "path={}/world\njava.lang.OutOfMemoryError: Java heap space\npassword=hunter2\n",
                cfg.server_dir
            ),
        )
        .unwrap();
        let (path, count) = export_report(&cfg).unwrap();
        assert_eq!(count, 1);
        let report = std::fs::read_to_string(&path).unwrap();
        assert!(report.contains("[confirmed] Out of memory"), "{}", report);
        assert!(report.contains("[redacted]"), "{}", report);
        assert!(!report.contains("hunter2"), "{}", report);
        let _ = std::fs::remove_dir_all(&cfg.server_dir);
    }
}
