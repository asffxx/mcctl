//! End-to-end checks for the CLI: exit codes, scratch configs, no TUI.
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mcctl-rs")
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mcctl-cli-it-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// JSON on both platforms: forward slashes are accepted by Windows too.
fn json_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn write_config(dir: &Path, server_dir: &Path, extra: &str) -> PathBuf {
    let config = dir.join("config.json");
    let text = format!(
        r#"{{"server_dir": "{}", "tmux_session": "mcctl-it-{}"{}}}"#,
        json_path(server_dir),
        std::process::id(),
        extra
    );
    std::fs::write(&config, text).unwrap();
    config
}

fn run(config: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .env("MCCTL_CONFIG", config)
        .stdin(Stdio::null())
        .args(args)
        .output()
        .unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn help_and_version_exit_zero() {
    for args in [["--help"], ["--version"]] {
        let out = Command::new(bin()).args(args).output().unwrap();
        assert!(out.status.success(), "{:?}", args);
        assert!(!stdout(&out).is_empty());
    }
}

#[test]
fn unknown_command_exits_2() {
    let out = Command::new(bin()).arg("nope").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn status_uses_a_scratch_config_and_exits_zero_when_stopped() {
    let dir = scratch("status");
    let server = dir.join("server");
    std::fs::create_dir_all(&server).unwrap();
    let config = write_config(&dir, &server, "");
    let out = run(&config, &["status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("Server   default"), "{}", text);
    assert!(text.contains("State    stopped"), "{}", text);

    let out = run(&config, &["status", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.contains(r#""running": false"#), "{}", text);
    assert!(text.contains(r#""profile": "default""#), "{}", text);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_subcommand_in_a_pipe_prints_status_instead_of_the_tui() {
    let dir = scratch("pipe");
    let server = dir.join("server");
    std::fs::create_dir_all(&server).unwrap();
    let config = write_config(&dir, &server, "");
    let out = run(&config, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("State    stopped"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn start_with_a_missing_server_folder_exits_1() {
    let dir = scratch("missing");
    let config = write_config(&dir, &dir.join("nope"), "");
    let out = run(&config, &["start", "--no-wait"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("server folder not found"),
        "{}",
        stderr(&out)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stop_is_idempotent_when_nothing_is_running() {
    let dir = scratch("stop");
    let server = dir.join("server");
    std::fs::create_dir_all(&server).unwrap();
    let config = write_config(&dir, &server, "");
    let out = run(&config, &["stop"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("not running"), "{}", stdout(&out));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn server_flag_targets_a_profile_without_changing_the_active_one() {
    let dir = scratch("server-flag");
    let config = dir.join("config.json");
    let original = r#"{
  "server_dir": "/srv/one",
  "active_profile": "one",
  "profiles": {
    "one": { "server_dir": "/srv/one" },
    "two": { "server_dir": "/srv/two" }
  }
}"#;
    std::fs::write(&config, original).unwrap();

    let out = run(&config, &["--server", "two", "status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("Server   two"), "{}", stdout(&out));

    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);

    let out = run(&config, &["--server", "missing", "status"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("unknown server profile"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn logs_print_the_tail_of_the_server_log() {
    let dir = scratch("logs");
    let server = dir.join("server");
    std::fs::create_dir_all(server.join("logs")).unwrap();
    std::fs::write(server.join("logs/latest.log"), "one\ntwo\nthree\n").unwrap();
    let config = write_config(&dir, &server, "");
    let out = run(&config, &["logs", "-n", "2"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("two") && text.contains("three"), "{}", text);
    assert!(!text.contains("one"), "{}", text);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn console_exits_3_when_the_server_is_stopped() {
    let dir = scratch("console");
    let server = dir.join("server");
    std::fs::create_dir_all(&server).unwrap();
    let config = write_config(&dir, &server, "");
    let out = run(&config, &["console", "say", "hi"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("not running"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_exits_1_when_checks_fail() {
    let dir = scratch("doctor");
    let server = dir.join("server");
    std::fs::create_dir_all(&server).unwrap();
    let config = write_config(&dir, &server, "");
    let out = run(&config, &["doctor"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stdout(&out).contains("problems found"), "{}", stdout(&out));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn profile_create_honors_config_flag_and_leaves_default_untouched() {
    let dir = scratch("profile-config");
    let server = dir.join("server");
    std::fs::create_dir_all(&server).unwrap();
    let default_config = write_config(&dir, &server, "");
    let target = dir.join("target.json");
    std::fs::write(&target, std::fs::read_to_string(&default_config).unwrap()).unwrap();
    let before_default = std::fs::read_to_string(&default_config).unwrap();
    let before_target = std::fs::read_to_string(&target).unwrap();

    let out = Command::new(bin())
        .env("MCCTL_CONFIG", &default_config)
        .stdin(Stdio::null())
        .args([
            "--config",
            target.to_str().unwrap(),
            "profile",
            "create",
            "survival",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(&default_config).unwrap(),
        before_default,
        "--config must not touch the default config"
    );
    let after_target = std::fs::read_to_string(&target).unwrap();
    assert_ne!(after_target, before_target);
    assert!(after_target.contains("survival"), "{}", after_target);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn profile_remove_needs_confirmation_and_protects_the_last_profile() {
    let dir = scratch("profile-remove");
    let server = dir.join("server");
    std::fs::create_dir_all(&server).unwrap();
    let config = write_config(&dir, &server, "");

    // Only the implicit default exists: it cannot be removed.
    let out = run(&config, &["profile", "remove", "default", "--yes"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("only profile"));

    let out = run(&config, &["profile", "create", "second"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    // Non-interactive removal without --yes must not prompt.
    let out = run(&config, &["profile", "remove", "second"]);
    assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
    assert!(stderr(&out).contains("confirmation required"));

    let out = run(&config, &["profile", "use", "default"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let out = run(&config, &["profile", "remove", "second", "--yes"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("active: default"), "{}", stdout(&out));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn profile_list_marks_the_active_profile() {
    let dir = scratch("profile-list");
    let server = dir.join("server");
    std::fs::create_dir_all(&server).unwrap();
    let config = write_config(&dir, &server, "");
    let out = run(&config, &["profile", "list"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("* default"), "{}", stdout(&out));

    let out = run(&config, &["profile", "list", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        stdout(&out).contains(r#""active": true"#),
        "{}",
        stdout(&out)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn server_flag_is_rejected_for_profile_commands() {
    let dir = scratch("profile-server-flag");
    let server = dir.join("server");
    std::fs::create_dir_all(&server).unwrap();
    let config = write_config(&dir, &server, "");
    let out = run(&config, &["--server", "default", "profile", "list"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("cannot be combined"));
    let _ = std::fs::remove_dir_all(&dir);
}

fn write_profiles_config(dir: &Path, active: &str, profiles: &[(&str, &Path)]) -> PathBuf {
    let config = dir.join("config.json");
    let entries: Vec<String> = profiles
        .iter()
        .map(|(name, path)| {
            format!(
                r#""{}": {{"server_dir": "{}", "tmux_session": "tmux-{}", "backup_dir": "{}/backups"}}"#,
                name,
                json_path(path),
                name,
                json_path(path)
            )
        })
        .collect();
    let active_dir = profiles
        .iter()
        .find(|(name, _)| *name == active)
        .map(|(_, path)| *path)
        .unwrap();
    let text = format!(
        r#"{{"server_dir": "{}", "tmux_session": "tmux-{}", "backup_dir": "{}/backups", "active_profile": "{}", "profiles": {{{}}}}}"#,
        json_path(active_dir),
        active,
        json_path(active_dir),
        active,
        entries.join(", ")
    );
    std::fs::write(&config, text).unwrap();
    config
}

#[test]
fn backup_restore_requires_yes_and_preserves_the_world() {
    let dir = scratch("backup-restore");
    let server = dir.join("server");
    std::fs::create_dir_all(server.join("world")).unwrap();
    std::fs::write(server.join("world/level.dat"), "original").unwrap();
    std::fs::write(server.join("server.properties"), "level-name=world\n").unwrap();
    let config = write_config(&dir, &server, "");

    let out = run(&config, &["backup", "create"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let name = std::fs::read_dir(server.join("backups"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .next()
        .unwrap();

    std::fs::write(server.join("world/level.dat"), "changed").unwrap();
    let out = run(&config, &["backup", "restore", &name]);
    assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(server.join("world/level.dat")).unwrap(),
        "changed",
        "an unconfirmed restore must not touch the world"
    );

    let out = run(&config, &["backup", "restore", &name, "--yes"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(server.join("world/level.dat")).unwrap(),
        "original"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_prune_validates_and_requires_yes() {
    let dir = scratch("backup-prune");
    let server = dir.join("server");
    std::fs::create_dir_all(server.join("world")).unwrap();
    std::fs::write(server.join("world/level.dat"), "world").unwrap();
    std::fs::write(server.join("server.properties"), "level-name=world\n").unwrap();
    let config = write_config(&dir, &server, "");
    for _ in 0..2 {
        let out = run(&config, &["backup", "create"]);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    }
    let count = || std::fs::read_dir(server.join("backups")).unwrap().count();
    assert_eq!(count(), 2);

    let out = run(&config, &["backup", "prune", "--keep", "0", "--yes"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(count(), 2, "an invalid keep must not delete anything");

    let out = run(&config, &["backup", "prune", "--keep", "1"]);
    assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
    assert_eq!(count(), 2, "an unconfirmed prune must not delete anything");

    let out = run(&config, &["backup", "prune", "--keep", "1", "--yes"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_and_mods_follow_server_flag_without_changing_active_profile() {
    let dir = scratch("server-target");
    let a = dir.join("a");
    let b = dir.join("b");
    for base in [&a, &b] {
        std::fs::create_dir_all(base.join("world")).unwrap();
        std::fs::create_dir_all(base.join("mods")).unwrap();
        std::fs::write(base.join("world/level.dat"), "world").unwrap();
        std::fs::write(base.join("server.properties"), "level-name=world\n").unwrap();
        std::fs::write(base.join("mods/alpha-1.0.jar"), "x").unwrap();
    }
    let config = write_profiles_config(&dir, "a", &[("a", &a), ("b", &b)]);
    let before = std::fs::read_to_string(&config).unwrap();

    let out = run(&config, &["--server", "b", "mods", "disable", "alpha"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(b.join("mods/alpha-1.0.jar.disabled").is_file());
    assert!(
        a.join("mods/alpha-1.0.jar").is_file(),
        "the active profile must not change"
    );

    let out = run(&config, &["--server", "b", "backup", "create"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(std::fs::read_dir(b.join("backups")).unwrap().count(), 1);
    assert!(
        !a.join("backups").exists(),
        "the active profile must not change"
    );

    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        before,
        "--server must not write config"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn config_flag_selects_the_config_file() {
    let dir = scratch("config-flag");
    let server = dir.join("server");
    std::fs::create_dir_all(&server).unwrap();
    let config = write_config(&dir, &server, "");
    let before = std::fs::read_to_string(&config).unwrap();
    let out = Command::new(bin())
        .args(["--config", config.to_str().unwrap(), "status"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("State    stopped"));
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        before,
        "--config must not write the config file"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
