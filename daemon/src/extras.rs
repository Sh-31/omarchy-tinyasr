//! Superwhisper-inspired Linux desktop helpers for TinyASR Dictation.
//!
//! Pure-stdlib implementation covering:
//! - MPRIS media pause/resume via `busctl --user`
//! - Hyprland active window detection & per-app paste shortcut routing
//! - Bounded AT-SPI client calls (`tinyasr-atspi` over stdin JSON, never argv)
//! - Cursor-aware smart spacing & mid-sentence lowercasing
//! - Post-paste edit diffing for automatic vocabulary / replacement learning
//! - Synthesized chime styles (`simple` | `classic` | `mechanical` | `off`) & volume
//! - Persistent usage statistics & daily streak (surviving `history clear`)
//! - Private 16 kHz mono WAV store for failed dictation retries
//! - Local vocabulary suggestion scanner
//! - Optional WirePlumber `keep-ready` ALSA microphone drop-in management
//! - CLI `doctor [--self-check]` diagnostics

use std::collections::HashSet;
use std::env;
use std::f32::consts::PI;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{
    MAX_RECORDING_SAMPLES, config_dir, data_dir, default_models_dir, ensure_private_dir,
    extract_json_string_field, json_escape, run_command_stdout_bounded,
    socket_path, write_private_file_atomic,
};

// ---------- MPRIS Media Pause / Resume ----------

pub struct MprisController;

impl MprisController {
    pub fn is_valid_mpris_bus(name: &str) -> bool {
        if !name.starts_with("org.mpris.MediaPlayer2.") || name.len() > 160 {
            return false;
        }
        name.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }

