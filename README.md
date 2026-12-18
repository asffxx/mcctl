# mcctl

Your Minecraft server, in one terminal window.

mcctl is a fast terminal app for managing a Minecraft server: status, players, console, logs, backups, mods, properties and settings in one place. It ships as a single binary for Linux and Windows.

![mcctl Dashboard](docs/screenshots/dashboard.png)

## What it does

- Shows if the server is online, who is playing, plus memory and uptime.
- Starts, stops and restarts the server, and sends console commands.
- Reads logs with level filters and search, and can pause or follow them.
- Creates, restores and prunes backups.
- Edits `server.properties` with readable names and inline dropdowns.
- Finds tunnel agents (playit, ngrok, cloudflared, FRP, SSH, ...) and copies your public URL.
- Lets you pick a server icon, server folder or Java binary with the native file dialog.
- Runs Doctor checks for Java, EULA, world, tmux/RCON and config.
- Checks GitHub for a newer release and can update itself.

## Why it is convenient

- Everything is one keypress away (`1`-`9`, `0`, `s`).
- Mouse and keyboard both work.
- No hand-editing config or properties files.
- One binary. No Python, Node or other runtime needed.
- Shares its config with the Python CLI.

## Screenshots

| Console | Players |
|:---:|:---:|
| ![Console](docs/screenshots/console.png) | ![Players](docs/screenshots/players.png) |
| **Agents** | **Logs** |
| ![Agents](docs/screenshots/agents.png) | ![Logs](docs/screenshots/logs.png) |
| **Backups** | **Mods** |
| ![Backups](docs/screenshots/backups.png) | ![Mods](docs/screenshots/mods.png) |
| **Properties** | **Doctor** |
| ![Properties](docs/screenshots/properties.png) | ![Doctor](docs/screenshots/doctor.png) |

## Download

Prebuilt releases are on GitHub: [Releases](https://github.com/asffxx/mcctl/releases/latest) (`mcctl-linux-x86_64.tar.gz`, `mcctl-windows-x86_64.zip`). The same builds live in `dist/` and need no Rust, Cargo, Python or compiler.

## Install

Linux:

```bash
bash dist/linux-x86_64/install.sh
```

Windows:

```powershell
.\dist\windows-x86_64\install-windows.bat
```

Both put `mcctl` on your PATH. Run the binary directly from `dist/` if you do not want to install it.

From source (needs Rust):

```bash
bash install.sh                  # Linux
.\install-windows.ps1            # Windows
```

## Use

```bash
mcctl          # open the TUI
mcctl status   # status table (--watch, --json)
mcctl start    # start in tmux
mcctl stop     # graceful stop (--force to kill)
mcctl console  # interactive console, or: mcctl console list
mcctl backup create --label before-update
mcctl props max-players 10
mcctl doctor
```

Run `mcctl --help` for every command.

## Keys

| Key | Action |
| --- | --- |
| `1`-`9`, `0`, `s` | Switch views: Dashboard, Console, Players, Agents, Logs, Backups, Mods, Properties, Doctor, Settings, Setup |
| `↑` / `↓`, `PgUp` / `PgDn`, `Home` / `End` | Move selection |
| `Enter` | Run action, open view, send command, choose dropdown value |
| `Tab` | Complete console command |
| `a` | Toggle advanced properties (or autodetect server folder in Setup) |
| `c` / `r` | New backup, rescan agents, rerun Doctor |
| `Esc` | Close dropdown or modal, leave console input |
| `Ctrl+T` | Cycle theme |
| `Ctrl+S` | Save settings |
| `Ctrl+C` | Quit |
| Mouse wheel | Free scroll (scrolls an open dropdown first) |

## Config

Linux: `~/.config/mcctl/config.json`
Windows: `%APPDATA%\mcctl\config.json`

`mcctl config` prints the active config. `mcctl config --init` writes a starter file.

On Windows the server runs as a detached process and console commands use RCON, so set `enable-rcon=true` and `rcon.password` in `server.properties`.

## Develop

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --release
```

`make snapshot` dumps golden frames for every view. `make install` rebuilds and installs the binary and wrapper.
