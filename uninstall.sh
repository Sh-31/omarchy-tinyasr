#!/usr/bin/env bash
# User-space uninstaller for TinyASR Dictation (Omarchy Plugin)
# No sudo or pkexec is required.

set -euo pipefail

BIN_DIR="${HOME}/.local/bin"
SYSTEMD_DIR="${HOME}/.config/systemd/user"
CONFIG_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/tinyasr-dictate"
DATA_DIR="${XDG_DATA_HOME:-${HOME}/.local/share}/tinyasr-dictate"

info() { printf '\033[1;36m[tinyasr]\033[0m %s\n' "$*"; }

if command -v systemctl >/dev/null 2>&1; then
  systemctl --user disable --now tinyasr-tray.service 2>/dev/null || true
  systemctl --user disable --now tinyasr-dictate.service 2>/dev/null || true
fi

rm -f \
  "${SYSTEMD_DIR}/tinyasr-tray.service" \
  "${SYSTEMD_DIR}/tinyasr-dictate.service" \
  "${BIN_DIR}/tinyasr-dictate" \
  "${BIN_DIR}/tinyasr-tray" \
  "${BIN_DIR}/tinyasr-atspi" \
  "${BIN_DIR}/omarchy-dictation-tinyasr" \
  "${BIN_DIR}/tinyasr-dictation-switch" \
  "${XDG_CONFIG_HOME:-${HOME}/.config}/wireplumber/wireplumber.conf.d/tinyasr-keep-inputs-ready.conf"

if command -v systemctl >/dev/null 2>&1; then
  systemctl --user daemon-reload 2>/dev/null || true
fi

info "Removed TinyASR binaries and systemd user units."
cat <<EOF

To also remove the Omarchy shell plugin:
  omarchy plugin remove io.github.sh-31.tinyasr

Optional cleanup (settings, history, and downloaded models are preserved by default):
  rm -rf "${CONFIG_DIR}"
  rm -rf "${DATA_DIR}"
EOF
