# Demo screenplay and capture notes

All assets were recorded from the real mcctl 1.4.0 application against a disposable local test setup: a scratch config, two test profiles (`survival`, `creative`), a small local test server and a status responder. No personal paths, credentials, public IPs or real world saves were used.

## Assets

| File | What it shows | Length |
| --- | --- | --- |
| [`assets/dashboard.png`](assets/dashboard.png) | TUI dashboard with the `survival` test profile running | still |
| [`assets/lifecycle.gif`](assets/lifecycle.gif) | `status` → `start` → `status` → `stop` | 11 s |
| [`assets/profiles-backup.gif`](assets/profiles-backup.gif) | Profile targeting and a refused restore | 16 s |
| [`assets/mcctl-demo.mp4`](assets/mcctl-demo.mp4) | Full tour: TUI, lifecycle, profiles, logs/doctor, backups | 69 s |

## Shot list

### Shot 1 - TUI overview (still)

Launch `mcctl` with the test profile running. Capture the dashboard, then visit Backups (`6`), Mods (`7`) and Doctor (`9`) before returning (`1`).

Captions: *TUI overview · Backups view · Mods view · Doctor view · Back to the dashboard.*

### Shot 2 - Server lifecycle (8-15 s)

```bash
mcctl status
mcctl start
mcctl status
mcctl stop
```

Expected: stopped status, "server ready", running status with pid/uptime/memory, then "server stopped". No cuts were needed.

Captions: *Start from a stopped server · start waits until ready · status shows the running process · stop is graceful.*

### Shot 3 - Profiles and backup safety (10-20 s)

```bash
mcctl profile list
mcctl --server creative status
mcctl profile list
mcctl backup create --label demo
mcctl backup list
mcctl backup restore <id> < /dev/null
echo $?
```

Expected: the second `profile list` still marks `survival` active; the restore prints the backup preview, refuses because stdin is not a terminal and `--yes` is missing, and `echo $?` prints `4`. Nothing is restored.

Captions: *Profiles: survival is active · --server targets creative once · active is still survival · create/list a disposable backup · restore without --yes is refused · exit code 4.*

### Shot 4 - Full demo (60-90 s)

1. Title card (4 s).
2. TUI tour (14 s): dashboard → backups → mods → doctor → dashboard.
3. Lifecycle (11 s): as in Shot 2.
4. Profiles and backups (16 s): as in Shot 3.
5. Logs and doctor (7 s): `mcctl logs -n 5`, `mcctl doctor`.
6. Safe backup workflow (13 s): create, list, restore without `--yes`, `echo $?`, restore with `--yes`.
7. Closing card (4 s): *TUI when you want it. CLI when you script it.*

All captions are on-screen text, so the video works without audio.

## Capture procedure

1. Use a disposable directory and config, for example `MCCTL_CONFIG=/tmp/.../config.json`, with two test profiles and a local test server.
2. Run each scene in a tmux session sized 100x28 (the dashboard still is 110x34):
   - `tmux new-session -d -s <scene> -x 100 -y 28 "<command>"`
   - Send keys with `tmux send-keys` so typing and output are real.
   - Capture frames at 5 fps with `tmux capture-pane -e -p -t <scene>`.
3. Render each frame with a monospace font (CaskaydiaCove Nerd Font Mono) and a caption bar.
4. Assemble GIFs and MP4 with ffmpeg:

   ```bash
   ffmpeg -framerate 5 -i frames/%04d.png \
     -vf "split[s0][s1];[s0]palettegen=max_colors=96[p];[s1][p]paletteuse=dither=bayer:bayer_scale=5" \
     -loop 0 out.gif

   ffmpeg -framerate 5 -i frames/%05d.png \
     -c:v libx264 -pix_fmt yuv420p -crf 23 -movflags +faststart out.mp4
   ```

5. Unset `NO_COLOR` for the TUI and use `TERM=xterm-256color`. The TUI uses Nerd Font icons; set `"ui_icons": "unicode"` if your terminal font lacks them.

## Verification checklist

- Commands in the README were run against `mcctl --help` and the subcommand help.
- Destructive shots use only disposable data.
- The restore shot is non-interactive (`< /dev/null`) so it demonstrates exit code 4 instead of a prompt.
- No credentials, public addresses or personal paths appear in the assets.