    fn busctl_get_prop(service: &str, prop: &str) -> Option<String> {
        let out = Command::new("busctl")
            .env("LC_ALL", "C")
            .args([
                "--user",
                "--timeout=1s",
                "get-property",
                service,
                "/org/mpris/MediaPlayer2",
                "org.mpris.MediaPlayer2.Player",
                prop,
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn busctl_call(service: &str, method: &str) -> bool {
        Command::new("busctl")
            .env("LC_ALL", "C")
            .args([
                "--user",
                "--timeout=1s",
                "call",
                service,
                "/org/mpris/MediaPlayer2",
                "org.mpris.MediaPlayer2.Player",
                method,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    pub fn pause_playing() -> Vec<String> {
        let Ok(out) = Command::new("busctl")
            .env("LC_ALL", "C")
            .args(["--user", "--timeout=1s", "list", "--no-legend", "--no-pager"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let mut paused = Vec::new();
        let mut seen = HashSet::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Some(name) = line.split_whitespace().next() else {
                continue;
            };
            if !Self::is_valid_mpris_bus(name) || !seen.insert(name.to_string()) {
                continue;
            }
            let status = Self::busctl_get_prop(name, "PlaybackStatus");
            let can_pause = Self::busctl_get_prop(name, "CanPause");
            if status.as_deref() == Some("s \"Playing\"") && can_pause.as_deref() == Some("b true")
                && Self::busctl_call(name, "Pause")
            {
                paused.push(name.to_string());
            }
        }
        paused
    }

    pub fn resume_paused(players: Vec<String>) {
        for name in players {
            if !Self::is_valid_mpris_bus(&name) {
                continue;
            }
            if Self::busctl_get_prop(&name, "PlaybackStatus").as_deref() == Some("s \"Paused\"") {
                let _ = Self::busctl_call(&name, "Play");
            }
        }
    }
}

// ---------- Active Window & Per-App Paste Shortcuts ----------

/// Returns true for password managers and authentication prompts where AT-SPI inspection
/// and automatic vocabulary learning must always be skipped.
pub fn is_sensitive_window_class(class: &str) -> bool {
    let lc = class.trim().to_ascii_lowercase();
    if lc.is_empty() {
        return false;
    }
    if matches!(lc.as_str(), "pass" | "gopass" | "passmenu") {
        return true;
    }
    [
        "keepass",
        "bitwarden",
        "1password",
        "lastpass",
        "dashlane",
        "protonpass",
        "enpass",
        "seahorse",
        "pinentry",
        "askpass",
        "gcr-prompter",
        "polkit",
        "gnome-keyring",
        "gpg",
        "vault",
        "authenticator",
        "kwallet",
    ]
    .iter()
    .any(|pat| lc.contains(pat))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveWindow {
    pub address: String,
    pub class: String,
    pub pid: u32,
}

fn extract_json_u64_field(json: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let end = rest
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if end == 0 {
        return None;
    }
    rest[..end].parse().ok()
}

fn extract_json_str_loose(json: &str, key: &str) -> Option<String> {
    // Handles both compact `"key":"val"` and pretty-printed `"key": "val"`.
    if let Some(s) = extract_json_string_field(json, key) {
        return Some(s);
    }
    let needle = format!("\"{key}\"");
    let mut pos = 0;
    while let Some(found) = json[pos..].find(&needle) {
        let idx = pos + found + needle.len();
        let after = json[idx..].trim_start();
        if let Some(rest) = after.strip_prefix(':') {
            let val = rest.trim_start();
            if val.starts_with('"') {
                let synthetic = format!("\"{key}\":{val}");
                return extract_json_string_field(&synthetic, key);
            }
        }
        pos = idx;
    }
    None
}

pub fn parse_active_window_json(json: &str) -> Option<ActiveWindow> {
    let address = extract_json_str_loose(json, "address").unwrap_or_default();
    let class = extract_json_str_loose(json, "class").unwrap_or_default();
    let pid = extract_json_u64_field(json, "pid")? as u32;
    if pid == 0 || address.is_empty() {
        return None;
    }
    Some(ActiveWindow {
        address,
        class,
        pid,
    })
}

pub fn query_active_window() -> Option<ActiveWindow> {
    let mut cmd = Command::new("hyprctl");
    cmd.args(["-j", "activewindow"]);
    let bytes = run_command_stdout_bounded(cmd, 64 * 1024)?;
    parse_active_window_json(&String::from_utf8_lossy(&bytes))
}

pub fn paste_args_for_class(class: &str) -> &'static [&'static str] {
    match class.trim().to_ascii_lowercase().as_str() {
        "emacs" | "gvim" | "neovide" | "xterm" | "urxvt" | "st-256color" => {
            &["dispatch", "sendshortcut", "SHIFT, Insert, activewindow"]
        }
        _ => &["dispatch", "o.universal_paste"],
    }
}

// ---------- AT-SPI Helper Client ----------

fn find_atspi_helper() -> Option<PathBuf> {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("tinyasr-atspi");
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let cand = dir.join("tinyasr-atspi");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn run_atspi_helper(mode: &str, payload: &str, timeout: Duration) -> Option<String> {
    let helper = find_atspi_helper()?;
    let mut child = Command::new(helper)
        .arg(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.as_bytes());
        let _ = stdin.flush();
    }
    // Drain stdout concurrently on a bounded reader thread so large payloads cannot block the
    // child on a full pipe buffer before try_wait() observes exit.
    let stdout_handle = child.stdout.take().map(|stdout| {
        thread::spawn(move || {
            let mut out = Vec::new();
            let _ = stdout.take(512 * 1024).read_to_end(&mut out);
            out
        })
    });
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                thread::sleep(Duration::from_millis(12));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let out = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if !ok {
        return None;
    }
    String::from_utf8(out).ok()
}

fn extract_json_bool_field(json: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\":");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn extract_json_first_char(json: &str, key: &str) -> Option<char> {
    let s = extract_json_str_loose(json, key)?;
    s.chars().next()
}

#[derive(Clone, Debug, Default)]
pub struct CursorContext {
    pub before: Option<char>,
    pub after: Option<char>,
    pub last_non_ws: Option<char>,
    pub has_newline: bool,
    pub chars: Option<usize>,
    pub private: bool,
}

pub fn atspi_cursor(pid: u32) -> Option<CursorContext> {
    let payload = format!("{{\"pid\":{pid}}}\n");
    let raw = run_atspi_helper("cursor", &payload, Duration::from_millis(380))?;
    if extract_json_bool_field(&raw, "private") == Some(true) {
        return Some(CursorContext {
            private: true,
            ..Default::default()
        });
    }
    if extract_json_bool_field(&raw, "ok") != Some(true) {
        return None;
    }
    Some(CursorContext {
        before: extract_json_first_char(&raw, "before"),
        after: extract_json_first_char(&raw, "after"),
        last_non_ws: extract_json_first_char(&raw, "last_non_ws"),
        has_newline: extract_json_bool_field(&raw, "has_newline").unwrap_or(false),
        chars: extract_json_u64_field(&raw, "chars").map(|v| v as usize),
        private: false,
    })
}

pub fn apply_cursor_context(text: &str, ctx: &CursorContext, hotwords: &[String]) -> String {
    if ctx.private || text.is_empty() {
        return text.to_string();
    }
    let mut out = text.to_string();

    // Mid-sentence lowercasing: only when the preceding non-whitespace character continues a
    // sentence (not ., !, ?, :, or newline), and preserve acronyms, "I", contractions, and hotwords.
    let mid_sentence = !ctx.has_newline
        && matches!(
            ctx.last_non_ws,
            Some(c) if !matches!(c, '.' | '!' | '?' | ':' | '\n' | '\r')
        );
    if mid_sentence {
        let first_word_end = out
            .find(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ';' | ':' | ')' | ']'))
            .unwrap_or(out.len());
        let first_word = &out[..first_word_end];
        let mut chars = first_word.chars();
        if let (Some(c0), Some(c1)) = (chars.next(), chars.next()) {
            let is_contraction_i = matches!(
                first_word,
                "I'm" | "I've" | "I'd" | "I'll" | "I’m" | "I’ve" | "I’d" | "I’ll"
            );
            let is_hotword = hotwords
                .iter()
                .any(|h| h.eq_ignore_ascii_case(first_word));
            if c0.is_ascii_uppercase()
                && c1.is_ascii_lowercase()
                && !is_contraction_i
                && !is_hotword
            {
                let mut lowered = String::with_capacity(out.len());
                lowered.push(c0.to_ascii_lowercase());
                lowered.push_str(&out[c0.len_utf8()..]);
                out = lowered;
            }
        }
    }

    // Leading space when inserting directly after word/punctuation characters.
    let need_leading = matches!(
        ctx.before,
        Some(b) if !b.is_whitespace() && !matches!(b, '(' | '[' | '{' | '"' | '\'' | '/' | '-' | '\n' | '\r')
    ) && !out.starts_with(|c: char| {
        c.is_whitespace() || matches!(c, '.' | ',' | '!' | '?' | ':' | ';' | ')' | ']' | '}')
    });
    if need_leading {
        out.insert(0, ' ');
    }

    // Trailing space when inserting directly before alphanumeric text.
    let need_trailing = matches!(ctx.after, Some(a) if a.is_alphanumeric())
        && !out.ends_with(char::is_whitespace);
    if need_trailing {
        out.push(' ');
    }

    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteCheck {
    Landed,
    Missing,
    NotText,
    Unknown,
}

pub fn atspi_confirm_paste(
    pid: u32,
    pasted: &str,
    chars_before: Option<usize>,
) -> PasteCheck {
    let cb = match chars_before {
        Some(n) => n.to_string(),
        None => "null".to_string(),
    };
    let payload = format!(
        "{{\"pid\":{pid},\"pasted\":\"{}\",\"chars_before\":{cb}}}\n",
        json_escape(pasted)
    );
    let Some(raw) = run_atspi_helper("confirm", &payload, Duration::from_millis(450)) else {
        return PasteCheck::Unknown;
    };
    match extract_json_str_loose(&raw, "status").as_deref() {
        Some("landed") => PasteCheck::Landed,
        Some("missing") => PasteCheck::Missing,
        Some("not_text") => PasteCheck::NotText,
        _ => PasteCheck::Unknown,
    }
}

pub fn atspi_watch_edits(
    win: &ActiveWindow,
    pasted: &str,
    timeout_s: u32,
) -> Option<(String, String)> {
    let t = timeout_s.clamp(1, 15);
    let payload = format!(
        "{{\"pid\":{},\"address\":\"{}\",\"pasted\":\"{}\",\"timeout_s\":{t}}}\n",
        win.pid,
        json_escape(&win.address),
        json_escape(pasted)
    );
    let raw = run_atspi_helper(
        "watch-edits",
        &payload,
        Duration::from_secs(t as u64 + 3),
    )?;
    if extract_json_bool_field(&raw, "edited") != Some(true) {
        return None;
    }
    let before = extract_json_str_loose(&raw, "before_text")?;
    let after = extract_json_str_loose(&raw, "after_text")?;
    Some((before, after))
}

// ---------- Post-Paste Correction Diffing (Auto-Learn Vocab) ----------

fn clean_word_token(raw: &str) -> &str {
    raw.trim_matches(|c: char| {
        matches!(
            c,
            '.' | ',' | '!' | '?' | ';' | ':' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | '“' | '”' | '‘' | '’' | '،' | '؛' | '؟'
        )
    })
}

fn tokenize_words(s: &str) -> Vec<&str> {
    s.split_whitespace()
        .map(clean_word_token)
        .filter(|w| !w.is_empty())
        .collect()
}

fn levenshtein_chars(a: &str, b: &str) -> usize {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if ac.is_empty() {
        return bc.len();
    }
    if bc.is_empty() {
        return ac.len();
    }
    let mut prev: Vec<usize> = (0..=bc.len()).collect();
    let mut curr = vec![0usize; bc.len() + 1];
    for (i, &ca) in ac.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in bc.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[bc.len()]
}

fn contains_token_seq(hay: &[&str], needle: &[&str]) -> bool {
    if needle.is_empty() || needle.len() > hay.len() {
        return false;
    }
    hay.windows(needle.len())
        .any(|w| w.iter().zip(needle).all(|(a, b)| a.to_lowercase() == b.to_lowercase()))
}

fn is_learnable_pair(from: &str, to: &str) -> bool {
    let fc = from.chars().count();
    let tc = to.chars().count();
    if !(2..=48).contains(&fc) || !(2..=28).contains(&tc) {
        return false;
    }
    if from.eq_ignore_ascii_case(to) || from == to {
        return false;
    }
    if to.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return false;
    }
    if to.chars().any(|c| matches!(c, '@' | '/' | '\\' | ':' | '=' | '?' | '&' | '#' | '$' | '%' | '*')) {
        return false;
    }
    if to.chars().filter(|c| c.is_ascii_digit()).count() >= 2 {
        return false;
    }
    let from_lc = from.to_ascii_lowercase();
    const BLOCKED_FROM: &[&str] = &[
        "the", "and", "for", "with", "this", "that", "from", "your", "in", "on", "at", "to",
        "of", "is", "it", "be", "as", "or", "by", "an", "my", "me", "we", "he", "she", "key",
        "code", "pass", "token", "secret", "pin",
    ];
    if BLOCKED_FROM.contains(&from_lc.as_str()) {
        return false;
    }
    let norm_from: String = from
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
        .collect();
    let norm_to: String = to
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
        .collect();
    let max_len = norm_from.chars().count().max(norm_to.chars().count());
    if max_len == 0 {
        return false;
    }
    levenshtein_chars(&norm_from, &norm_to) <= (max_len * 3) / 5
}

/// Extract small, high-confidence word corrections made right after dictation paste.
pub fn extract_corrections(
    pasted: &str,
    before_text: &str,
    after_text: &str,
) -> Vec<(String, String)> {
    let before_toks = tokenize_words(before_text);
    let after_toks = tokenize_words(after_text);
    if before_toks.is_empty() || after_toks.is_empty() || before_toks == after_toks {
        return Vec::new();
    }

    // Trim shared prefix and suffix across the full field so only the edited span remains.
    let mut prefix = 0usize;
    let min_len = before_toks.len().min(after_toks.len());
    while prefix < min_len && before_toks[prefix] == after_toks[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (min_len - prefix)
        && before_toks[before_toks.len() - 1 - suffix]
            == after_toks[after_toks.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let b_mid = &before_toks[prefix..before_toks.len() - suffix];
    let a_mid = &after_toks[prefix..after_toks.len() - suffix];

    // Ignore deletions, pure insertions, or large rewrites.
    if b_mid.is_empty() || a_mid.is_empty() || b_mid.len() > 3 || a_mid.len() > 3 {
        return Vec::new();
    }

    let pasted_toks = tokenize_words(pasted);
    let mut out = Vec::new();

    if b_mid.len() == a_mid.len() {
        for (f, t) in b_mid.iter().zip(a_mid.iter()) {
            if is_learnable_pair(f, t)
                && (before_text == pasted || contains_token_seq(&pasted_toks, &[*f]))
            {
                out.push(((*f).to_string(), (*t).to_string()));
            }
        }
    } else if a_mid.len() == 1 && b_mid.len() <= 3 {
        // e.g. "tiny asr" -> "TinyASR" or "super whisper" -> "Superwhisper"
        let from_joined = b_mid.join(" ");
        let to = a_mid[0];
        if is_learnable_pair(&from_joined, to)
            && (before_text == pasted || contains_token_seq(&pasted_toks, b_mid))
        {
            out.push((from_joined, to.to_string()));
        }
    }

    out
}

// ---------- Synthesized Chime Styles & Volume ----------

pub fn synth_chime_styled(style: &str, volume: u8, role: &str) -> Vec<f32> {
    if style == "off" || volume == 0 {
        return Vec::new();
    }
    let scale = (volume.min(100) as f32) / 100.0;
    let sr = 16000.0f32;
    let mut out = Vec::new();

    match style {
        "classic" => {
            let notes: &[(f32, f32, f32)] = match role {
                "start" => &[(440.0, 0.055, 0.20), (659.25, 0.085, 0.22)],
                "stop" => &[(587.33, 0.055, 0.19), (440.0, 0.090, 0.18)],
                _ => &[(349.23, 0.050, 0.18), (261.63, 0.075, 0.16)],
            };
            for &(freq, dur_s, gain) in notes {
                let len = (sr * dur_s) as usize;
                for i in 0..len {
                    let t = i as f32 / sr;
                    let attack = (t / 0.004).min(1.0);
                    let decay = (-t * 18.0 / dur_s.max(0.05)).exp();
                    let s = (2.0 * PI * freq * t).sin() * 0.65
                        + (2.0 * PI * freq * 2.0 * t).sin() * 0.23
                        + (2.0 * PI * freq * 3.0 * t).sin() * 0.12;
                    out.push(s * attack * decay * gain * scale);
                }
            }
        }
        "mechanical" => {
            let (f0, f1, dur_s) = match role {
                "start" => (1800.0f32, 620.0f32, 0.022f32),
                "stop" => (1200.0, 420.0, 0.026),
                _ => (900.0, 280.0, 0.028),
            };
            let len = (sr * dur_s) as usize;
            for i in 0..len {
                let t = i as f32 / sr;
                let env = (-t * 190.0).exp();
                let click = (2.0 * PI * f0 * t).sin() * 0.55 + (2.0 * PI * f1 * t).sin() * 0.45;
                out.push(click * env * 0.28 * scale);
            }
            if role == "start" {
                // Subtle tactile second snap 26 ms later.
                let gap = (sr * 0.026) as usize;
                out.resize(out.len() + gap, 0.0);
                let len2 = (sr * 0.018) as usize;
                for i in 0..len2 {
                    let t = i as f32 / sr;
                    let env = (-t * 220.0).exp();
                    let s = (2.0 * PI * 2100.0 * t).sin() * 0.5 + (2.0 * PI * 850.0 * t).sin() * 0.5;
                    out.push(s * env * 0.22 * scale);
                }
            }
        }
        _ => {
            // "simple" (default): clean 2-tone soft chime.
            let notes: &[(f32, f32, f32)] = match role {
                "start" => &[(523.25, 0.045, 0.22), (783.99, 0.070, 0.24)],
                "stop" => &[(698.46, 0.045, 0.20), (523.25, 0.080, 0.20)],
                _ => &[(330.0, 0.048, 0.20), (246.94, 0.062, 0.18)],
            };
            for &(freq, dur_s, gain) in notes {
                let len = (sr * dur_s) as usize;
                for i in 0..len {
                    let t = i as f32 / sr;
                    let attack = (t / 0.008).min(1.0);
                    let decay = ((dur_s - t) / (dur_s * 0.75)).clamp(0.0, 1.0).powf(1.6);
                    let s = (2.0 * PI * freq * t).sin() * 0.8
                        + (2.0 * PI * freq * 2.0 * t).sin() * 0.2;
                    out.push(s * attack * decay * gain * scale);
                }
            }
        }
    }
    out
}

// ---------- Usage Stats (survives `history clear`) ----------

pub fn epoch_days_to_ymd(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil_from_days algorithm (UTC, pure integer math).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

pub fn today_ymd_utc() -> (i64, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let (y, m, d) = epoch_days_to_ymd(days);
    (days, format!("{y:04}-{m:02}-{d:02}"))
}

#[derive(Clone, Debug, Default)]
pub struct UsageStats {
    pub total_dictations: u64,
    pub total_words: u64,
    pub total_audio_sec: f64,
    pub today_date: String,
    pub today_dictations: u64,
    pub today_words: u64,
    pub streak_days: u64,
    pub last_active_day: i64,
}

impl UsageStats {
    fn path() -> PathBuf {
        data_dir().join("stats.txt")
    }

    pub fn load() -> Self {
        let mut s = Self::default();
        if let Ok(text) = fs::read_to_string(Self::path()) {
            for line in text.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    let v = v.trim();
                    match k.trim() {
                        "total_dictations" => s.total_dictations = v.parse().unwrap_or(0),
                        "total_words" => s.total_words = v.parse().unwrap_or(0),
                        "total_audio_sec" => s.total_audio_sec = v.parse().unwrap_or(0.0),
                        "today_date" => s.today_date = v.to_string(),
                        "today_dictations" => s.today_dictations = v.parse().unwrap_or(0),
                        "today_words" => s.today_words = v.parse().unwrap_or(0),
                        "streak_days" => s.streak_days = v.parse().unwrap_or(0),
                        "last_active_day" => s.last_active_day = v.parse().unwrap_or(0),
                        _ => {}
                    }
                }
            }
        }
        s
    }

    pub fn save(&self) {
        let body = format!(
            "total_dictations={}\ntotal_words={}\ntotal_audio_sec={:.2}\ntoday_date={}\ntoday_dictations={}\ntoday_words={}\nstreak_days={}\nlast_active_day={}\n",
            self.total_dictations,
            self.total_words,
            self.total_audio_sec,
            self.today_date,
            self.today_dictations,
            self.today_words,
            self.streak_days,
            self.last_active_day
        );
        let _ = write_private_file_atomic(&Self::path(), body.as_bytes());
    }

    pub fn record_on_day(&mut self, day_num: i64, date_str: &str, dur_s: f32, text: &str) {
        let words = text.split_whitespace().count() as u64;
        self.total_dictations += 1;
        self.total_words += words;
        self.total_audio_sec += dur_s.max(0.0) as f64;

        if self.today_date != date_str {
            self.today_date = date_str.to_string();
            self.today_dictations = 0;
            self.today_words = 0;
        }
        self.today_dictations += 1;
        self.today_words += words;

        if self.last_active_day == 0 {
            self.streak_days = 1;
        } else if day_num == self.last_active_day {
            if self.streak_days == 0 {
                self.streak_days = 1;
            }
        } else if day_num == self.last_active_day + 1 {
            self.streak_days += 1;
        } else if day_num > self.last_active_day + 1 {
            self.streak_days = 1;
        }
        if day_num > self.last_active_day {
            self.last_active_day = day_num;
        }
    }

    pub fn record(&mut self, dur_s: f32, text: &str) {
        let (day_num, date_str) = today_ymd_utc();
        self.record_on_day(day_num, &date_str, dur_s, text);
        self.save();
    }

    pub fn to_json(&self) -> String {
        let (day_num, today_str) = today_ymd_utc();
        let (t_dict, t_words) = if self.today_date == today_str {
            (self.today_dictations, self.today_words)
        } else {
            (0, 0)
        };
        let streak = if self.last_active_day == day_num || self.last_active_day + 1 == day_num {
            self.streak_days
        } else {
            0
        };
        format!(
            "{{\"total_dictations\":{},\"total_words\":{},\"total_audio_sec\":{:.1},\"today_dictations\":{},\"today_words\":{},\"streak_days\":{}}}",
            self.total_dictations,
            self.total_words,
            self.total_audio_sec,
            t_dict,
            t_words,
            streak
        )
    }

    pub fn live_today_and_streak(&self) -> (u64, u64) {
        let (day_num, today_str) = today_ymd_utc();
        let t_words = if self.today_date == today_str {
            self.today_words
        } else {
            0
        };
        let streak = if self.last_active_day == day_num || self.last_active_day + 1 == day_num {
            self.streak_days
        } else {
            0
        };
        (t_words, streak)
    }
}

// ---------- Failed Dictation Audio Store (16 kHz mono WAV) ----------

pub fn failed_audio_dir() -> PathBuf {
    data_dir().join("failed")
}

pub fn is_valid_failed_audio_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".wav") else {
        return false;
    };
    !stem.is_empty() && stem.len() <= 24 && stem.bytes().all(|b| b.is_ascii_digit())
}

pub fn encode_wav_16k_mono(samples: &[f32]) -> Vec<u8> {
    let n = samples.len().min(MAX_RECORDING_SAMPLES);
    let data_bytes = (n * 2) as u32;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVEfmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&16000u32.to_le_bytes());
    buf.extend_from_slice(&32000u32.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in &samples[..n] {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        buf.extend_from_slice(&v.to_le_bytes());
    }
    buf
}

pub fn decode_wav_16k_mono_bytes(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("invalid WAV header".to_string());
    }
    let channels = u16::from_le_bytes([bytes[22], bytes[23]]);
    let rate = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
    let bits = u16::from_le_bytes([bytes[34], bytes[35]]);
    if channels != 1 || rate != 16000 || bits != 16 {
        return Err("expected 16kHz mono 16-bit PCM WAV".to_string());
    }
    let data = &bytes[44..];
    let sample_count = (data.len() / 2).min(MAX_RECORDING_SAMPLES);
    let mut pcm = Vec::with_capacity(sample_count);
    for c in data[..sample_count * 2].chunks_exact(2) {
        let s = i16::from_le_bytes([c[0], c[1]]);
        pcm.push(s as f32 / 32768.0);
    }
    Ok(pcm)
}

/// Write an already-encoded WAV buffer to `dir`, aborting if history is disabled or
/// `gen_counter` no longer matches `expected_gen`. Caller holds `HISTORY_IO_LOCK` when
/// racing with `history_enabled=false` clears so an ABA toggle cannot resurrect audio.
pub fn write_failed_wav_bytes_checked(
    dir: &Path,
    history_enabled: bool,
    gen_counter: &AtomicU64,
    expected_gen: u64,
    ts: u64,
    wav_bytes: &[u8],
) -> Option<String> {
    if !history_enabled || gen_counter.load(Ordering::SeqCst) != expected_gen {
        return None;
    }
    ensure_private_dir(dir).ok()?;
    let fname = format!("{ts}.wav");
    if !is_valid_failed_audio_name(&fname) {
        return None;
    }
    if gen_counter.load(Ordering::SeqCst) != expected_gen {
        return None;
    }
    let path = dir.join(&fname);
    write_private_file_atomic(&path, wav_bytes).ok()?;

    // Keep at most 10 newest failed recordings.
    let mut wavs: Vec<String> = fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_valid_failed_audio_name(n))
        .collect();
    wavs.sort();
    while wavs.len() > 10 {
        let oldest = wavs.remove(0);
        let _ = fs::remove_file(dir.join(oldest));
    }
    Some(fname)
}

#[cfg(test)]
pub fn save_failed_wav(
    dir: &Path,
    history_enabled: bool,
    ts: u64,
    pcm: &[f32],
) -> Option<String> {
    if !history_enabled {
        return None;
    }
    let hist_gen = AtomicU64::new(0);
    let bytes = encode_wav_16k_mono(pcm);
    write_failed_wav_bytes_checked(dir, history_enabled, &hist_gen, 0, ts, &bytes)
}

pub fn clear_failed_audio_dir(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

pub fn read_wav_16k_mono(path: &Path) -> Result<Vec<f32>, String> {
    // Single open with O_NOFOLLOW + metadata on the open fd + bounded read eliminates TOCTOU.
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(crate::LINUX_O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("cannot open {} (symlinks refused): {e}", path.display()))?;
    let meta = f
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("refusing non-regular file {}", path.display()));
    }
    let max_bytes = (MAX_RECORDING_SAMPLES * 2 + 44) as u64;
    if meta.len() > max_bytes {
        return Err("failed audio file exceeds maximum size".to_string());
    }
    let mut bytes = Vec::with_capacity(meta.len().min(max_bytes) as usize);
    f.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err("failed audio file exceeds maximum size".to_string());
    }
    decode_wav_16k_mono_bytes(&bytes)
}

// ---------- Local Vocabulary Suggestions ----------

fn looks_like_technical_term(tok: &str) -> bool {
    let len = tok.chars().count();
    if !(3..=36).contains(&len) {
        return false;
    }
    if !tok.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
        return false;
    }
    let has_upper = tok.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = tok.bytes().any(|b| b.is_ascii_lowercase());
    let has_sep = tok.bytes().any(|b| matches!(b, b'-' | b'_' | b'.'));
    let has_digit = tok.bytes().any(|b| b.is_ascii_digit());
    let inner_upper = tok.bytes().skip(1).any(|b| b.is_ascii_uppercase());
    (has_upper && has_lower && inner_upper)
        || (has_upper && !has_lower && len <= 8)
        || (has_sep && len >= 4)
        || (has_digit && has_lower)
}

