# TinyASR Dictation for Omarchy

![TinyASR Dictation Preview](preview.png)

**Zero-VRAM, 100% on-device CPU speech-to-text dictation for Omarchy**, powered by [Telegram's TinyASR](https://huggingface.co/TelegramMessenger/TinyASR) pure-Rust SIMD engine.

Dictate privately in **75 languages** (including English, Russian, Ukrainian, Arabic MSA + 11 dialects, Spanish, French, German, Chinese, Japanese, Korean, Hindi, Turkish, and more) with **~130 MB RAM** for the default single pack (~100 MB per additional loaded pack, with bounded glibc arenas and post-dictation memory trimming), **0 MB GPU VRAM**, fast CPU decoding (typically under 0.3s for short phrases on modern AVX2/NEON CPUs), and a native Quickshell UI that follows your Omarchy theme and language live.

---

## Features

- **Zero GPU VRAM (~130 MB RAM single pack)**: Runs entirely on CPU with native SIMD (`AVX2`/`NEON`) via a resident Rust daemon (`tinyasr-dictate`, ~100 MB per additional loaded language pack, bounded malloc arenas + post-dictation trimming), freeing gigabytes of GPU memory for games, browsers, and local LLMs.
- **Native Omarchy Recording Overlay**:
  - **Multi-color Edge Glow**: Subtle 4-edge animated perimeter glow with 6 selectable palettes (**Aurora** default, Theme, Ocean, Emerald, Violet, Amber) and completion accent — click-through and unobtrusive.
  - **Floating Waveform Pill**: Real-time 9-bar audio level meter, active language badge, recording timer, and **live streaming transcription preview** (with automatic RTL support for Arabic, Hebrew, Persian, and Urdu).
  - Switchable display mode: `Both`, `Pill`, `Edge Glow`, or `Off`.
- **Three Ways to Access Controls**:
  - **System Tray Drawer (`tinyasr-tray`)**: Native StatusNotifierItem icon that sits cleanly inside Omarchy's tray drawer (`reysu.tray`) with left-click floating panel and right-click language/settings menu.
  - **Floating Keyboard Panel (`ControlOverlay.qml`)**: Summon anywhere via hotkey or `quickshell ipc`, even without placing a widget on the bar.
  - **Optional Bar Widget (`Panel.qml`)**: Place directly on the Omarchy bar if you prefer a dedicated bar indicator.
- **Full Dictation Workflow**:
  - Push-to-talk (`start`/`stop`) and toggle (`toggle`) modes, plus instant `cancel`.
  - **Beam Search (1–8, default 4)** for high-accuracy recognition or Beam 1 for lowest latency.
  - **Automatic Language Detection (LID)** across all installed packs, or lock to any specific language/dialect.
  - **Auto-paste** into the active Wayland window (`wtype`/`ydotool`) with **safe clipboard restore** (preserves text and PNG images).
  - **Media Ducking** while recording (automatically lowers PipeWire/PulseAudio playback volume and restores it on stop).
  - **Synthesized Soft Chimes** for start, stop, and cancel (zero bundled audio files).
  - **Vocabulary Hotwords & Find-and-Replace Rules** (UTF-8 safe, e.g., `omarchy` → `Omarchy`).
  - **Searchable Dictation History** with one-click copy (preserves multi-line text) and **PipeWire Microphone Picker**.

---

## Installation

### 1. Install the Omarchy Shell Plugin

```bash
omarchy plugin add https://github.com/Sh-31/omarchy-tinyasr
```

### 2. Build the Local Rust Daemon & Download Default Language Pack

No `sudo` or `pkexec` is required. Everything compiles locally from source and installs under `~/.local/bin` and `~/.config/systemd/user`.

```bash
cd ~/.config/omarchy/plugins/io.github.sh-31.tinyasr
./install.sh
```

By default, `./install.sh` downloads the core VAD/LID files (`silero_vad.onnx`, `tinylid.bin`, `tinypar.tpar`) and the `en-ru-uk` pack (~33 MB) into `~/.local/share/tinyasr-dictate/models/`. You can also pass extra language packs right away:

```bash
./install.sh en-ru-uk ar fr-de
```

Ensure `~/.local/bin` is in your `PATH`.

---

## Usage & Shortcuts

### Push-to-Talk & Panel Hotkeys (Hyprland)

`install.sh` never edits your Hyprland config automatically. Add whichever shortcuts you like to `~/.config/hypr/bindings.lua` (then run `hyprctl reload`):

```lua
-- Push-to-talk: hold F8 to speak, release to transcribe & paste
bind  = ", F8, exec, ~/.local/bin/tinyasr-dictate start"
bindr = ", F8, exec, ~/.local/bin/tinyasr-dictate stop"

-- Cycle through installed languages
bind  = "SUPER SHIFT, H, exec, ~/.local/bin/tinyasr-dictate lang cycle"

-- Toggle the floating TinyASR control panel
bind  = "SUPER ALT, H, exec, quickshell ipc -p /usr/share/omarchy/shell call shell toggle io.github.sh-31.tinyasr ''"

-- Optional: bind a mouse side button (e.g. Mouse5 = mouse:276) for push-to-talk
bind  = ", mouse:276, exec, ~/.local/bin/tinyasr-dictate start"
bindr = ", mouse:276, exec, ~/.local/bin/tinyasr-dictate stop"
```

### Bar Widget vs. Tray Drawer

- **Tray Drawer (automatic)**: When `tinyasr-tray.service` is running, a crisp microphone icon appears inside Omarchy's tray drawer (`reysu.tray`). Left-click toggles the floating TinyASR panel; right-click lets you toggle dictation, switch languages, or open Settings/History.
- **Bar Widget (optional)**: Place TinyASR directly on your Omarchy bar with:
  ```bash
  omarchy bar put io.github.sh-31.tinyasr --section right
  ```

---

## Managing 75 Languages

Install or remove any official [TelegramMessenger/TinyASR](https://huggingface.co/TelegramMessenger/TinyASR) language pack on demand — the UI and tray menu update automatically:

```bash
# List all 37 official packs covering 75 languages
tinyasr-dictate models list

# Install packs (examples)
tinyasr-dictate models install ar              # Arabic MSA + 11 dialects (~31 MB)
tinyasr-dictate models install en-es-it-pt     # Spanish, Italian, Portuguese (~32 MB)
tinyasr-dictate models install fr-de           # French, German (~32 MB)
tinyasr-dictate models install ja ko zh        # Japanese, Korean, Chinese

# Remove a pack
tinyasr-dictate models remove fr-de
```

---

## Configuration

All settings can be changed live in the **Settings** tab of the TinyASR panel, or from the CLI:

```bash
tinyasr-dictate set indicator both          # both | pill | edgeGlow | off
tinyasr-dictate set glow_color aurora       # aurora | theme | ocean | emerald | violet | amber
tinyasr-dictate set beam 4                  # 1..8 (default: 4)
tinyasr-dictate set live_preview true       # true | false
tinyasr-dictate set sounds true             # true | false
tinyasr-dictate set duck true               # true | false
tinyasr-dictate set auto_paste true         # true | false
tinyasr-dictate set restore_clipboard true  # true | false
tinyasr-dictate set history_enabled true    # true | false

# Vocabulary & replacements
tinyasr-dictate vocab add "Omarchy"
tinyasr-dictate replace add "quickshell" "Quickshell"
```

### Bar Widget Schema Option

When placed on the Omarchy bar, the widget exposes one setting in `shell.json`:
- `showBadge` (`boolean`, default `true`): Shows the active language code pill beside the microphone icon in the bar.

### Storage Paths (XDG Compliant)

- **Settings & History**: `~/.config/tinyasr-dictate/` (`settings.json`, `history.jsonl`)
- **Models**: `~/.local/share/tinyasr-dictate/models/` (override with `TINYASR_MODELS_DIR`)
- **IPC Socket**: `$XDG_RUNTIME_DIR/tinyasr-dictate.sock`

### Switching Alongside Superwhisper (Optional)

If you also use Superwhisper on Omarchy, `tinyasr-dictation-switch` lets you toggle cleanly between both backends without deleting either's models or settings:

```bash
tinyasr-dictation-switch tinyasr        # Activate TinyASR (0 MB VRAM)
tinyasr-dictation-switch superwhisper   # Restore Superwhisper
tinyasr-dictation-switch status         # Check active backend & services
```

---

## Dependencies

- **Build-time**: `cargo` (Rust toolchain) — compiles the daemon and vendored pure-Rust `tinyasr-lib` with zero external crates.
- **Runtime (required)**:
  - `libpulse` / `pipewire-pulse` (`parec`, `paplay`, `pactl`) for microphone capture, chime playback, mic discovery, and media ducking
  - `wl-clipboard` (`wl-copy`, `wl-paste`) for clipboard copy and restore
  - `curl` and `gzip` for verified model downloads and bounded in-memory decompression
- **Runtime (optional)**:
  - `hyprctl` (`o.universal_paste` on Omarchy/Hyprland) for auto-pasting into the active Wayland window
  - `ffmpeg` if using the CLI `tinyasr-dictate transcribe <audio_file>` command
  - `python-pyqt6` for the optional `tinyasr-tray` StatusNotifierItem drawer icon
  - `libnotify` (`notify-send`) for backend switch and mic disconnect notifications

---

## Permissions & Security

- **No `sudo` or `pkexec` is required.** All binaries, user units, models, and configs live strictly inside `$HOME` (`~/.local/bin`, `~/.config/systemd/user`, `~/.config/tinyasr-dictate`, `~/.local/share/tinyasr-dictate`).
- **100% On-Device Speech Recognition**: Audio captured via `parec` is processed exclusively in-memory by the local `tinyasr-dictate` daemon and is never sent over the network.
- **Explicit, Pinned, Digest-Verified Models (Single-Read, TOCTOU-Free)**: Network access occurs solely when you run `./install.sh` or `tinyasr-dictate models install|sync`, downloading gzipped model data files over HTTPS from an immutable commit (`0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239`) of `TelegramMessenger/TinyASR` into `~/.local/share/tinyasr-dictate/models/`. Every artifact is stored as its pinned `.gz` file, opened once (rejecting symlinks), verified against its exact byte size and SHA-256 digest in memory, and decompressed directly from those same verified in-memory bytes via `gzip -dc` stdin with a hard 96 MiB output cap (64 MiB download cap). Legacy unverified unpacked files and tampered artifacts are refused at load time and replaced during setup. No remote scripts or binaries are executed.
- **Private Local IPC, Storage & Clipboard**: The daemon listens on a `0600` user-private Unix domain socket (`$XDG_RUNTIME_DIR/tinyasr-dictate.sock`), stores settings/history with `0700`/`0600` permissions, and handles clipboard copies inside the daemon via `copy-last` / `history copy <index>` (piped directly to `wl-copy`'s stdin) — private transcript text is never placed in command-line arguments (`/proc/<pid>/cmdline`).
- **Safe QML UI**: All dynamic text elements in the plugin use `Text.PlainText` to prevent QML rich-text/markup injection.
- **No Unsolicited Config Edits**: Installation never modifies `~/.config/hypr/bindings.lua` or other desktop configuration files.

---

## Uninstallation

```bash
~/.config/omarchy/plugins/io.github.sh-31.tinyasr/uninstall.sh
omarchy plugin remove io.github.sh-31.tinyasr
```

To also remove saved settings, history, and downloaded models:

```bash
rm -rf ~/.config/tinyasr-dictate ~/.local/share/tinyasr-dictate
```

---

## Known Limitations

- **Auto-paste**: Uses Omarchy's `hyprctl dispatch o.universal_paste`; on non-Hyprland compositors or windows that block synthetic paste, press `Ctrl+V` / `Ctrl+Shift+V` manually (the transcribed text is always placed on the clipboard first).
- **Tray Drawer Icon**: Omarchy's tray drawer (`reysu.tray`) displays D-Bus `StatusNotifierItem` icons rather than arbitrary bar widgets, which is why `tinyasr-tray` runs as a lightweight companion user service alongside the QML plugin.
- **CPU Performance**: Designed for modern x86_64 (`AVX2`) and ARM64 (`NEON`) CPUs; older CPUs without SIMD acceleration will transcribe more slowly (switch to `Beam 1` in Settings for faster decoding).

---

## License & Attribution

Licensed under the [Apache License 2.0](LICENSE).

- Speech recognition engine vendored from [`dkaraush/tinyasr`](https://github.com/dkaraush/tinyasr) (Apache-2.0) and trained models from [`TelegramMessenger/TinyASR`](https://huggingface.co/TelegramMessenger/TinyASR) (Apache-2.0).
- Voice Activity Detection uses [`Silero VAD`](https://github.com/snakers4/silero-vad) (MIT).
