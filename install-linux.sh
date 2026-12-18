#!/usr/bin/env bash
# Build and install mcctl on Linux:
#   - ~/.local/bin/mcctl-rs   (fast Rust TUI binary)
#   - ~/.local/bin/mcctl      (TUI + Python CLI wrapper)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
BIN_DIR="${MCCTL_BIN_DIR:-$HOME/.local/bin}"

if [ "$(uname -s)" != "Linux" ]; then
  echo "This installer is for Linux (detected: $(uname -s))." >&2
  exit 1
fi

# Pick up a rustup/cargo installation that is not in the current PATH yet.
if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi
if ! command -v cargo >/dev/null 2>&1; then
  echo "cargo not found. Install Rust first: https://rustup.rs" >&2
  exit 1
fi

cargo build --release --manifest-path "$HERE/Cargo.toml"

mkdir -p "$BIN_DIR"
rm -f "$BIN_DIR/mcctl-rs"
install -m 0755 "$HERE/target/release/mcctl-rs" "$BIN_DIR/mcctl-rs"

PY="$HERE/../mcctl/mcctl.py"
cat > "$BIN_DIR/mcctl" <<WRAPPER
#!/usr/bin/env bash
if [ -t 1 ] && { [ \$# -eq 0 ] || [ "\$1" = "ui" ] || [ "\$1" = "tui" ]; }; then
  exec "$BIN_DIR/mcctl-rs"
fi
if [ ! -f "$PY" ]; then
  echo "Python CLI not found at $PY" >&2
  exit 1
fi
exec python3 "$PY" "\$@"
WRAPPER
chmod +x "$BIN_DIR/mcctl"

echo "Installed: $BIN_DIR/mcctl-rs"
echo "Installed: $BIN_DIR/mcctl (TUI + CLI wrapper)"
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) echo "Note: add $BIN_DIR to your PATH to run 'mcctl' directly." ;;
esac