pub fn suggest_vocab_terms(existing: &[String], history_snapshot: Option<&str>) -> Vec<String> {
    let existing_lc: HashSet<String> = existing.iter().map(|s| s.to_ascii_lowercase()).collect();
    let stopwords: HashSet<&'static str> = [
        "the", "and", "for", "with", "this", "that", "from", "your", "file", "open", "new",
        "app", "settings", "system", "editor", "browser", "terminal", "client", "viewer", "linux",
        "desktop", "manager", "player", "office", "home", "http", "https", "true", "false", "null",
        "all", "but", "not", "you", "can", "are", "was", "has", "had", "one", "two", "use",
    ]
    .into_iter()
    .collect();

    let mut found: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut add = |raw: &str| {
        let t = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
        let lc = t.to_ascii_lowercase();
        if t.len() < 3 || t.len() > 36 || existing_lc.contains(&lc) || stopwords.contains(lc.as_str()) {
            return;
        }
        if t.bytes().all(|b| b.is_ascii_digit()) {
            return;
        }
        if seen.insert(lc) {
            found.push(t.to_string());
        }
    };

    // 1. Desktop app names (up to 200 files).
    let mut app_dirs = vec![PathBuf::from("/usr/share/applications")];
    if let Ok(home) = env::var("HOME") {
        app_dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    let mut scanned = 0usize;
    for dir in app_dirs {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            if scanned >= 200 {
                break;
            }
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("desktop") {
                continue;
            }
            scanned += 1;
            let content = OpenOptions::new()
                .read(true)
                .custom_flags(crate::LINUX_O_NOFOLLOW | crate::LINUX_O_NONBLOCK)
                .open(&p)
                .ok()
                .and_then(|f| {
                    if !f.metadata().ok()?.file_type().is_file() {
                        return None;
                    }
                    let mut buf = Vec::new();
                    f.take(64 * 1024).read_to_end(&mut buf).ok()?;
                    String::from_utf8(buf).ok()
                });
            if let Some(content) = content {
                for line in content.lines() {
                    if let Some(name) = line.strip_prefix("Name=") {
                        let name = name.trim();
                        if !name.contains(' ') && name.len() >= 3 && name.len() <= 24 {
                            add(name);
                        }
                        break;
                    }
                }
            }
        }
    }

    // 2. Local git project folder names.
    if let Ok(home) = env::var("HOME") {
        let home_p = PathBuf::from(home);
        for base in [
            home_p.clone(),
            home_p.join("orca/projects"),
            home_p.join("Projects"),
            home_p.join("Work"),
        ] {
            let Ok(rd) = fs::read_dir(&base) else { continue };
            for entry in rd.flatten().take(60) {
                let p = entry.path();
                if p.is_dir() && p.join(".git").exists() {
                    if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                        if !name.starts_with('.') {
                            add(name);
                        }
                    }
                }
            }
        }
    }

    // 3. Rare / technical terms from recent history snapshot (caller gates on history_enabled + HISTORY_GEN).
    if let Some(hist) = history_snapshot {
        for line in hist.lines().rev().take(60) {
            if let Some(txt) = extract_json_string_field(line, "text") {
                for tok in txt.split_whitespace() {
                    let clean = clean_word_token(tok);
                    if looks_like_technical_term(clean) {
                        add(clean);
                    }
                }
            }
        }
    }

    found.sort_by_key(|s| s.to_ascii_lowercase());
    found.truncate(30);
    found
}

