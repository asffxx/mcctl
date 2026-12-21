# mcctl

![Version](https://img.shields.io/badge/version-1.4.0-4c566a)
![Platforms](https://img.shields.io/badge/platform-Linux%20%7C%20Windows-4c566a)

Minecraft server management in the terminal: a keyboard- and mouse-driven TUI for everyday work, and a scriptable CLI for the same operations. It ships as one self-contained Rust binary for Linux and Windows.

## Quick start

### Install

Check [Releases](https://github.com/asffxx/mcctl/releases) for prebuilt Linux and Windows archives. If you need the exact version in this tree (1.4.0), build from source (needs Rust):

Linux:

```bash
bash install.sh
```

Windows:

```powershell
.\install-windows.ps1
```

Both install `mcctl`; the Windows installer adds it to your PATH, and the Linux installer prints a note if `~/.local/bin` is not on yours. The executable is `mcctl-rs`; the installers expose it as `mcctl` (a symlink on Linux, `mcctl.cmd` on Windows).

### First run

```bash
mcctl profile list     # configured servers
mcctl status           # state of the active one
mcctl                  # open the TUI
mcctl --help           # commands, flags and examples
```

Point mcctl at a server folder the first time in the TUI (**App Settings → Server folder** or the **Setup** view), or create a profile:

```bash
mcctl profile create survival --dir ~/servers/survival
mcctl start
```

## Preview

![mcctl dashboard with a running test profile](docs/assets/dashboard.png)

| Server lifecycle | Profiles and backup safety |
| --- | --- |
| ![start, status and graceful stop](docs/assets/lifecycle.gif) | ![profile targeting and refused restore](docs/assets/profiles-backup.gif) |

[Full demo video (69 s, MP4, ~440 KB)](docs/assets/mcctl-demo.mp4) 

## Features

**Server control**
- Start, stop and restart, with graceful shutdown and an explicit `--force` fallback.
- Wait for readiness on start/restart, or return immediately with `--no-wait`.
- Status with process, memory, uptime, tmux/RCON console mode, players and ping.
- Console commands, one-shot or interactive; log tailing and follow.
- Doctor checks for folder, EULA, world, Java, tmux/RCON and config.

**Profiles (multiple servers)**
- Named profiles with their own folder, Java/JVM args, jar, tmux session, ping, backups and RCON.
- One active profile; `--server NAME` targets another for a single command without switching.
- Every new profile gets its own tmux session name.

**Backups**
- World + config backups, or full backups including `mods/` and `config/`.
- Restore verifies the backup manifest first and moves the old world aside instead of deleting it.
- Prune keeps the newest N and shows what will be deleted first.

**Mods**
- Metadata from Fabric, Quilt, Forge, NeoForge and legacy manifests.
- Duplicate detection; enable/disable by renaming instead of deleting.
- Resolve a mod by id, display name or file name; ambiguous matches are refused.

**TUI views**
- Dashboard, Console, Players, Agents, Logs, Backups, Mods, Properties, Doctor, App Settings.
- World inspection, Install, Import, Updates, Maintenance, Crash analysis and Setup.

### TUI keys

| Key | Action |
| --- | --- |
| `1`-`9`, `0` | Dashboard, Console, Players, Agents, Logs, Backups, Mods, Properties, Doctor, App Settings |
| `w` `i` `m` `u` `t` `c` `s` | World, Install, Import, Updates, Maintenance, Crash, Setup |
| `↑` / `↓`, `PgUp` / `PgDn`, `Home` / `End` | Move selection |
| `Enter` | Run action, open view, send command, choose dropdown value |
| `Tab` | Complete console command |
| `a` | Toggle Basic/Advanced on the current page |
| `Esc` | Close dropdown or modal, leave console input |
| `Ctrl+T` / `Ctrl+S` / `Ctrl+C` | Cycle theme / force save / quit |
| Mouse wheel | Scroll (an open dropdown scrolls first) |

## CLI reference

Every command targets the active profile unless `--server` is given.

### Everyday

| Command | Action |
| --- | --- |
| `mcctl` | Open the TUI. In a pipe (or with `--json`) print status instead. |
| `mcctl start [--no-wait]` | Start and wait until ready, or return immediately. |
| `mcctl stop [--force]` | Stop gracefully; `--force` may kill if it does not stop. |
| `mcctl restart` | Restart and wait until ready. |
| `mcctl status` | Show state, process, console, address, players and ping. |
| `mcctl logs [-n N] [-f] [--level L] [--grep TEXT]` | Show or follow the log; filter by level or text. |
| `mcctl console [COMMAND...]` | Send one command, or read commands from stdin. |
| `mcctl doctor` | Run setup checks. Exit 1 if any check fails. |

### Profiles, backups and mods

| Command | Action |
| --- | --- |
| `mcctl profile list` | List profiles; `*` marks the active one. |
| `mcctl profile create NAME [--dir PATH]` | Create a profile by duplicating the active settings, or pointing at a folder. |
| `mcctl profile use NAME` | Switch the active profile. |
| `mcctl profile remove NAME [--yes]` | Remove a profile and its settings (server files stay). The last profile is protected. |
| `mcctl backup create [--label L] [--full]` | Back up the world and config; `--full` adds mods and config folders. |
| `mcctl backup list` | List backups, newest first. |
| `mcctl backup restore ID [--yes]` | Verified restore; the old world is kept aside. |
| `mcctl backup prune [--keep N] [--yes]` | Delete all but the newest N (default: `backup_keep`, at least 1). |
| `mcctl mods list` | List mods with enabled/disabled state. |
| `mcctl mods enable MOD` | Enable by id, name or file name. |
| `mcctl mods disable MOD` | Disable by id, name or file name. |

### Global flags

| Flag | Meaning |
| --- | --- |
| `--server`, `-s NAME` | Target another profile for this command without changing the active one. Rejected for `profile` commands, which change the active profile themselves. |
| `--json` | Machine-readable output where supported. |
| `--config PATH` | Use another config file (also `MCCTL_CONFIG`). |
| `-h`, `--help` / `-V`, `--version` | Help / version. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success (including `status` on a stopped server) |
| `1` | Operation failed, or doctor found problems |
| `2` | Usage error (unknown command, flag or value) |
| `3` | Server not running |
| `4` | Confirmation required |
| `130` | Interrupted (for example, a followed log) |

### Confirmations

`backup restore`, `backup prune` and `profile remove` ask before changing anything when run on a terminal. In a script or pipe they do not prompt: pass `--yes`, or they exit `4` and change nothing. `--json` never prompts. Restore also refuses while the server is running, verifies the backup manifest, and keeps the previous world as `world.pre-restore-*`.

## Requirements

The mcctl binary is standalone: it needs no Rust, Cargo, Python or separately installed argument parser at runtime.

To run and manage a Minecraft server you still need:

- **Java** to run the server.
- **tmux** on Linux for start/stop and the console.
- **RCON** on Windows for console commands: set `enable-rcon=true` and `rcon.password` in `server.properties`. The server runs as a detached process there.

## Configuration

Linux: `~/.config/mcctl/config.json`  
Windows: `%APPDATA%\mcctl\config.json`

The file is JSON and holds the active settings plus all profiles. Use `--config PATH` or `MCCTL_CONFIG` to point at another file. Changes made in the TUI are saved automatically.

## How it compares

These tools overlap but are not the same kind of thing. Capabilities below come from each project's documentation.

| Option | Interface | Deployment | Setup | Best for |
| --- | --- | --- | --- | --- |
| **mcctl 1.4.0** | Terminal TUI + CLI | Single binary on the server machine (Linux/Windows) | Install binary; Java; tmux on Linux | Terminal-first admins managing a local server |
| [**Crafty Controller**](https://craftycontrol.com/) | Self-hosted web panel | Linux/Windows/macOS/Docker service | Install the Python-based panel, then create server instances | Communities and teams that want a browser UI and multiple servers |
| [**AMP**](https://cubecoders.com/AMP) | Web panel + API | Windows/Linux; Docker instances documented | Install AMP and instances; vendor editions/licensing | Multi-game communities and remote administration with vendor support |
| [**tmux**](https://github.com/tmux/tmux/wiki) / [**systemd**](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html) | Terminal multiplexer / service units | Any Unix-like (tmux); Linux with systemd | Install package; write your own scripts or unit file | Operators who already have automation and only want supervision |

**Built-in vs. integration:** mcctl includes server-aware lifecycle, console, logs, doctor, backups, mods and profiles. Crafty and AMP include full web panels; Docker, reverse proxies and similar are deployment integrations. tmux and systemd provide session/process supervision only; status, backups, console and diagnostics are manual scripts or external tools.

**Trade-offs:** web panels are the better fit when you need remote access, multiple users, permissions or a browser from any device. tmux/systemd are the better fit when you already have scripts and want one job done. mcctl is local-terminal first and has no web interface.

Sources: [Crafty Controller](https://craftycontrol.com/) · [Crafty docs](https://docs.craftycontrol.com/) · [AMP](https://cubecoders.com/AMP) · [AMP wiki](https://github.com/CubeCoders/AMP/wiki) · [tmux wiki](https://github.com/tmux/tmux/wiki) · [systemd.service](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html)

## Development

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --all
make check      # fmt-check, lint, test, release build
make snapshot   # golden frames for every view
```

Demo assets were captured from the real application with disposable test data; see [docs/demo.md](docs/demo.md).

## License

MIT - see [LICENSE](LICENSE).
