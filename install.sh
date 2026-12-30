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
for cmd in cargo pw-record wl-copy curl gzip; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    err "Missing required command: $cmd. Please install it via your system package manager first."
  fi
done

if ! command -v wtype >/dev/null 2>&1 && ! command -v ydotool >/dev/null 2>&1; then
  warn "Neither wtype nor ydotool found: dictation will copy to clipboard, but auto-paste will be skipped."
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
install -m 0755 "${SCRIPT_DIR}/bin/omarchy-dictation-tinyasr" "${BIN_DIR}/omarchy-dictation-tinyasr"
install -m 0755 "${SCRIPT_DIR}/bin/tinyasr-dictation-switch" "${BIN_DIR}/tinyasr-dictation-switch"
info "Installed binaries to ${BIN_DIR}"

# 4. Install user-space systemd units
install -m 0644 "${SCRIPT_DIR}/systemd/tinyasr-dictate.service" "${SYSTEMD_DIR}/tinyasr-dictate.service"
install -m 0644 "${SCRIPT_DIR}/systemd/tinyasr-tray.service" "${SYSTEMD_DIR}/tinyasr-tray.service"
info "Installed systemd user units to ${SYSTEMD_DIR}"

# 5. Download TinyASR model data from Hugging Face (only if requested or no packs exist yet)
if [ "$#" -gt 0 ]; then
  info "Installing requested language packs: $*"
  "${BIN_DIR}/tinyasr-dictate" models install "$@"
else
  shopt -s nullglob
  existing_packs=("${MODELS_DIR}"/*.tzf)
  shopt -u nullglob
  if [ "${#existing_packs[@]}" -eq 0 ] || [ ! -f "${MODELS_DIR}/silero_vad.onnx" ]; then
    info "Downloading core VAD/LID files and default English/Russian/Ukrainian pack (en-ru-uk)..."
    "${BIN_DIR}/tinyasr-dictate" models install en-ru-uk
  else
    info "Existing model packs detected in ${MODELS_DIR}; skipping download."
  fi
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
       quickshell ipc -p /usr/share/omarchy/shell call shell toggle io.github.sh-31.tinyasr ""

  4. Optional: Add push-to-talk keybindings to ~/.config/hypr/bindings.lua:
       -- Hold F8 to dictate (release to transcribe & paste)
       bind  = ", F8, exec, ~/.local/bin/tinyasr-dictate start"
       bindr = ", F8, exec, ~/.local/bin/tinyasr-dictate stop"
       -- Cycle language / open TinyASR control panel
       bind  = "SUPER SHIFT, H, exec, ~/.local/bin/tinyasr-dictate lang cycle"
       bind  = "SUPER ALT, H, exec, quickshell ipc -p /usr/share/omarchy/shell call shell toggle io.github.sh-31.tinyasr ''"

EOF