/// Merge rare/technical terms from an already-validated `history.jsonl` snapshot into `base`.
pub fn merge_history_vocab_suggestions(
    mut found: Vec<String>,
    existing: &[String],
    hist: &str,
) -> Vec<String> {
    let existing_lc: HashSet<String> = existing.iter().map(|s| s.to_ascii_lowercase()).collect();
    let stopwords: HashSet<&'static str> = [
        "the", "and", "for", "with", "this", "that", "from", "your", "file", "open", "new",
        "app", "settings", "system", "editor", "browser", "terminal", "client", "viewer", "linux",
        "desktop", "manager", "player", "office", "home", "http", "https", "true", "false", "null",
        "all", "but", "not", "you", "can", "are", "was", "has", "had", "one", "two", "use",
    ]
    .into_iter()
    .collect();
    let mut seen: HashSet<String> = found.iter().map(|s| s.to_ascii_lowercase()).collect();
    for line in hist.lines().rev().take(60) {
        if let Some(txt) = extract_json_string_field(line, "text") {
            for tok in txt.split_whitespace() {
                let raw = clean_word_token(tok);
                if !looks_like_technical_term(raw) {
                    continue;
                }
                let t = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
                let lc = t.to_ascii_lowercase();
                if t.len() < 3
                    || t.len() > 36
                    || existing_lc.contains(&lc)
                    || stopwords.contains(lc.as_str())
                    || t.bytes().all(|b| b.is_ascii_digit())
                {
                    continue;
                }
                if seen.insert(lc) {
                    found.push(t.to_string());
                }
            }
        }
    }
    found.sort_by_key(|s| s.to_ascii_lowercase());
    found.truncate(30);
    found
}

