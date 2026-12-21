# Changelog

Notable changes for mcctl. Versions follow semver.

## [1.4.0] - 2026-12-21

### Added

- Server tooling: crash analysis, world inspection, installer, import from a
  server folder or ZIP, safe updates with rollback points, and scheduled
  maintenance.
- Per-page Basic/Advanced disclosure with a shared pinned switch (`a` or
  click) on Properties, App Settings, Backups, Mods, World, Install, Import,
  Updates and Maintenance. Safety warnings and blocking errors stay visible in
  Basic mode.
- Rust command-line interface: `start`, `stop`, `restart`, `status`, `logs`,
  `console`, `doctor`, `profile`, `backup` and `mods`, with `--server`,
  `--json` and `--config`. Running `mcctl` with no command still opens the TUI.
- MIT license.

### Changed

- Sidebar regrouped into main, server, diagnostics, lifecycle and system.
  Configuration is now Properties (still `8`); Settings is now App Settings
  (still `0`). All existing shortcuts are unchanged.
- App Settings edits now save automatically; the header says so and `Ctrl+S`
  still forces a save.
- Backups actions use clearer labels (`delete old backups`), and footers show
  the current page's `a: advanced` hint.
### Fixed

- Reset settings now asks for confirmation before discarding configuration.
- Removed the misleading save-settings chip and redundant Import destination
  action; custom Mods and Backups renderers now show the advanced switch.

## [1.3.0] - 2026-12-20

### Added

- Server profiles: keep several servers in one config and switch in Settings
  (folder, Java, memory/JVM args, jar, tmux, ping, backups, RCON).
- Mods: metadata from jar manifests, duplicate detection, enable/disable by
  rename, modpack diff, search, enabled/disabled sections, multi-select.
- Monitoring: CPU/memory/TPS history with sparklines, player activity history.
- Inputs: readline shortcuts (word delete/move, kill line) and a visible cursor.
- `MCCTL_CONFIG` to point a dev build at a scratch config.

### Fixed

- Backups are atomic and restores are verified against a file manifest.
- Errors name the operation and path, and the UI shows them as errors.
- Dashboard monitoring rows were not drawn.
- CPU is shown as machine-wide percent, with the raw figure in cores.
- The TPS row is hidden when the server has no `/tps` command.
- Windows clippy dead-code failure; dependency-audit config; Windows CI job.
- Fresh Linux and Windows binaries in `dist/` with `SHA256SUMS`.

## [1.2.0] - 2026-12-19

### Added

- **What's-new dialog** before updating: scrollable release notes with
  Update/Close buttons.
- **Self-restart** after an update, with an "updated to vX" toast.
- Release notes closed unread stay available in Settings as "update notes".
- Situational update action row: check -> checking -> update/retry, with
  no-connection feedback.

### Changed

- Faster TUI: less polling and allocation in the worker loop and renderer
  (blocking input wait, tail-only log reads, cached sizes, cheaper snapshots).

## [1.1.0] - 2026-12-18

### Added

- Self-update: checks GitHub releases and can install the new binary from
  Settings or the Dashboard.
- Semver-aware version comparison, including pre-releases.
- Native file/folder pickers for the server icon, server folder, backup
  folder and Java binary.

### Changed

- Windows support for process detection, starting/stopping, agents and ports
  (console via RCON on Windows).

## [1.0.0] - 2026-12-18

### Added

- First public release: a terminal UI for managing a Minecraft server with
  dashboard, console, players, agents, logs, backups, mods, properties,
  doctor, settings and setup views.
- Mouse and keyboard navigation, tmux-backed server control, themes and
  icon styles.
