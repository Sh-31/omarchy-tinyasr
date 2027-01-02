#!/usr/bin/env bash
# User-space installer for TinyASR Dictation (Omarchy Plugin)
# No sudo or pkexec is required. All files are installed under $HOME.
#
# Usage:
#   ./install.sh                  # builds daemon + installs default pack (en-ru-uk) if none installed
#   ./install.sh en-ru-uk ar      # builds daemon + installs specified language packs

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="${HOME}/.local/bin"
SYSTEMD_DIR="${HOME}/.config/systemd/user"
MODELS_DIR="${TINYASR_MODELS_DIR:-${XDG_DATA_HOME:-${HOME}/.local/share}/tinyasr-dictate/models}"

info() { printf '\033[1;36m[tinyasr]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[tinyasr]\033[0m %s\n' "$*" >&2; }
err()  { printf '\033[1;31m[tinyasr]\033[0m %s\n' "$*" >&2; exit 1; }

# 1. Check required build & runtime dependencies
for cmd in cargo parec wl-copy curl gzip; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    err "Missing required command: $cmd. Please install it via your system package manager first."
  fi
done

if ! command -v hyprctl >/dev/null 2>&1; then
  warn "hyprctl not found: dictation will copy to clipboard, but auto-paste will be skipped."
fi

# 2. Build optimized native Rust daemon (zero external crates, vendored tinyasr-lib)
info "Building tinyasr-dictate daemon (native CPU SIMD optimizations)..."
RUSTFLAGS="${RUSTFLAGS:--C target-cpu=native}" cargo build \
  --release \
  --manifest-path "${SCRIPT_DIR}/daemon/Cargo.toml"

# 3. Install user-space binaries into ~/.local/bin
mkdir -p "${BIN_DIR}" "${SYSTEMD_DIR}"
install -m 0755 "${SCRIPT_DIR}/daemon/target/release/tinyasr-dictate" "${BIN_DIR}/tinyasr-dictate"
install -m 0755 "${SCRIPT_DIR}/bin/tinyasr-tray" "${BIN_DIR}/tinyasr-tray"
install -m 0755 "${SCRIPT_DIR}/bin/tinyasr-atspi" "${BIN_DIR}/tinyasr-atspi"
install -m 0755 "${SCRIPT_DIR}/bin/omarchy-dictation-tinyasr" "${BIN_DIR}/omarchy-dictation-tinyasr"
install -m 0755 "${SCRIPT_DIR}/bin/tinyasr-dictation-switch" "${BIN_DIR}/tinyasr-dictation-switch"
info "Installed binaries to ${BIN_DIR}"

# 4. Install user-space systemd units
install -m 0644 "${SCRIPT_DIR}/systemd/tinyasr-dictate.service" "${SYSTEMD_DIR}/tinyasr-dictate.service"
install -m 0644 "${SCRIPT_DIR}/systemd/tinyasr-tray.service" "${SYSTEMD_DIR}/tinyasr-tray.service"
info "Installed systemd user units to ${SYSTEMD_DIR}"

# 5. Verify existing model artifacts (or replace legacy/missing ones) with pinned SHA-256 packs
if [ "$#" -gt 0 ]; then
  info "Verifying/installing requested language packs: $*"
  "${BIN_DIR}/tinyasr-dictate" models install "$@"
else
  info "Verifying installed models against pinned SHA-256 digests (or installing default en-ru-uk pack)..."
  "${BIN_DIR}/tinyasr-dictate" models sync
fi

# 6. Enable & start systemd user services
if command -v systemctl >/dev/null 2>&1; then
  systemctl --user daemon-reload
  systemctl --user enable --now tinyasr-dictate.service
  if /usr/bin/python3 -c "import PyQt6" >/dev/null 2>&1; then
    systemctl --user enable --now tinyasr-tray.service
    info "Started tinyasr-dictate.service and tinyasr-tray.service"
  else
    warn "PyQt6 not found (/usr/bin/python3 -c 'import PyQt6'); skipping optional tinyasr-tray.service."
    warn "You can still use the bar widget or panel hotkey, or install python-pyqt6 for the tray drawer icon."
  fi
fi

# 7. Next steps (never modifies user Hyprland config automatically)
cat <<'EOF'

Installation complete!

Next steps:
  1. Ensure ~/.local/bin is in your PATH.
  2. Add more languages anytime (75 languages available):
       tinyasr-dictate models list
       tinyasr-dictate models install ar fr-de en-es-it-pt

  3. Optional: Add the bar widget or summon the floating panel:
       omarchy bar put io.github.sh-31.tinyasr --section right
       omarchy-shell shell toggle io.github.sh-31.tinyasr

  4. Optional: Add push-to-talk keybindings to ~/.config/hypr/bindings.lua (Omarchy Lua syntax):
       -- Hold F8 to dictate (release to transcribe & paste)
       o.bind_hold("F8", "TinyASR push-to-talk (start)", "~/.local/bin/tinyasr-dictate start", "TinyASR push-to-talk (stop)", "~/.local/bin/tinyasr-dictate stop")
       -- Toggle dictation / cycle language / open panel
       o.bind("SUPER + SHIFT + H", "TinyASR toggle dictation", "~/.local/bin/tinyasr-dictate toggle")
       o.bind("SUPER + ALT + H", "TinyASR cycle language", "~/.local/bin/tinyasr-dictate lang cycle")
       o.bind("SUPER + CTRL + SHIFT + H", "TinyASR control panel", { panel = "io.github.sh-31.tinyasr" })
       -- Optional: bind a mouse side button (Mouse5 = mouse:276)
       o.bind_hold("mouse:276", "TinyASR mouse push-to-talk (start)", "~/.local/bin/tinyasr-dictate start", "TinyASR mouse push-to-talk (stop)", "~/.local/bin/tinyasr-dictate stop")

  5. Optional: Check installation health or keep ALSA mics awake:
       tinyasr-dictate doctor --self-check
       tinyasr-dictate mic keep-ready on

EOF