// ---------- WirePlumber keep-ready drop-in ----------

const KEEP_READY_CONF: &str = r#"# Managed by TinyASR (`tinyasr-dictate mic keep-ready on|off`).
# Keeps ALSA microphones awake so the first syllable is not clipped while a
# suspended capture source resumes.
monitor.alsa.rules = [
  {
    matches = [ { node.name = "~alsa_input.*" } ]
    actions = {
      update-props = {
        node.slow-resume = true
        session.suspend-timeout-seconds = 0
      }
    }
  }
]
"#;

pub fn wireplumber_keep_ready_path() -> PathBuf {
    let base = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var("HOME").ok().map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| config_dir().parent().unwrap_or_else(|| Path::new(".")).to_path_buf());
    base.join("wireplumber/wireplumber.conf.d/tinyasr-keep-inputs-ready.conf")
}

pub fn set_keep_mic_ready(enable: bool) -> Result<String, String> {
    let path = wireplumber_keep_ready_path();
    if let Some(parent) = path.parent() {
        if let Ok(meta) = fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink directory {}", parent.display()));
            }
        }
    }
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlink target {}", path.display()));
        }
    }
    if enable {
        let parent = path
            .parent()
            .ok_or_else(|| format!("invalid path {}", path.display()))?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        let tmp_name = format!(
            ".tinyasr-keep-inputs-ready.{}.{}.tmp",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let tmp_path = parent.join(tmp_name);
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&tmp_path)
            .map_err(|e| format!("cannot create temp file {}: {e}", tmp_path.display()))?;
        if let Err(e) = f.write_all(KEEP_READY_CONF.as_bytes()).and_then(|_| f.flush()) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("cannot write {}: {e}", tmp_path.display()));
        }
        drop(f);
        fs::rename(&tmp_path, &path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("cannot replace {}: {e}", path.display())
        })?;
    } else if fs::symlink_metadata(&path).is_ok() {
        fs::remove_file(&path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
    }
    let status = Command::new("systemctl")
        .args(["--user", "restart", "wireplumber.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let restarted = status.is_ok_and(|s| s.success());
    Ok(format!(
        "OK keep_mic_ready={} path={} wireplumber_restarted={}\n",
        if enable { "on" } else { "off" },
        path.display(),
        restarted
    ))
}

// ---------- CLI Diagnostics (`doctor [--self-check]`) ----------

pub fn run_doctor(self_check: bool) -> Result<(), String> {
    let mut ok_count = 0u32;
    let mut warn_count = 0u32;
    let mut report = |level: &str, name: &str, detail: &str| {
        if level == "OK" {
            ok_count += 1;
        } else if level == "WARN" || level == "ERR" {
            warn_count += 1;
        }
        println!("[{level:<4}] {name:<22} {detail}");
    };

    // 1. Daemon socket & status
    let sock = socket_path();
    match crate::send_command("status") {
        Ok(resp) => report("OK", "daemon", resp.trim()),
        Err(e) => report("ERR", "daemon", &format!("unreachable ({}) — {e}", sock.display())),
    }

    // 2. Runtime binaries
    for bin in ["parec", "paplay", "pactl", "wl-copy", "wl-paste", "hyprctl", "busctl"] {
        if crate::command_in_path(bin) {
            report("OK", bin, "found in PATH");
        } else {
            let lvl = if bin == "busctl" { "WARN" } else { "ERR" };
            report(lvl, bin, "missing from PATH");
        }
    }

    // 3. AT-SPI helper
    if let Some(helper) = find_atspi_helper() {
        let probe = run_atspi_helper("cursor", "{\"pid\":1}\n", Duration::from_millis(400));
        if probe.is_some() {
            report("OK", "tinyasr-atspi", &format!("{} (responsive)", helper.display()));
        } else {
            report("WARN", "tinyasr-atspi", &format!("{} (AT-SPI unavailable)", helper.display()));
        }
    } else {
        report("WARN", "tinyasr-atspi", "not installed (cursor spacing/confirm/auto-learn disabled)");
    }

    // 4. Models directory & SHA-256 verification
    let models_dir = default_models_dir();
    if models_dir.is_dir() {
        report("OK", "models_dir", &models_dir.display().to_string());
        let verify_res = crate::run_models_cli(&["verify".to_string()]);
        match verify_res {
            Ok(()) => report("OK", "models_sha256", "all pinned model packs verified"),
            Err(e) => report("ERR", "models_sha256", &e),
        }
    } else {
        report("ERR", "models_dir", &format!("missing: {}", models_dir.display()));
    }

    // 5. WirePlumber keep-ready status
    let kr = wireplumber_keep_ready_path();
    report(
        "OK",
        "mic_keep_ready",
        if kr.exists() {
            "enabled (ALSA inputs kept awake)"
        } else {
            "default (enable with `tinyasr-dictate mic keep-ready on`)"
        },
    );

    // 6. PipeWire sources
    if let Ok(out) = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["list", "short", "sources"])
        .output()
    {
        if out.status.success() {
            let count = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| !l.contains(".monitor"))
                .count();
            report("OK", "microphones", &format!("{count} non-monitor source(s)"));
        }
    }

    // 7. Self-check: synthesize a 1 s tone WAV inside the user-private runtime dir (never /tmp)
    if self_check {
        let sc_path = crate::runtime_dir().join(format!(
            "tinyasr-selfcheck-{}-{}.wav",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let tone: Vec<f32> = (0..16000)
            .map(|i| (2.0 * PI * 440.0 * i as f32 / 16000.0).sin() * 0.15)
            .collect();
        let bytes = encode_wav_16k_mono(&tone);
        match write_private_file_atomic(&sc_path, &bytes) {
            Ok(()) => {
                match crate::send_command(&format!("transcribe - {}", sc_path.display())) {
                    Ok(resp) => report("OK", "self_check", resp.trim()),
                    Err(e) => report("ERR", "self_check", &e),
                }
                let _ = fs::remove_file(&sc_path);
            }
            Err(e) => report("ERR", "self_check", &e),
        }
    }

    println!("\nSummary: {ok_count} OK, {warn_count} warning(s)/error(s)");
    if warn_count > 0 {
        Ok(())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpris_bus_validation() {
        assert!(MprisController::is_valid_mpris_bus(
            "org.mpris.MediaPlayer2.brave.instance2321"
        ));
        assert!(MprisController::is_valid_mpris_bus(
            "org.mpris.MediaPlayer2.spotify"
        ));
        assert!(!MprisController::is_valid_mpris_bus("org.freedesktop.DBus"));
        assert!(!MprisController::is_valid_mpris_bus(
            "org.mpris.MediaPlayer2.bad;rm -rf /"
        ));
    }

    #[test]
    fn apply_cursor_context_spacing_and_casing() {
        let hw = vec!["TinyASR".to_string()];

        // Mid-sentence: prepends space and lowercases normal leading word.
        let mid = CursorContext {
            before: Some('o'),
            last_non_ws: Some('o'),
            ..Default::default()
        };
        assert_eq!(apply_cursor_context("Hello world", &mid, &hw), " hello world");

        // Acronyms, "I", contractions, and hotwords stay capitalized mid-sentence.
        assert_eq!(apply_cursor_context("API works", &mid, &hw), " API works");
        assert_eq!(apply_cursor_context("I agree", &mid, &hw), " I agree");
        assert_eq!(apply_cursor_context("I'm ready", &mid, &hw), " I'm ready");
        assert_eq!(apply_cursor_context("TinyASR rocks", &mid, &hw), " TinyASR rocks");

        // After period + space or newline: keep uppercase, no double space.
        let after_period = CursorContext {
            before: Some(' '),
            last_non_ws: Some('.'),
            ..Default::default()
        };
        assert_eq!(apply_cursor_context("Next sentence", &after_period, &hw), "Next sentence");

        let after_nl = CursorContext {
            before: Some(' '),
            last_non_ws: Some('a'),
            has_newline: true,
            ..Default::default()
        };
        assert_eq!(apply_cursor_context("New line", &after_nl, &hw), "New line");

        // Trailing space before alphanumeric text.
        let middle = CursorContext {
            before: Some(' '),
            after: Some('w'),
            last_non_ws: Some('.'),
            ..Default::default()
        };
        assert_eq!(apply_cursor_context("Hello", &middle, &hw), "Hello ");

        // Punctuation prefix skips leading space.
        assert_eq!(apply_cursor_context(", thanks", &mid, &hw), ", thanks");

        // Private password fields are never modified.
        let priv_ctx = CursorContext {
            before: Some('a'),
            last_non_ws: Some('a'),
            private: true,
            ..Default::default()
        };
        assert_eq!(apply_cursor_context("Secret", &priv_ctx, &hw), "Secret");
    }

    #[test]
    fn extract_corrections_learns_word_fixes_and_ignores_rewrites() {
        let pairs = extract_corrections(
            "Using TanySAR for the blog-in",
            "Using TanySAR for the blog-in",
            "Using TinyASR for the plugin",
        );
        assert!(pairs.is_empty()); // two separate spans; test single localized spans:

        let p1 = extract_corrections(
            "Using TanySAR today",
            "Note: Using TanySAR today",
            "Note: Using TinyASR today",
        );
        assert_eq!(p1, vec![("TanySAR".to_string(), "TinyASR".to_string())]);

        let p2 = extract_corrections(
            "for the blog-in we built",
            "for the blog-in we built",
            "for the plugin we built",
        );
        assert_eq!(p2, vec![("blog-in".to_string(), "plugin".to_string())]);

        let p3 = extract_corrections(
            "try tiny asr now",
            "try tiny asr now",
            "try TinyASR now",
        );
        assert_eq!(p3, vec![("tiny asr".to_string(), "TinyASR".to_string())]);

        // Unrelated large rewrite is ignored.
        let big = extract_corrections(
            "hello world one two three four",
            "hello world one two three four",
            "completely different rewritten sentence here now",
        );
        assert!(big.is_empty());
    }

    #[test]
    fn paste_args_for_class_routes_special_apps() {
        assert_eq!(
            paste_args_for_class("emacs"),
            &["dispatch", "sendshortcut", "SHIFT, Insert, activewindow"]
        );
        assert_eq!(
            paste_args_for_class("Neovide"),
            &["dispatch", "sendshortcut", "SHIFT, Insert, activewindow"]
        );
        assert_eq!(
            paste_args_for_class("brave-browser"),
            &["dispatch", "o.universal_paste"]
        );
    }

    #[test]
    fn parse_active_window_json_handles_pretty_and_compact() {
        let pretty = r#"{
    "address": "0x5638ee583350",
    "class": "brave-browser",
    "pid": 2321
}"#;
        let w = parse_active_window_json(pretty).unwrap();
        assert_eq!(w.address, "0x5638ee583350");
        assert_eq!(w.class, "brave-browser");
        assert_eq!(w.pid, 2321);
    }

    #[test]
    fn wav_16k_round_trip() {
        let input = vec![0.0f32, 0.5, -0.5, 0.25, -0.25];
        let encoded = encode_wav_16k_mono(&input);
        let decoded = decode_wav_16k_mono_bytes(&encoded).unwrap();
        assert_eq!(decoded.len(), input.len());
        for (a, b) in input.iter().zip(decoded.iter()) {
            assert!((a - b).abs() < 0.001);
        }
    }

    #[test]
    fn usage_stats_rollover_and_streak() {
        let mut st = UsageStats::default();
        st.record_on_day(20000, "2024-10-04", 3.5, "hello world");
        assert_eq!(st.total_dictations, 1);
        assert_eq!(st.total_words, 2);
        assert_eq!(st.today_words, 2);
        assert_eq!(st.streak_days, 1);

        // Next consecutive day increments streak and resets today_words.
        st.record_on_day(20001, "2024-10-05", 2.0, "one two three");
        assert_eq!(st.total_dictations, 2);
        assert_eq!(st.total_words, 5);
        assert_eq!(st.today_words, 3);
        assert_eq!(st.streak_days, 2);

        // Skipping a day resets streak to 1.
        st.record_on_day(20005, "2024-10-09", 1.0, "back");
        assert_eq!(st.streak_days, 1);
        assert_eq!(st.today_words, 1);

        // Civil date helper sanity check (Unix epoch 1970-01-01).
        assert_eq!(epoch_days_to_ymd(0), (1970, 1, 1));
    }

    #[test]
    fn failed_audio_name_validation_blocks_traversal() {
        assert!(is_valid_failed_audio_name("1798852028.wav"));
        assert!(!is_valid_failed_audio_name("../evil.wav"));
        assert!(!is_valid_failed_audio_name("abc.wav"));
        assert!(!is_valid_failed_audio_name("123.mp3"));
    }

    #[test]
    fn read_wav_16k_mono_refuses_symlink() {
        let dir = crate::runtime_dir().join(format!("tinyasr-wav-sym-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.wav");
        let link = dir.join("link.wav");
        let bytes = encode_wav_16k_mono(&[0.0, 0.25, -0.25]);
        fs::write(&real, &bytes).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(read_wav_16k_mono(&real).is_ok());
        assert!(read_wav_16k_mono(&link).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_failed_wav_skips_when_history_disabled() {
        let dir = crate::runtime_dir().join(format!("tinyasr-failed-off-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let pcm = vec![0.1f32, -0.1, 0.2, -0.2];
        assert_eq!(save_failed_wav(&dir, false, 1798852028, &pcm), None);
        assert!(!dir.exists());
    }

    #[test]
    fn save_failed_wav_prunes_to_ten_and_clears() {
        let dir = crate::runtime_dir().join(format!("tinyasr-failed-cap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let pcm = vec![0.05f32, -0.05, 0.1, -0.1];
        for i in 0..12u64 {
            let fname = save_failed_wav(&dir, true, 1798852000 + i, &pcm).unwrap();
            assert_eq!(fname, format!("{}.wav", 1798852000 + i));
        }
        let mut wavs: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        wavs.sort();
        assert_eq!(wavs.len(), 10);
        assert_eq!(wavs.first().map(String::as_str), Some("1798852002.wav"));
        assert_eq!(wavs.last().map(String::as_str), Some("1798852011.wav"));
        clear_failed_audio_dir(&dir);
        assert!(!dir.exists());
    }

    #[test]
    fn write_failed_wav_bytes_checked_aborts_on_generation_mismatch() {
        let dir = crate::runtime_dir().join(format!("tinyasr-failed-gen-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let hist_gen = AtomicU64::new(0);
        let expected_gen = hist_gen.load(Ordering::SeqCst);
        let bytes = encode_wav_16k_mono(&[0.1f32, -0.1, 0.2, -0.2]);
        // Simulate history disable (bumping generation) followed by re-enable before commit.
        hist_gen.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            write_failed_wav_bytes_checked(&dir, true, &hist_gen, expected_gen, 1798852028, &bytes),
            None
        );
        assert!(!dir.exists());
    }

    #[test]
    fn extract_corrections_rejects_secrets_stopwords_and_unrelated_substitutions() {
        assert!(extract_corrections(
            "use key here",
            "use key here",
            "use sk-secret123 here"
        )
        .is_empty());
        assert!(extract_corrections(
            "send note now",
            "send note now",
            "send user@example.com now"
        )
        .is_empty());
        assert!(extract_corrections(
            "hello world",
            "hello world",
            "completely world"
        )
        .is_empty());
        // Substring of pasted word ("in" inside "plugin") must not match as a separate token.
        assert!(extract_corrections(
            "nice plugin",
            "other in here",
            "other on here"
        )
        .is_empty());
    }

    #[test]
    fn sensitive_window_class_denylist() {
        assert!(is_sensitive_window_class("org.keepassxc.KeePassXC"));
        assert!(is_sensitive_window_class("Bitwarden"));
        assert!(is_sensitive_window_class("1Password"));
        assert!(is_sensitive_window_class("pinentry-gtk-2"));
        assert!(is_sensitive_window_class("pass"));
        assert!(!is_sensitive_window_class("brave-browser"));
        assert!(!is_sensitive_window_class("foot"));
        assert!(!is_sensitive_window_class("code"));
        assert!(!is_sensitive_window_class("compass"));
    }
}
