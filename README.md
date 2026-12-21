# mcctl

Your Minecraft server, in one terminal window.

mcctl is a fast terminal UI for managing a Minecraft server: status, players, console, logs, backups, mods, properties, settings and diagnostics in one place. It ships as a single binary for Linux and Windows.

![mcctl Dashboard](docs/screenshots/dashboard.png)

## Features

- **Live status** — online/offline, players, memory and uptime.
- **Server control** — start, stop, restart and send console commands.
- **Logs** — level filters, search, pause and follow.
- **Backups** — create, restore and prune.
- **Properties** — edit `server.properties` with readable names, inline dropdowns and a Basic/Advanced switch for technical keys.
- **Agents** — finds tunnel and proxy processes (playit, ngrok, cloudflared, FRP, SSH, ...) and copies your public URL.
- **Native pickers** — choose the server icon, server folder, backup folder or Java binary in the system dialog.
- **Doctor** — checks Java, EULA, world, tmux/RCON and config.
- **Updates** — checks releases, shows what's new and can update itself.

Everything is one keypress away (`1`-`9`, `0`, `s`), and both mouse and keyboard work.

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

## Install

Prebuilt releases are on GitHub: [Releases](https://github.com/asffxx/mcctl/releases/latest) (`mcctl-linux-x86_64.tar.gz`, `mcctl-windows-x86_64.zip`). The same builds live in `dist/` and need no compiler or runtime.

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
bash install.sh
```

```powershell
.\install-windows.ps1
```

## Usage

```bash
mcctl            # open the TUI (wrapper installed by install.sh)
mcctl-rs         # run the binary directly
mcctl-rs --help  # usage and keys
mcctl-rs --version
```

## Keys

| Key | Action |
| --- | --- |
| `1`-`9`, `0` | Switch views: Dashboard, Console, Players, Agents, Logs, Backups, Mods, Properties, Doctor, App Settings |
| `w` `i` `m` `u` `t` `c` `s` | Switch views: World, Install, Import, Updates, Maintenance, Crash, Setup |
| `↑` / `↓`, `PgUp` / `PgDn`, `Home` / `End` | Move selection |
| `Enter` | Run action, open view, send command, choose dropdown value |
| `Tab` | Complete console command |
| `a` | Toggle Basic/Advanced on the current page (or autodetect the server folder in Setup) |
| `c` / `r` | Backups: new backup · Agents: rescan · Doctor: rerun · Crash: re-analyze |
| `Esc` | Close dropdown or modal, leave console input |
| `Ctrl+T` | Cycle theme |
| `Ctrl+S` | Force-save settings (edits already save automatically) |
| `Ctrl+C` | Quit |
| Mouse wheel | Free scroll (scrolls an open dropdown first) |

## Config

Linux: `~/.config/mcctl/config.json`
Windows: `%APPDATA%\mcctl\config.json`

The file is read at startup. Changes made in App Settings are saved automatically; `Ctrl+S` also forces a save.

On Windows the server runs as a detached process and console commands use RCON, so set `enable-rcon=true` and `rcon.password` in `server.properties`.

## Develop

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --all
```

`make check` runs all of the above plus a release build. `make install` rebuilds and installs the binary and wrapper.
