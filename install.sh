#!/usr/bin/env bash
# Single entry point for the Linux installer (kept for backwards compatibility).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
exec bash "$HERE/install-linux.sh" "$@"
