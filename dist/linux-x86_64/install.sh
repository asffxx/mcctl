#!/usr/bin/env bash
# Install the prebuilt mcctl Linux release. No Rust or build tools needed.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
BIN_DIR="${MCCTL_BIN_DIR:-$HOME/.local/bin}"
SRC="$HERE/mcctl-rs"

if [ "${1:-}" = "--uninstall" ]; then
  rm -f "$BIN_DIR/mcctl" "$BIN_DIR/mcctl-rs"
  echo "Removed: $BIN_DIR/mcctl"
  echo "Removed: $BIN_DIR/mcctl-rs"
  exit 0
fi

if [ ! -x "$SRC" ]; then
  echo "mcctl-rs not found next to install.sh" >&2
  exit 1
fi

mkdir -p "$BIN_DIR"
install -m 0755 "$SRC" "$BIN_DIR/mcctl-rs"
cat > "$BIN_DIR/mcctl" <<'WRAPPER'
#!/usr/bin/env bash
exec "$(dirname -- "$0")/mcctl-rs" "$@"
WRAPPER
chmod +x "$BIN_DIR/mcctl"

echo "Installed: $BIN_DIR/mcctl-rs"
echo "Installed: $BIN_DIR/mcctl"
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) echo "Add $BIN_DIR to PATH to run 'mcctl'." ;;
esac
