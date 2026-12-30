use std::collections::HashMap;
use std::env;
use std::f32::consts::PI;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tinyasr::{Event, Models, Options, Session, Transcription, Word};

const HF_MODELS_BASE: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/";

// Official TinyASR runtime model packs (strict allowlist for safe downloads).
const OFFICIAL_PACKS: &[(&str, &str)] = &[
    ("en-ru-uk", "English, Russian, Ukrainian (~33 MB)"),
    ("ar", "Arabic MSA + 11 Dialects (~31 MB)"),
    ("en-es-it-pt", "Spanish, Italian, Portuguese (~32 MB)"),
    ("fr-de", "French, German (~32 MB)"),
    ("zh", "Chinese Simplified & Traditional (~37 MB)"),
    ("ja", "Japanese (~39 MB)"),
    ("ko", "Korean (~38 MB)"),
    ("hi-mr-ur", "Hindi, Marathi, Urdu (~32 MB)"),
    ("tr-az", "Turkish, Azerbaijani (~31 MB)"),
    ("fa", "Persian (~36 MB)"),
    ("he", "Hebrew (~38 MB)"),
    ("id-ms", "Indonesian, Malay (~31 MB)"),
    ("vi", "Vietnamese (~37 MB)"),
    ("pl-cs-sk", "Polish, Czech, Slovak (~32 MB)"),
    ("nl-sv-no-da-is-af", "Dutch, Swedish, Norwegian, Danish, Icelandic, Afrikaans (~38 MB)"),
    ("bg-sr-hr-bs-sl-mk", "Bulgarian, Serbian, Croatian, Bosnian, Slovenian, Macedonian (~37 MB)"),
    ("ro-sq", "Romanian, Albanian (~37 MB)"),
    ("el", "Greek (~36 MB)"),
    ("hu-fi-et", "Hungarian, Finnish, Estonian (~38 MB)"),
    ("lt-lv", "Lithuanian, Latvian (~37 MB)"),
    ("ka-hy", "Georgian, Armenian (~37 MB)"),
    ("kk-ky", "Kazakh, Kyrgyz (~38 MB)"),
    ("uz", "Uzbek (~34 MB)"),
    ("th-lo", "Thai, Lao (~37 MB)"),
    ("ta-te-kn-ml", "Tamil, Telugu, Kannada, Malayalam (~39 MB)"),
    ("gu-bn-pa-si-or-as", "Gujarati, Bengali, Punjabi, Sinhala, Odia, Assamese (~38 MB)"),
    ("bn", "Bengali (~36 MB)"),
    ("yue", "Cantonese (~40 MB)"),
    ("ku", "Kurdish Kurmanji & Sorani (~37 MB)"),
    ("am", "Amharic (~37 MB)"),
    ("be", "Belarusian (~37 MB)"),
    ("en-km", "Khmer (~30 MB)"),
    ("mn", "Mongolian (~37 MB)"),
    ("my", "Burmese (~36 MB)"),
    ("tg", "Tajik (~37 MB)"),
    ("tk", "Turkmen (~37 MB)"),
    ("tt-ba", "Tatar, Bashkir (~38 MB)"),
];

fn lang_label(code: &str) -> String {
    let known = match code {
        "auto" => Some("Auto-detect"),
        "en" => Some("English"),
        "ru" => Some("Russian"),
        "uk" => Some("Ukrainian"),
        "es" => Some("Spanish"),
        "it" => Some("Italian"),
        "pt" => Some("Portuguese"),
        "fr" => Some("French"),
        "de" => Some("German"),
        "ar" => Some("Arabic (MSA)"),
        "ar-EG" => Some("Arabic (Egyptian)"),
        "ar-Levantine" => Some("Arabic (Levantine)"),
        "ar-Gulf" => Some("Arabic (Gulf)"),
        "ar-IQ" => Some("Arabic (Iraqi)"),
        "ar-MA" => Some("Arabic (Moroccan)"),
        "ar-DZ" => Some("Arabic (Algerian)"),
        "ar-TN" => Some("Arabic (Tunisian)"),
        "ar-LY" => Some("Arabic (Libyan)"),
        "ar-SD" => Some("Arabic (Sudanese)"),
        "ar-YE" => Some("Arabic (Yemeni)"),
        "ar-MR" => Some("Arabic (Mauritanian)"),
        "zh-Hans" => Some("Chinese (Simplified)"),
        "zh-Hant" => Some("Chinese (Traditional)"),
        "ja" => Some("Japanese"),
        "ko" => Some("Korean"),
        "hi" => Some("Hindi"),
        "ur" => Some("Urdu"),
        "mr" => Some("Marathi"),
        "tr" => Some("Turkish"),
        "az" => Some("Azerbaijani"),
        "fa" => Some("Persian"),
        "he" => Some("Hebrew"),
        "id" => Some("Indonesian"),
        "ms" => Some("Malay"),
        "vi" => Some("Vietnamese"),
        "pl" => Some("Polish"),
        "cs" => Some("Czech"),
        "sk" => Some("Slovak"),
        "nl" => Some("Dutch"),
        "sv" => Some("Swedish"),
        "da" => Some("Danish"),
        "fi" => Some("Finnish"),
        "hu" => Some("Hungarian"),
        "el" => Some("Greek"),
        "ro" => Some("Romanian"),
        "th" => Some("Thai"),
        "bn" => Some("Bengali"),
        _ => None,
    };
    known.map(String::from).unwrap_or_else(|| code.to_string())
}

fn lang_short_label(code: &str) -> String {
    match code {
        "auto" => "Auto".to_string(),
        "ar" => "Arabic MSA".to_string(),
        "ar-EG" => "Egyptian".to_string(),
        "ar-Levantine" => "Levantine".to_string(),
        "ar-Gulf" => "Gulf".to_string(),
        "ar-IQ" => "Iraqi".to_string(),
        "ar-MA" => "Moroccan".to_string(),
        "ar-DZ" => "Algerian".to_string(),
        "ar-TN" => "Tunisian".to_string(),
        "ar-LY" => "Libyan".to_string(),
        "ar-SD" => "Sudanese".to_string(),
        "ar-YE" => "Yemeni".to_string(),
        "ar-MR" => "Mauritanian".to_string(),
        _ => lang_label(code),
    }
}

fn base_lang(code: &str) -> String {
    code.split(['-', '_'])
        .next()
        .unwrap_or(code)
        .to_ascii_lowercase()
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

fn sanitize_single_line(s: &str) -> String {
    s.replace(['\r', '\n', '\t'], " ").trim().to_string()
}

fn spawn_and_reap(mut cmd: Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut child) = cmd.spawn() {
        thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn command_in_path(name: &str) -> bool {
    let Some(paths) = env::var_os("PATH") else {
        return false;
    };
    for dir in env::split_paths(&paths) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return true;
        }
    }
    false
}

fn runtime_dir() -> PathBuf {
    env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

fn socket_path() -> PathBuf {
    runtime_dir().join("tinyasr-dictate.sock")
}

fn config_dir() -> PathBuf {
    if let Ok(dir) = env::var("XDG_CONFIG_HOME") {
        PathBuf::from(dir).join("tinyasr-dictate")
    } else if let Ok(home) = env::var("HOME") {
        PathBuf::from(home).join(".config/tinyasr-dictate")
    } else {
        PathBuf::from("/tmp/tinyasr-dictate")
    }
}

fn data_dir() -> PathBuf {
    if let Ok(dir) = env::var("XDG_DATA_HOME") {
        PathBuf::from(dir).join("tinyasr-dictate")
    } else if let Ok(home) = env::var("HOME") {
        PathBuf::from(home).join(".local/share/tinyasr-dictate")
    } else {
        PathBuf::from("/tmp/tinyasr-dictate-data")
    }
}

fn default_models_dir() -> PathBuf {
    if let Ok(dir) = env::var("TINYASR_MODELS_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    data_dir().join("models")
}

fn history_path() -> PathBuf {
    data_dir().join("history.jsonl")
}

fn hotwords_path() -> PathBuf {
    config_dir().join("hotwords.txt")
}

fn replacements_path() -> PathBuf {
    config_dir().join("replacements.tsv")
}

// ---------- Model Registry (Dynamic Multi-Pack Support) ----------

#[derive(Clone)]
struct ModelRegistry {
    models: Vec<Arc<Models>>,
    lang_to_model: HashMap<String, usize>, // exact code -> models index
    available_langs: Vec<String>,          // ordered unique language codes
    lid_candidates: Vec<String>,           // unique base codes for tinylid
}

impl ModelRegistry {
    fn load(models_dir: &Path, threads: usize) -> Result<Self, String> {
        let vad_path = models_dir.join("silero_vad.onnx");
        if !vad_path.exists() {
            return Err(format!(
                "missing VAD model at {}. Run `tinyasr-dictate models install en-ru-uk` or install.sh first.",
                vad_path.display()
            ));
        }
        let para_path = models_dir.join("tinypar.tpar");
        let para_opt = if para_path.exists() {
            Some(para_path.as_path())
        } else {
            None
        };

        let mut tzf_files: Vec<PathBuf> = fs::read_dir(models_dir)
            .map_err(|e| format!("cannot read models dir {}: {e}", models_dir.display()))?
            .filter_map(|e| e.ok().map(|de| de.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("tzf"))
            .collect();
        tzf_files.sort();

        // Prioritize en-ru-uk first so English is preferred over secondary packs that also include en
        tzf_files.sort_by_key(|p| {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            match stem {
                "en-ru-uk" => (0, stem.to_string()),
                "ar" => (1, stem.to_string()),
                _ => (2, stem.to_string()),
            }
        });

        if tzf_files.is_empty() {
            return Err(format!(
                "no .tzf speech models found in {}. Run `tinyasr-dictate models install en-ru-uk`.",
                models_dir.display()
            ));
        }

        let mut models = Vec::new();
        let mut lang_to_model = HashMap::new();
        let mut available_langs = Vec::new();
        let mut lid_candidates = Vec::new();

        for path in tzf_files {
            let mut m = Models::load_file(&path, &vad_path)
                .map_err(|e| format!("load {}: {e}", path.display()))?;
            m.set_para_file(para_opt)
                .map_err(|e| format!("set_para {}: {e}", path.display()))?;
            m.set_threads(threads);

            let idx = models.len();
            let codes: Vec<String> = m.langs().into_iter().map(String::from).collect();
            for code in codes {
                if !lang_to_model.contains_key(&code) {
                    lang_to_model.insert(code.clone(), idx);
                    available_langs.push(code.clone());
                    let b = base_lang(&code);
                    if !lid_candidates.contains(&b) {
                        lid_candidates.push(b);
                    }
                }
            }
            models.push(Arc::new(m));
        }

        Ok(Self {
            models,
            lang_to_model,
            available_langs,
            lid_candidates,
        })
    }

    fn normalize_lang(&self, raw: &str) -> Option<String> {
        let t = raw.trim();
        if t.eq_ignore_ascii_case("auto") {
            return Some("auto".to_string());
        }
        // Exact match (case / separator insensitive)
        for c in &self.available_langs {
            if c.eq_ignore_ascii_case(t) || c.replace('-', "_").eq_ignore_ascii_case(t) {
                return Some(c.clone());
            }
        }
        // Friendly aliases
        let alias = match t.to_ascii_lowercase().as_str() {
            "english" => Some("en"),
            "arabic" | "msa" => Some("ar"),
            "egyptian" | "eg" => Some("ar-EG"),
            "levantine" | "sham" => Some("ar-Levantine"),
            "gulf" | "khaleeji" | "saudi" => Some("ar-Gulf"),
            "iraqi" | "iq" => Some("ar-IQ"),
            "moroccan" | "ma" => Some("ar-MA"),
            "algerian" | "dz" => Some("ar-DZ"),
            "tunisian" | "tn" => Some("ar-TN"),
            "libyan" | "ly" => Some("ar-LY"),
            "sudanese" | "sd" => Some("ar-SD"),
            "yemeni" | "ye" => Some("ar-YE"),
            "mauritanian" | "mr" => Some("ar-MR"),
            "french" => Some("fr"),
            "german" => Some("de"),
            "spanish" => Some("es"),
            "italian" => Some("it"),
            "portuguese" => Some("pt"),
            "russian" => Some("ru"),
            "ukrainian" => Some("uk"),
            "turkish" => Some("tr"),
            "persian" | "farsi" => Some("fa"),
            "hebrew" => Some("he"),
            "chinese" => Some("zh-Hans"),
            "japanese" => Some("ja"),
            "korean" => Some("ko"),
            "hindi" => Some("hi"),
            "urdu" => Some("ur"),
            _ => None,
        };
        if let Some(a) = alias {
            if self.lang_to_model.contains_key(a) {
                return Some(a.to_string());
            }
        }
        // Base language fallback (e.g. "zh" -> "zh-Hans")
        let b = base_lang(t);
        self.available_langs
            .iter()
            .find(|c| base_lang(c) == b)
            .cloned()
    }

    fn model_for(&self, code: &str) -> Option<(&Models, String)> {
        if let Some(&idx) = self.lang_to_model.get(code) {
            return Some((self.models[idx].as_ref(), code.to_string()));
        }
        let b = base_lang(code);
        for c in &self.available_langs {
            if base_lang(c) == b {
                let idx = self.lang_to_model[c];
                return Some((self.models[idx].as_ref(), c.clone()));
            }
        }
        self.available_langs.first().map(|c| {
            let idx = self.lang_to_model[c];
            (self.models[idx].as_ref(), c.clone())
        })
    }

    fn resolve_variant(&self, detected_base: &str, preferred_variants: &HashMap<String, String>) -> String {
        let b = base_lang(detected_base);
        if let Some(pref) = preferred_variants.get(&b) {
            if self.lang_to_model.contains_key(pref) {
                return pref.clone();
            }
        }
        self.normalize_lang(&b)
            .unwrap_or_else(|| self.available_langs.first().cloned().unwrap_or_else(|| "en".to_string()))
    }

    fn langs_json(&self) -> String {
        let mut items = vec![r#"{"code":"auto","label":"Auto"}"#.to_string()];
        for c in &self.available_langs {
            items.push(format!(
                "{{\"code\":\"{}\",\"label\":\"{}\"}}",
                json_escape(c),
                json_escape(&lang_short_label(c))
            ));
        }
        format!("[{}]", items.join(","))
    }
}

// ---------- Model Downloader (Allowlisted Hugging Face Packs, Data Only) ----------

fn is_valid_pack(name: &str) -> bool {
    OFFICIAL_PACKS.iter().any(|(p, _)| *p == name)
}

fn download_and_gunzip(filename: &str, dest_dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("cannot create {}: {e}", dest_dir.display()))?;
    let gz_name = format!("{filename}.gz");
    let url = format!("{HF_MODELS_BASE}{gz_name}");
    let gz_tmp = dest_dir.join(format!("{gz_name}.part"));
    let out_path = dest_dir.join(filename);
    let out_tmp = dest_dir.join(format!("{filename}.part"));

    eprintln!("[tinyasr-dictate] Downloading {url} ...");
    let status = Command::new("curl")
        .args(["-fL", "--progress-bar", "-o"])
        .arg(&gz_tmp)
        .arg(&url)
        .status()
        .map_err(|e| format!("curl failed: {e}"))?;
    if !status.success() {
        let _ = fs::remove_file(&gz_tmp);
        return Err(format!("failed to download {gz_name} (curl exit {status})"));
    }

    let out_file = fs::File::create(&out_tmp)
        .map_err(|e| format!("cannot create {}: {e}", out_tmp.display()))?;
    let dec = Command::new("gzip")
        .arg("-dc")
        .arg(&gz_tmp)
        .stdout(Stdio::from(out_file))
        .status()
        .map_err(|e| format!("gzip failed: {e}"))?;
    let _ = fs::remove_file(&gz_tmp);
    if !dec.success() {
        let _ = fs::remove_file(&out_tmp);
        return Err(format!("failed to decompress {gz_name}"));
    }
    fs::rename(&out_tmp, &out_path)
        .map_err(|e| format!("cannot move {} -> {}: {e}", out_tmp.display(), out_path.display()))?;
    Ok(out_path)
}

fn run_models_cli(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let dir = default_models_dir();
    match sub {
        "list" => {
            println!("Models directory: {}", dir.display());
            println!();
            for (pack, desc) in OFFICIAL_PACKS {
                let installed = dir.join(format!("{pack}.tzf")).exists();
                let mark = if installed { "[installed]" } else { "           " };
                println!("  {mark}  {pack:<20}  {desc}");
            }
            println!("\nInstall a pack:  tinyasr-dictate models install <pack>");
            println!("Remove a pack:   tinyasr-dictate models remove <pack>");
            Ok(())
        }
        "install" => {
            if args.len() < 2 {
                return Err("usage: tinyasr-dictate models install <pack> [pack2 ...]".to_string());
            }
            // Ensure core support files exist first
            for core in ["silero_vad.onnx", "tinylid.bin", "tinypar.tpar"] {
                if !dir.join(core).exists() {
                    download_and_gunzip(core, &dir)?;
                }
            }
            for pack in &args[1..] {
                let p = pack.trim();
                if !is_valid_pack(p) {
                    return Err(format!(
                        "unknown pack '{p}'. Run `tinyasr-dictate models list` to see official packs."
                    ));
                }
                let filename = format!("{p}.tzf");
                if dir.join(&filename).exists() {
                    println!("Already installed: {p}");
                } else {
                    download_and_gunzip(&filename, &dir)?;
                    println!("Installed: {p}");
                }
            }
            println!("Restarting daemon if running...");
            let _ = Command::new("systemctl")
                .args(["--user", "try-restart", "tinyasr-dictate.service"])
                .status();
            Ok(())
        }
        "remove" => {
            let Some(pack) = args.get(1) else {
                return Err("usage: tinyasr-dictate models remove <pack>".to_string());
            };
            let p = pack.trim();
            if !is_valid_pack(p) {
                return Err(format!("unknown pack '{p}'"));
            }
            let path = dir.join(format!("{p}.tzf"));
            if path.exists() {
                fs::remove_file(&path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
                println!("Removed: {p}");
                let _ = Command::new("systemctl")
                    .args(["--user", "try-restart", "tinyasr-dictate.service"])
                    .status();
            } else {
                println!("Not installed: {p}");
            }
            Ok(())
        }
        _ => Err("usage: tinyasr-dictate models <list|install|remove> [pack]".to_string()),
    }
}

// ---------- Sound effects (synthesized soft chimes, zero assets) ----------

#[derive(Clone)]
struct SoundFiles {
    start: PathBuf,
    stop: PathBuf,
    cancel: PathBuf,
}

fn write_wav_16k(path: &Path, samples: &[f32]) {
    let n = samples.len();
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
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        buf.extend_from_slice(&v.to_le_bytes());
    }
    let _ = fs::write(path, buf);
}

fn synth_chime(notes: &[(f32, f32, f32)]) -> Vec<f32> {
    let sr = 16000.0f32;
    let mut out = Vec::new();
    for &(freq, dur_s, gain) in notes {
        let len = (sr * dur_s) as usize;
        for i in 0..len {
            let t = i as f32 / sr;
            let attack = (t / 0.008).min(1.0);
            let decay = ((dur_s - t) / (dur_s * 0.75)).clamp(0.0, 1.0).powf(1.6);
            let env = attack * decay;
            let s = (2.0 * PI * freq * t).sin() * 0.8 + (2.0 * PI * freq * 2.0 * t).sin() * 0.2;
            out.push(s * env * gain);
        }
    }
    out
}

fn ensure_sounds() -> SoundFiles {
    let dir = runtime_dir().join("tinyasr-sounds");
    let _ = fs::create_dir_all(&dir);
    let start = dir.join("start.wav");
    let stop = dir.join("stop.wav");
    let cancel = dir.join("cancel.wav");

    write_wav_16k(&start, &synth_chime(&[(523.25, 0.045, 0.22), (783.99, 0.070, 0.24)]));
    write_wav_16k(&stop, &synth_chime(&[(698.46, 0.045, 0.20), (523.25, 0.080, 0.20)]));
    write_wav_16k(&cancel, &synth_chime(&[(330.0, 0.048, 0.20), (246.94, 0.062, 0.18)]));

    SoundFiles { start, stop, cancel }
}

fn play_sound(path: &Path, enabled: bool) {
    if !enabled {
        return;
    }
    let mut cmd = Command::new("paplay");
    cmd.arg(path);
    spawn_and_reap(cmd);
}

// ---------- Persistent Settings ----------

#[derive(Clone, Debug)]
struct ConfigState {
    lang: String,
    ar_dialect: String,
    beam: usize,
    indicator: String,  // "both" | "pill" | "edgeGlow" | "off"
    glow_color: String, // "aurora" | "theme" | "ocean" | "emerald" | "violet" | "amber"
    live_preview: bool,
    sounds: bool,
    duck: bool,
    auto_paste: bool,
    restore_clipboard: bool,
    history_enabled: bool,
    mic: String,
}

impl Default for ConfigState {
    fn default() -> Self {
        Self {
            lang: "auto".to_string(),
            ar_dialect: "ar".to_string(),
            beam: 4,
            indicator: "both".to_string(),
            glow_color: "aurora".to_string(),
            live_preview: true,
            sounds: true,
            duck: true,
            auto_paste: true,
            restore_clipboard: true,
            history_enabled: true,
            mic: "@DEFAULT_SOURCE@".to_string(),
        }
    }
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Some(true),
        "false" | "0" | "off" | "no" => Some(false),
        _ => None,
    }
}

impl ConfigState {
    fn path() -> PathBuf {
        config_dir().join("state.txt")
    }

    fn load() -> Self {
        let mut s = Self::default();
        if let Ok(content) = fs::read_to_string(Self::path()) {
            for line in content.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    let v = v.trim();
                    match k.trim() {
                        "lang" if !v.is_empty() => s.lang = v.to_string(),
                        "ar_dialect" if v.starts_with("ar") => s.ar_dialect = v.to_string(),
                        "beam" => {
                            if let Ok(b) = v.parse::<usize>() {
                                if (1..=8).contains(&b) {
                                    s.beam = b;
                                }
                            }
                        }
                        "indicator" if matches!(v, "both" | "pill" | "edgeGlow" | "off") => {
                            s.indicator = v.to_string();
                        }
                        "glow_color"
                            if matches!(
                                v,
                                "aurora" | "theme" | "ocean" | "emerald" | "violet" | "amber"
                            ) =>
                        {
                            s.glow_color = v.to_string();
                        }
                        "live_preview" => {
                            if let Some(b) = parse_bool(v) {
                                s.live_preview = b;
                            }
                        }
                        "sounds" => {
                            if let Some(b) = parse_bool(v) {
                                s.sounds = b;
                            }
                        }
                        "duck" => {
                            if let Some(b) = parse_bool(v) {
                                s.duck = b;
                            }
                        }
                        "auto_paste" => {
                            if let Some(b) = parse_bool(v) {
                                s.auto_paste = b;
                            }
                        }
                        "restore_clipboard" => {
                            if let Some(b) = parse_bool(v) {
                                s.restore_clipboard = b;
                            }
                        }
                        "history_enabled" => {
                            if let Some(b) = parse_bool(v) {
                                s.history_enabled = b;
                            }
                        }
                        "mic" if !v.is_empty() => s.mic = v.to_string(),
                        _ => {}
                    }
                }
            }
        }
        s
    }

    fn save(&self) {
        let dir = config_dir();
        let _ = fs::create_dir_all(&dir);
        let body = format!(
            "lang={}\nar_dialect={}\nbeam={}\nindicator={}\nglow_color={}\nlive_preview={}\nsounds={}\nduck={}\nauto_paste={}\nrestore_clipboard={}\nhistory_enabled={}\nmic={}\n",
            self.lang,
            self.ar_dialect,
            self.beam,
            self.indicator,
            self.glow_color,
            self.live_preview,
            self.sounds,
            self.duck,
            self.auto_paste,
            self.restore_clipboard,
            self.history_enabled,
            self.mic
        );
        let _ = fs::write(Self::path(), body);
    }

    fn preferred_variants(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        map.insert("ar".to_string(), self.ar_dialect.clone());
        map
    }
}

// ---------- Vocabulary, Replacements & History ----------

fn load_hotwords() -> Vec<String> {
    match fs::read_to_string(hotwords_path()) {
        Ok(s) => s
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(String::from)
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn save_hotwords(words: &[String]) {
    let _ = fs::create_dir_all(config_dir());
    let content = words.join("\n") + if words.is_empty() { "" } else { "\n" };
    let _ = fs::write(hotwords_path(), content);
}

fn load_replacements() -> Vec<(String, String)> {
    let Ok(s) = fs::read_to_string(replacements_path()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in s.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((from, to)) = line.split_once('\t') {
            let f = from.trim();
            if !f.is_empty() {
                out.push((f.to_string(), to.trim().to_string()));
            }
        }
    }
    out
}

fn save_replacements(rules: &[(String, String)]) {
    let _ = fs::create_dir_all(config_dir());
    let mut content = String::new();
    for (f, t) in rules {
        content.push_str(f);
        content.push('\t');
        content.push_str(t);
        content.push('\n');
    }
    let _ = fs::write(replacements_path(), content);
}

fn apply_replacements_with(text: &str, rules: &[(String, String)]) -> String {
    if rules.is_empty() {
        return text.to_string();
    }
    let mut result = text.to_string();
    for (from, to) in rules {
        if from.is_empty() {
            continue;
        }
        if from.is_ascii() {
            let needle: Vec<u8> = from.bytes().map(|b| b.to_ascii_lowercase()).collect();
            let hay = result.as_bytes();
            let nlen = needle.len();
            if hay.len() < nlen {
                continue;
            }
            let mut out = String::with_capacity(result.len());
            let mut i = 0usize;
            while i < hay.len() {
                if i + nlen <= hay.len()
                    && result.is_char_boundary(i)
                    && result.is_char_boundary(i + nlen)
                    && hay[i..i + nlen]
                        .iter()
                        .zip(&needle)
                        .all(|(a, b)| a.to_ascii_lowercase() == *b)
                {
                    out.push_str(to);
                    i += nlen;
                } else if let Some(ch) = result[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                } else {
                    break;
                }
            }
            result = out;
        } else {
            result = result.replace(from.as_str(), to.as_str());
        }
    }
    result
}

fn append_history(lang: &str, dur_s: f32, ms: u128, text: &str) {
    let _ = fs::create_dir_all(data_dir());
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!(
        "{{\"ts\":{},\"lang\":\"{}\",\"dur\":{:.2},\"ms\":{},\"text\":\"{}\"}}\n",
        ts,
        json_escape(lang),
        dur_s,
        ms,
        json_escape(text)
    );
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(history_path())
    {
        let _ = f.write_all(line.as_bytes());
    }
    if let Ok(all) = fs::read_to_string(history_path()) {
        let lines: Vec<&str> = all.lines().collect();
        if lines.len() > 60 {
            let kept = lines[lines.len() - 60..].join("\n") + "\n";
            let _ = fs::write(history_path(), kept);
        }
    }
}

fn read_history_json(limit: usize) -> String {
    let Ok(all) = fs::read_to_string(history_path()) else {
        return "[]".to_string();
    };
    let lines: Vec<&str> = all
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{') && l.ends_with('}'))
        .collect();
    let items: Vec<&str> = lines.into_iter().rev().take(limit).collect();
    let mut out = String::from("[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(item);
    }
    out.push(']');
    out
}

// ---------- Media Ducking & Mic Discovery via pactl (locale-safe LC_ALL=C) ----------

fn duck_media() -> Vec<(String, String)> {
    let mut saved = Vec::new();
    let Ok(out) = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["list", "sink-inputs"])
        .output()
    else {
        return saved;
    };
    if !out.status.success() {
        return saved;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut cur_id: Option<String> = None;
    let mut cur_vol: Option<String> = None;
    let mut is_self = false;

    let flush = |id: &mut Option<String>,
                 vol: &mut Option<String>,
                 is_self: &mut bool,
                 saved: &mut Vec<(String, String)>| {
        if let (Some(i), Some(v)) = (id.take(), vol.take()) {
            if !*is_self {
                saved.push((i, v));
            }
        }
        *is_self = false;
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink Input #") {
            flush(&mut cur_id, &mut cur_vol, &mut is_self, &mut saved);
            cur_id = Some(rest.trim().to_string());
        } else if trimmed.starts_with("Volume:") && cur_vol.is_none() {
            for tok in trimmed.split_whitespace() {
                if tok.ends_with('%') && tok[..tok.len() - 1].chars().all(|c| c.is_ascii_digit()) {
                    cur_vol = Some(tok.to_string());
                    break;
                }
            }
        } else if trimmed.contains("paplay") || trimmed.contains("tinyasr") {
            is_self = true;
        }
    }
    flush(&mut cur_id, &mut cur_vol, &mut is_self, &mut saved);

    for (id, orig_vol) in &saved {
        let orig_num: u32 = orig_vol.trim_end_matches('%').parse().unwrap_or(100);
        let duck_num = (orig_num / 4).max(8).min(orig_num);
        let _ = Command::new("pactl")
            .env("LC_ALL", "C")
            .args(["set-sink-input-volume", id, &format!("{duck_num}%")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    saved
}

fn restore_media(saved: Vec<(String, String)>) {
    for (id, vol) in saved {
        let _ = Command::new("pactl")
            .env("LC_ALL", "C")
            .args(["set-sink-input-volume", &id, &vol])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn source_exists(name: &str) -> bool {
    if name.is_empty() || name == "@DEFAULT_SOURCE@" {
        return true;
    }
    let Ok(out) = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["list", "short", "sources"])
        .output()
    else {
        return true;
    };
    if !out.status.success() {
        return true;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.split('\t').nth(1).is_some_and(|s| s == name))
}

fn list_mics_json() -> String {
    if let Ok(out) = Command::new("sh")
        .env("LC_ALL", "C")
        .args([
            "-c",
            r#"pactl -f json list sources 2>/dev/null | jq -c '[{"name":"@DEFAULT_SOURCE@","label":"System Default"}] + [.[] | select((.name | endswith(".monitor")) | not) | {name: .name, label: (.description // .name)}]' 2>/dev/null"#,
        ])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if s.starts_with('[') && s.ends_with(']') {
                return s;
            }
        }
    }
    r#"[{"name":"@DEFAULT_SOURCE@","label":"System Default"}]"#.to_string()
}

// ---------- Non-Blocking Event Broadcaster ----------

enum BroadcastMsg {
    Add(UnixStream, String),
    Send(String),
}

#[derive(Clone)]
struct Broadcaster {
    tx: SyncSender<BroadcastMsg>,
    client_count: Arc<AtomicU64>,
}

impl Broadcaster {
    fn new() -> Self {
        let (tx, rx) = mpsc::sync_channel::<BroadcastMsg>(256);
        let client_count = Arc::new(AtomicU64::new(0));
        let count_bg = Arc::clone(&client_count);

        thread::spawn(move || {
            let mut clients = Vec::<UnixStream>::new();
            while let Ok(msg) = rx.recv() {
                match msg {
                    BroadcastMsg::Add(mut stream, initial) => {
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
                        if stream.write_all(format!("{initial}\n").as_bytes()).is_ok() {
                            clients.push(stream);
                            count_bg.store(clients.len() as u64, Ordering::Relaxed);
                        }
                    }
                    BroadcastMsg::Send(line) => {
                        if clients.is_empty() {
                            continue;
                        }
                        let payload = format!("{line}\n");
                        let bytes = payload.as_bytes();
                        clients.retain_mut(|c| c.write_all(bytes).is_ok());
                        count_bg.store(clients.len() as u64, Ordering::Relaxed);
                    }
                }
            }
        });

        Self { tx, client_count }
    }

    fn add(&self, stream: UnixStream, initial_json: String) {
        let _ = self.tx.try_send(BroadcastMsg::Add(stream, initial_json));
    }

    fn has_clients(&self) -> bool {
        self.client_count.load(Ordering::Relaxed) > 0
    }

    fn send(&self, json_line: String) {
        let _ = self.tx.try_send(BroadcastMsg::Send(json_line));
    }
}

fn notify(title: &str, body: &str, timeout_ms: u32) {
    let mut cmd = Command::new("notify-send");
    cmd.args([
        "-a",
        "TinyASR",
        "-u",
        "low",
        "-t",
        &timeout_ms.to_string(),
        "-h",
        "string:x-canonical-private-synchronous:tinyasr-dictate",
        title,
        body,
    ]);
    spawn_and_reap(cmd);
}

// ---------- Clipboard Copy + Auto-Paste + Safe Restore ----------

static PASTE_GEN: AtomicU64 = AtomicU64::new(0);

fn wl_copy_bytes(mime: Option<&str>, data: &[u8]) -> Result<(), String> {
    let mut cmd = Command::new("wl-copy");
    if let Some(m) = mime {
        cmd.args(["--type", m]);
    }
    cmd.arg("--")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().map_err(|e| format!("wl-copy spawn failed: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(data)
            .map_err(|e| format!("wl-copy write failed: {e}"))?;
    }
    let status = child.wait().map_err(|e| format!("wl-copy wait failed: {e}"))?;
    if !status.success() {
        return Err(format!("wl-copy exited with {status}"));
    }
    Ok(())
}

fn wl_copy_text(text: &str) -> Result<(), String> {
    wl_copy_bytes(None, text.as_bytes())
}

fn read_clipboard_text() -> Option<String> {
    let out = Command::new("wl-paste")
        .args(["--no-newline", "--type", "text/plain;charset=utf-8"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.len() > 256 * 1024 {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

fn snapshot_clipboard() -> Option<(String, Vec<u8>)> {
    let types_out = Command::new("wl-paste")
        .arg("--list-types")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !types_out.status.success() {
        return None;
    }
    let types_str = String::from_utf8_lossy(&types_out.stdout);
    let types: Vec<&str> = types_str.lines().map(str::trim).filter(|s| !s.is_empty()).collect();

    let chosen_mime = if types.contains(&"image/png") {
        "image/png"
    } else if types.contains(&"text/plain;charset=utf-8") {
        "text/plain;charset=utf-8"
    } else if types.contains(&"text/plain") {
        "text/plain"
    } else {
        return None;
    };

    let mut args = vec!["--type", chosen_mime];
    if chosen_mime.starts_with("text/") {
        args.insert(0, "--no-newline");
    }
    let out = Command::new("wl-paste")
        .args(&args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() || out.stdout.len() > 4 * 1024 * 1024 {
        return None;
    }
    Some((chosen_mime.to_string(), out.stdout))
}

fn copy_and_paste(text: &str, auto_paste: bool, restore_clipboard: bool) -> Result<(), String> {
    let paste_id = PASTE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let prev_clip = if auto_paste && restore_clipboard {
        snapshot_clipboard()
    } else {
        None
    };

    wl_copy_text(text)?;

    if auto_paste {
        thread::sleep(Duration::from_millis(65));
        let _ = Command::new("hyprctl")
            .args(["dispatch", "o.universal_paste"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        if let Some((mime, prev_bytes)) = prev_clip {
            let expected = text.to_string();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(950));
                if PASTE_GEN.load(Ordering::SeqCst) != paste_id {
                    return;
                }
                if read_clipboard_text().as_deref() == Some(expected.as_str()) {
                    let _ = wl_copy_bytes(Some(&mime), &prev_bytes);
                }
            });
        }
    }
    Ok(())
}

fn join_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        if w.text == "\n" || w.text == "\n\n" {
            out.push_str(&w.text);
            continue;
        }
        if !out.is_empty() && !w.join && !out.ends_with('\n') && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out.trim().to_string()
}

// ---------- Active Recording + Live Level Metering + Live Streaming Preview ----------

struct Recording {
    child: Option<Child>,
    buf: Arc<Mutex<Vec<f32>>>,
    reader: Option<JoinHandle<()>>,
    streamer: Option<JoinHandle<()>>,
    stop_flag: Arc<AtomicBool>,
    started: Instant,
    ducked: Vec<(String, String)>,
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
        if let Some(h) = self.streamer.take() {
            let _ = h.join();
        }
        if !self.ducked.is_empty() {
            restore_media(std::mem::take(&mut self.ducked));
        }
    }
}

impl Recording {
    #[allow(clippy::too_many_arguments)]
    fn start(
        cfg: &ConfigState,
        last_detected_lang: String,
        hotwords: Vec<String>,
        replacements: Vec<(String, String)>,
        registry: Arc<ModelRegistry>,
        lid: Option<Arc<tinyasr::lid::Model>>,
        broadcaster: Broadcaster,
    ) -> Result<Self, String> {
        let effective_mic = if source_exists(&cfg.mic) {
            cfg.mic.clone()
        } else {
            notify("TinyASR Microphone", "Saved mic disconnected; using System Default", 2500);
            "@DEFAULT_SOURCE@".to_string()
        };

        let ducked = if cfg.duck { duck_media() } else { Vec::new() };

        let mut cmd = Command::new("parec");
        cmd.args([
            "--format=float32le",
            "--rate=16000",
            "--channels=1",
            "--latency-msec=40",
            "--client-name=tinyasr-dictate",
        ]);
        if !effective_mic.is_empty() && effective_mic != "@DEFAULT_SOURCE@" {
            cmd.arg(format!("--device={effective_mic}"));
        }

        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                restore_media(ducked.clone());
                format!("failed to start parec: {e}")
            })?;

        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "parec stdout not captured".to_string())?;
        let buf = Arc::new(Mutex::new(Vec::<f32>::with_capacity(16000 * 15)));
        let buf_clone = Arc::clone(&buf);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let started = Instant::now();

        let (stream_tx, stream_rx): (Option<Sender<Vec<f32>>>, Option<Receiver<Vec<f32>>>) =
            if cfg.live_preview {
                let (tx, rx) = mpsc::channel();
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };

        let bcast_lvl = broadcaster.clone();
        let stop_reader = Arc::clone(&stop_flag);
        let reader = thread::spawn(move || {
            let mut raw = [0u8; 2560];
            let mut leftover = Vec::<u8>::new();
            let mut chunk_f32 = Vec::<f32>::with_capacity(640);
            let mut bars = [0.08f32; 9];
            let mut last_emit = Instant::now();

            loop {
                match stdout.read(&mut raw) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        leftover.extend_from_slice(&raw[..n]);
                        let usable = leftover.len() - (leftover.len() % 4);
                        if usable > 0 {
                            chunk_f32.clear();
                            let mut sum_sq = 0.0f32;
                            for c in leftover[..usable].chunks_exact(4) {
                                let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                                sum_sq += v * v;
                                chunk_f32.push(v);
                            }
                            leftover.drain(..usable);

                            {
                                let mut guard = buf_clone.lock().unwrap();
                                guard.extend_from_slice(&chunk_f32);
                            }

                            if let Some(ref tx) = stream_tx {
                                if !stop_reader.load(Ordering::Relaxed) {
                                    let _ = tx.send(chunk_f32.clone());
                                }
                            }

                            if !stop_reader.load(Ordering::Relaxed)
                                && last_emit.elapsed() >= Duration::from_millis(45)
                            {
                                last_emit = Instant::now();
                                let rms = (sum_sq / chunk_f32.len().max(1) as f32).sqrt();
                                let level = (rms * 7.5).clamp(0.0, 1.0);
                                let weights = [0.42f32, 0.62, 0.80, 0.94, 1.0, 0.94, 0.80, 0.62, 0.42];
                                let t = started.elapsed().as_secs_f32();
                                for i in 0..9 {
                                    let wobble = 0.78 + 0.22 * (t * 11.0 + i as f32 * 0.9).sin();
                                    let target = (0.08 + level * weights[i] * wobble * 0.92).clamp(0.08, 1.0);
                                    bars[i] = bars[i] * 0.35 + target * 0.65;
                                }
                                let sec = started.elapsed().as_secs_f32();
                                let msg = format!(
                                    "{{\"type\":\"level\",\"rms\":{:.3},\"sec\":{:.1},\"bars\":[{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2}]}}",
                                    level,
                                    sec,
                                    bars[0], bars[1], bars[2], bars[3], bars[4], bars[5], bars[6], bars[7], bars[8]
                                );
                                bcast_lvl.send(msg);
                            }
                        }
                    }
                }
            }
        });

        let streamer = if let Some(rx) = stream_rx {
            let req_lang = cfg.lang.clone();
            let pref_variants = cfg.preferred_variants();
            let stop_stream = Arc::clone(&stop_flag);
            let bcast_stream = broadcaster.clone();

            Some(thread::spawn(move || {
                let mut active_lang = if req_lang == "auto" {
                    registry.resolve_variant(&last_detected_lang, &pref_variants)
                } else {
                    registry
                        .normalize_lang(&req_lang)
                        .unwrap_or_else(|| registry.resolve_variant("en", &pref_variants))
                };

                let make_session = |lang: &str| -> Option<Session<'_>> {
                    let (m, exact) = registry.model_for(lang)?;
                    let opts = Options {
                        beam: 1,
                        low_cpu: true,
                        ..Options::default()
                    };
                    let mut s = Session::new(m, &exact, opts).ok()?;
                    if !hotwords.is_empty() {
                        let refs: Vec<&str> = hotwords.iter().map(String::as_str).collect();
                        s.set_context_phrases(&refs, tinyasr::DEFAULT_CONTEXT_SCORE);
                    }
                    Some(s)
                };

                let cand_refs: Vec<&str> = registry.lid_candidates.iter().map(String::as_str).collect();
                let mut session = make_session(&active_lang);
                let mut committed = Vec::<Word>::new();
                let mut last_sent = String::new();
                let lid_checkpoints: &[usize] = &[14_400, 32_000, 64_000];
                let mut next_lid_idx = 0usize;
                let mut last_lid_probe_len = 0usize;
                let mut all_pcm = Vec::<f32>::new();

                while let Ok(chunk) = rx.recv() {
                    if stop_stream.load(Ordering::Relaxed) {
                        break;
                    }
                    if req_lang == "auto"
                        && next_lid_idx < lid_checkpoints.len()
                        && cand_refs.len() > 1
                    {
                        if let Some(ref lid_model) = lid {
                            all_pcm.extend_from_slice(&chunk);
                            if all_pcm.len() >= lid_checkpoints[next_lid_idx]
                                && all_pcm.len().saturating_sub(last_lid_probe_len) >= 8_000
                            {
                                last_lid_probe_len = all_pcm.len();
                                let voiced = lid_model.speech(&all_pcm).unwrap_or_default();
                                if voiced.len() >= lid_checkpoints[next_lid_idx] {
                                    next_lid_idx += 1;
                                    let min_p = if next_lid_idx == 1 { 0.72 } else { 0.60 };
                                    if let Some((det, p)) = lid_model.detect(&voiced, &cand_refs) {
                                        let target = registry.resolve_variant(&det, &pref_variants);
                                        if p >= min_p && target != active_lang {
                                            active_lang = target;
                                            committed.clear();
                                            session = make_session(&active_lang);
                                            let mut open_w = Vec::<Word>::new();
                                            let mut tail_w = Vec::<Word>::new();
                                            if let Some(ref mut s) = session {
                                                for c in all_pcm.chunks(640) {
                                                    if stop_stream.load(Ordering::Relaxed) {
                                                        break;
                                                    }
                                                    for ev in s.push(c) {
                                                        match ev {
                                                            Event::Commit(w) => {
                                                                committed.extend(w);
                                                                open_w.clear();
                                                                tail_w.clear();
                                                            }
                                                            Event::Replace(w) => {
                                                                committed = w;
                                                                open_w.clear();
                                                                tail_w.clear();
                                                            }
                                                            Event::Partial { open, tail } => {
                                                                open_w = open;
                                                                tail_w = tail;
                                                            }
                                                            Event::Eou { .. } => {}
                                                        }
                                                    }
                                                }
                                            }
                                            if !stop_stream.load(Ordering::Relaxed) {
                                                let mut combined = committed.clone();
                                                combined.extend(open_w);
                                                combined.extend(tail_w);
                                                let preview = apply_replacements_with(
                                                    &join_words(&combined),
                                                    &replacements,
                                                );
                                                last_sent = preview.clone();
                                                bcast_stream.send(format!(
                                                    "{{\"type\":\"preview\",\"lang\":\"{}\",\"text\":\"{}\"}}",
                                                    json_escape(&active_lang),
                                                    json_escape(&preview)
                                                ));
                                            }
                                            if next_lid_idx >= lid_checkpoints.len() {
                                                all_pcm.clear();
                                            }
                                            continue;
                                        }
                                    }
                                    if next_lid_idx >= lid_checkpoints.len() {
                                        all_pcm.clear();
                                    }
                                }
                            }
                        }
                    }

                    let Some(ref mut s) = session else {
                        continue;
                    };
                    let events = s.push(&chunk);
                    let mut open_w = Vec::<Word>::new();
                    let mut tail_w = Vec::<Word>::new();
                    let mut updated = false;
                    for ev in events {
                        match ev {
                            Event::Commit(w) => {
                                committed.extend(w);
                                updated = true;
                            }
                            Event::Replace(w) => {
                                committed = w;
                                updated = true;
                            }
                            Event::Partial { open, tail } => {
                                open_w = open;
                                tail_w = tail;
                                updated = true;
                            }
                            Event::Eou { .. } => {}
                        }
                    }
                    if updated {
                        let mut combined = committed.clone();
                        combined.extend(open_w);
                        combined.extend(tail_w);
                        let preview =
                            apply_replacements_with(&join_words(&combined), &replacements);
                        if preview != last_sent && !preview.is_empty() {
                            last_sent = preview.clone();
                            bcast_stream.send(format!(
                                "{{\"type\":\"preview\",\"lang\":\"{}\",\"text\":\"{}\"}}",
                                json_escape(&active_lang),
                                json_escape(&preview)
                            ));
                        }
                    }
                }
            }))
        } else {
            None
        };

        Ok(Self {
            child: Some(child),
            buf,
            reader: Some(reader),
            streamer,
            stop_flag,
            started,
            ducked,
        })
    }

    fn stop(mut self, drain_tail: bool) -> (Vec<f32>, Duration) {
        let dur = self.started.elapsed();
        self.stop_flag.store(true, Ordering::SeqCst);
        if drain_tail {
            thread::sleep(Duration::from_millis(160));
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
        if let Some(h) = self.streamer.take() {
            let _ = h.join();
        }
        if !self.ducked.is_empty() {
            restore_media(std::mem::take(&mut self.ducked));
        }
        let samples = std::mem::take(&mut *self.buf.lock().unwrap());
        (samples, dur)
    }
}

// ---------- Shared Engine State ----------

struct Engine {
    registry: Arc<ModelRegistry>,
    lid: Option<Arc<tinyasr::lid::Model>>,
    sounds: SoundFiles,
    threads: usize,
    has_superwhisper: bool,
    cfg: ConfigState,
    hotwords: Vec<String>,
    replacements: Vec<(String, String)>,
    recording: Option<Recording>,
    broadcaster: Broadcaster,
    phase: String,
    transcribing: bool,
    last_detected_lang: String,
    last_text: String,
    last_lang: String,
    last_ms: u128,
    last_dur: f32,
}

impl Engine {
    fn load(models_dir: &Path, threads: usize) -> Result<Self, String> {
        let t0 = Instant::now();
        let registry = Arc::new(ModelRegistry::load(models_dir, threads)?);

        let vad_path = models_dir.join("silero_vad.onnx");
        let lid_path = models_dir.join("tinylid.bin");
        let lid = if lid_path.exists() {
            let vad_bytes = fs::read(&vad_path)
                .map_err(|e| format!("cannot read {}: {e}", vad_path.display()))?;
            let mut m = tinyasr::lid::Model::from_file(&lid_path)
                .map_err(|e| format!("load {}: {e}", lid_path.display()))?;
            m.set_vad(&vad_bytes)
                .map_err(|e| format!("lid set_vad: {e}"))?;
            m.set_threads(threads);
            Some(Arc::new(m))
        } else {
            None
        };

        let mut cfg = ConfigState::load();
        if cfg.lang != "auto" && registry.normalize_lang(&cfg.lang).is_none() {
            cfg.lang = "auto".to_string();
        }
        let hotwords = load_hotwords();
        let replacements = load_replacements();
        let sounds = ensure_sounds();
        let has_superwhisper = command_in_path("superwhisper");
        let default_lang = registry
            .available_langs
            .first()
            .cloned()
            .unwrap_or_else(|| "en".to_string());

        eprintln!(
            "[tinyasr-dictate] Loaded {} model pack(s) covering {} lang(s) in {:.0} ms (threads={}, lang={}, beam={}, indicator={}, glow={})",
            registry.models.len(),
            registry.available_langs.len(),
            t0.elapsed().as_secs_f64() * 1000.0,
            threads,
            cfg.lang,
            cfg.beam,
            cfg.indicator,
            cfg.glow_color
        );

        Ok(Self {
            registry,
            lid,
            sounds,
            threads,
            has_superwhisper,
            cfg,
            hotwords,
            replacements,
            recording: None,
            broadcaster: Broadcaster::new(),
            phase: "idle".to_string(),
            transcribing: false,
            last_detected_lang: default_lang,
            last_text: String::new(),
            last_lang: String::new(),
            last_ms: 0,
            last_dur: 0.0,
        })
    }

    fn state_json(&self) -> String {
        format!(
            "{{\"type\":\"state\",\"phase\":\"{}\",\"recording\":{},\"lang\":\"{}\",\"lang_label\":\"{}\",\"ar_dialect\":\"{}\",\"beam\":{},\"indicator\":\"{}\",\"glow_color\":\"{}\",\"live_preview\":{},\"sounds\":{},\"duck\":{},\"auto_paste\":{},\"restore_clipboard\":{},\"history_enabled\":{},\"has_superwhisper\":{},\"mic\":\"{}\",\"threads\":{},\"vocab_count\":{},\"replace_count\":{},\"last_text\":\"{}\",\"last_lang\":\"{}\",\"last_ms\":{},\"last_dur\":{:.2}}}",
            json_escape(&self.phase),
            self.recording.is_some(),
            json_escape(&self.cfg.lang),
            json_escape(&lang_label(&self.cfg.lang)),
            json_escape(&self.cfg.ar_dialect),
            self.cfg.beam,
            json_escape(&self.cfg.indicator),
            json_escape(&self.cfg.glow_color),
            self.cfg.live_preview,
            self.cfg.sounds,
            self.cfg.duck,
            self.cfg.auto_paste,
            self.cfg.restore_clipboard,
            self.cfg.history_enabled,
            self.has_superwhisper,
            json_escape(&self.cfg.mic),
            self.threads,
            self.hotwords.len(),
            self.replacements.len(),
            json_escape(&self.last_text),
            json_escape(&self.last_lang),
            self.last_ms,
            self.last_dur
        )
    }

    fn broadcast_state(&self) {
        self.broadcaster.send(self.state_json());
    }
}

#[allow(clippy::too_many_arguments)]
fn run_transcription_job(
    registry: &ModelRegistry,
    lid: Option<&tinyasr::lid::Model>,
    pcm: &[f32],
    req_lang: &str,
    pref_variants: &HashMap<String, String>,
    last_detected_lang: &str,
    beam: usize,
    hotwords: &[String],
    replacements: &[(String, String)],
) -> Result<(String, String, u128), String> {
    let t0 = Instant::now();

    let resolved_lang: String = if req_lang == "auto" {
        let cands: Vec<&str> = registry.lid_candidates.iter().map(String::as_str).collect();
        if cands.len() <= 1 {
            registry.resolve_variant(cands.first().copied().unwrap_or("en"), pref_variants)
        } else if let Some(lid_model) = lid {
            let speech = lid_model.speech(pcm).unwrap_or_else(|| pcm.to_vec());
            let probe = if speech.len() >= 3200 { speech.as_slice() } else { pcm };
            if let Some((detected, _prob)) = lid_model.detect(probe, &cands) {
                registry.resolve_variant(&detected, pref_variants)
            } else {
                let probs = lid_model.predict_parallel(probe, tinyasr::lid::Mode::Fast);
                let restricted = lid_model.restrict(&probs, &cands);
                if let Some((top_lang, top_p)) = lid_model.top(&restricted, 1).into_iter().next() {
                    if top_p >= 0.65 {
                        registry.resolve_variant(top_lang, pref_variants)
                    } else {
                        registry.resolve_variant(last_detected_lang, pref_variants)
                    }
                } else {
                    registry.resolve_variant(last_detected_lang, pref_variants)
                }
            }
        } else {
            registry.resolve_variant(last_detected_lang, pref_variants)
        }
    } else {
        registry
            .normalize_lang(req_lang)
            .ok_or_else(|| format!("language '{req_lang}' is not installed"))?
    };

    let (model, exact_lang) = registry
        .model_for(&resolved_lang)
        .ok_or_else(|| format!("no loaded model for '{resolved_lang}'"))?;

    let mut tr = Transcription::new(model, &exact_lang, beam)?;
    if !hotwords.is_empty() {
        let refs: Vec<&str> = hotwords.iter().map(String::as_str).collect();
        tr.set_context_phrases(&refs, tinyasr::DEFAULT_CONTEXT_SCORE);
    }

    for chunk in pcm.chunks(80_000) {
        tr.push(chunk);
    }
    tr.finish();

    let mut all_words = Vec::<Word>::new();
    for piece in tr {
        all_words.extend(piece);
    }
    let text = apply_replacements_with(&join_words(&all_words), replacements);
    let ms = t0.elapsed().as_millis();
    Ok((text, exact_lang, ms))
}

fn handle_start(eng: &mut Engine) -> String {
    if eng.recording.is_some() {
        return "ALREADY_RECORDING\n".to_string();
    }
    if eng.transcribing {
        return "BUSY transcribing\n".to_string();
    }
    play_sound(&eng.sounds.start, eng.cfg.sounds);
    match Recording::start(
        &eng.cfg,
        eng.last_detected_lang.clone(),
        eng.hotwords.clone(),
        eng.replacements.clone(),
        Arc::clone(&eng.registry),
        eng.lid.clone(),
        eng.broadcaster.clone(),
    ) {
        Ok(rec) => {
            eng.recording = Some(rec);
            eng.phase = "recording".to_string();
            eng.broadcast_state();
            if !eng.broadcaster.has_clients() || eng.cfg.indicator == "off" {
                notify("🎙 TinyASR", &format!("Listening — {}", lang_label(&eng.cfg.lang)), 30_000);
            }
            "OK recording\n".to_string()
        }
        Err(e) => {
            eng.phase = "error".to_string();
            eng.broadcast_state();
            notify("TinyASR Error", &e, 4000);
            eng.phase = "idle".to_string();
            format!("ERR {e}\n")
        }
    }
}

fn handle_stop(engine_arc: &Arc<Mutex<Engine>>) -> String {
    let (rec, cfg, registry, lid, hotwords, replacements, last_det, sounds, broadcaster) = {
        let mut eng = engine_arc.lock().unwrap();
        let Some(rec) = eng.recording.take() else {
            return "NOT_RECORDING\n".to_string();
        };
        eng.transcribing = true;
        eng.phase = "transcribing".to_string();
        eng.broadcast_state();
        (
            rec,
            eng.cfg.clone(),
            Arc::clone(&eng.registry),
            eng.lid.clone(),
            eng.hotwords.clone(),
            eng.replacements.clone(),
            eng.last_detected_lang.clone(),
            eng.sounds.clone(),
            eng.broadcaster.clone(),
        )
    };

    let eng_bg = Arc::clone(engine_arc);
    thread::spawn(move || {
        let (pcm, dur) = rec.stop(true);
        play_sound(&sounds.stop, cfg.sounds);

        if pcm.len() < 2400 {
            let mut eng = eng_bg.lock().unwrap();
            eng.transcribing = false;
            eng.phase = "idle".to_string();
            eng.broadcast_state();
            if !broadcaster.has_clients() {
                notify("TinyASR", "Recording too short", 1500);
            }
            return;
        }

        let pref_variants = cfg.preferred_variants();
        match run_transcription_job(
            &registry,
            lid.as_deref(),
            &pcm,
            &cfg.lang,
            &pref_variants,
            &last_det,
            cfg.beam,
            &hotwords,
            &replacements,
        ) {
            Ok((text, lang, ms)) => {
                if text.is_empty() {
                    let mut eng = eng_bg.lock().unwrap();
                    eng.transcribing = false;
                    eng.phase = "idle".to_string();
                    eng.broadcast_state();
                    if !broadcaster.has_clients() {
                        notify("TinyASR", "No speech detected", 1800);
                    }
                    return;
                }

                if let Err(e) = copy_and_paste(&text, cfg.auto_paste, cfg.restore_clipboard) {
                    let mut eng = eng_bg.lock().unwrap();
                    eng.transcribing = false;
                    eng.phase = "idle".to_string();
                    eng.broadcast_state();
                    notify("TinyASR Paste Error", &e, 4000);
                    return;
                }

                let dur_s = dur.as_secs_f32();
                if cfg.history_enabled {
                    append_history(&lang, dur_s, ms, &text);
                }

                {
                    let mut eng = eng_bg.lock().unwrap();
                    eng.transcribing = false;
                    eng.last_text = text.clone();
                    eng.last_lang = lang.clone();
                    eng.last_detected_lang = lang.clone();
                    eng.last_ms = ms;
                    eng.last_dur = dur_s;
                    eng.phase = "done".to_string();
                    eng.broadcast_state();
                    eng.phase = "idle".to_string();
                }

                if !broadcaster.has_clients() || cfg.indicator == "off" {
                    let preview: String = text.chars().take(90).collect();
                    let suffix = if text.chars().count() > 90 { "…" } else { "" };
                    notify(
                        &format!("✓ TinyASR ({}, {:.1}s → {} ms)", lang, dur_s, ms),
                        &format!("{preview}{suffix}"),
                        2600,
                    );
                }
            }
            Err(e) => {
                let mut eng = eng_bg.lock().unwrap();
                eng.transcribing = false;
                eng.phase = "idle".to_string();
                eng.broadcast_state();
                notify("TinyASR Error", &e, 4000);
            }
        }
    });

    "OK transcribing\n".to_string()
}

fn handle_cancel(eng: &mut Engine) -> String {
    if let Some(rec) = eng.recording.take() {
        let _ = rec.stop(false);
        play_sound(&eng.sounds.cancel, eng.cfg.sounds);
        eng.phase = "idle".to_string();
        eng.broadcast_state();
        if !eng.broadcaster.has_clients() {
            notify("TinyASR", "Cancelled", 1500);
        }
        "OK cancelled\n".to_string()
    } else {
        "NOT_RECORDING\n".to_string()
    }
}

fn handle_command(engine_arc: &Arc<Mutex<Engine>>, line: &str) -> String {
    let trimmed = line.trim();
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(&cmd) = parts.first() else {
        return "ERR empty command\n".to_string();
    };

    match cmd {
        "start" => handle_start(&mut engine_arc.lock().unwrap()),
        "stop" => handle_stop(engine_arc),
        "toggle" => {
            let is_rec = engine_arc.lock().unwrap().recording.is_some();
            if is_rec {
                handle_stop(engine_arc)
            } else {
                handle_start(&mut engine_arc.lock().unwrap())
            }
        }
        "cancel" => handle_cancel(&mut engine_arc.lock().unwrap()),
        "state-json" => format!("{}\n", engine_arc.lock().unwrap().state_json()),
        "langs" => format!("{}\n", engine_arc.lock().unwrap().registry.langs_json()),
        "mics" => format!("{}\n", list_mics_json()),
        "lang" => {
            let mut eng = engine_arc.lock().unwrap();
            if parts.len() == 1 {
                return format!(
                    "OK lang={} ({}) ar_dialect={} ({})\n",
                    eng.cfg.lang,
                    lang_label(&eng.cfg.lang),
                    eng.cfg.ar_dialect,
                    lang_label(&eng.cfg.ar_dialect)
                );
            }
            let arg = parts[1];
            let next = if arg.eq_ignore_ascii_case("cycle") {
                let mut cycle: Vec<String> = vec!["auto".to_string()];
                for c in &eng.registry.available_langs {
                    if cycle.len() < 8 {
                        cycle.push(c.clone());
                    }
                }
                let idx = cycle
                    .iter()
                    .position(|c| c == &eng.cfg.lang)
                    .map(|i| (i + 1) % cycle.len())
                    .unwrap_or(0);
                cycle[idx].clone()
            } else if let Some(norm) = eng.registry.normalize_lang(arg) {
                norm
            } else {
                return format!("ERR language '{arg}' is not installed\n");
            };
            eng.cfg.lang = next.clone();
            if next.starts_with("ar") {
                eng.cfg.ar_dialect = next.clone();
            }
            eng.cfg.save();
            eng.broadcast_state();
            let desc = format!("{} [{}]", lang_label(&next), next);
            notify("🌐 TinyASR Language", &desc, 1800);
            format!("OK lang={next} ({desc})\n")
        }
        "beam" => {
            let mut eng = engine_arc.lock().unwrap();
            if parts.len() == 1 {
                return format!("OK beam={}\n", eng.cfg.beam);
            }
            match parts[1].parse::<usize>() {
                Ok(b) if (1..=8).contains(&b) => {
                    eng.cfg.beam = b;
                    eng.cfg.save();
                    eng.broadcast_state();
                    format!("OK beam={b}\n")
                }
                _ => "ERR beam must be 1..8\n".to_string(),
            }
        }
        "set" => {
            let mut eng = engine_arc.lock().unwrap();
            if parts.len() < 3 {
                return "ERR usage: set <key> <value>\n".to_string();
            }
            let key = parts[1];
            let val = trimmed
                .split_once(key)
                .map(|(_, r)| r.trim())
                .unwrap_or(parts[2]);
            match key {
                "indicator" if matches!(val, "both" | "pill" | "edgeGlow" | "off") => {
                    eng.cfg.indicator = val.to_string();
                }
                "glow_color"
                    if matches!(
                        val,
                        "aurora" | "theme" | "ocean" | "emerald" | "violet" | "amber"
                    ) =>
                {
                    eng.cfg.glow_color = val.to_string();
                }
                "live_preview" => match parse_bool(val) {
                    Some(b) => eng.cfg.live_preview = b,
                    None => return "ERR boolean expected\n".to_string(),
                },
                "sounds" => match parse_bool(val) {
                    Some(b) => eng.cfg.sounds = b,
                    None => return "ERR boolean expected\n".to_string(),
                },
                "duck" => match parse_bool(val) {
                    Some(b) => eng.cfg.duck = b,
                    None => return "ERR boolean expected\n".to_string(),
                },
                "auto_paste" => match parse_bool(val) {
                    Some(b) => eng.cfg.auto_paste = b,
                    None => return "ERR boolean expected\n".to_string(),
                },
                "restore_clipboard" => match parse_bool(val) {
                    Some(b) => eng.cfg.restore_clipboard = b,
                    None => return "ERR boolean expected\n".to_string(),
                },
                "history_enabled" => match parse_bool(val) {
                    Some(b) => eng.cfg.history_enabled = b,
                    None => return "ERR boolean expected\n".to_string(),
                },
                "mic" => {
                    eng.cfg.mic = if val.is_empty() {
                        "@DEFAULT_SOURCE@".to_string()
                    } else {
                        val.to_string()
                    };
                }
                "beam" => match val.parse::<usize>() {
                    Ok(b) if (1..=8).contains(&b) => eng.cfg.beam = b,
                    _ => return "ERR beam must be 1..8\n".to_string(),
                },
                _ => return format!("ERR unknown setting '{key}'\n"),
            }
            eng.cfg.save();
            eng.broadcast_state();
            format!("OK {key}={val}\n")
        }
        "paste" => {
            let mut eng = engine_arc.lock().unwrap();
            if parts.len() == 1 {
                return format!("OK auto_paste={}\n", eng.cfg.auto_paste);
            }
            match parse_bool(parts[1]) {
                Some(b) => {
                    eng.cfg.auto_paste = b;
                    eng.cfg.save();
                    eng.broadcast_state();
                    format!("OK auto_paste={b}\n")
                }
                None => "ERR use paste on|off\n".to_string(),
            }
        }
        "vocab" => {
            let mut eng = engine_arc.lock().unwrap();
            let sub = parts.get(1).copied().unwrap_or("list");
            match sub {
                "list" => {
                    let items: Vec<String> = eng
                        .hotwords
                        .iter()
                        .map(|w| format!("\"{}\"", json_escape(w)))
                        .collect();
                    format!("[{}]\n", items.join(","))
                }
                "add" => {
                    let raw = trimmed.split_once("add").map(|(_, r)| r).unwrap_or("");
                    let phrase = sanitize_single_line(raw);
                    if phrase.is_empty() {
                        return "ERR usage: vocab add <phrase>\n".to_string();
                    }
                    if !eng.hotwords.iter().any(|w| w.eq_ignore_ascii_case(&phrase)) {
                        eng.hotwords.push(phrase.clone());
                        save_hotwords(&eng.hotwords);
                        eng.broadcast_state();
                    }
                    format!("OK added '{phrase}'\n")
                }
                "remove" => {
                    let raw = trimmed.split_once("remove").map(|(_, r)| r).unwrap_or("");
                    let phrase = sanitize_single_line(raw);
                    eng.hotwords.retain(|w| !w.eq_ignore_ascii_case(&phrase));
                    save_hotwords(&eng.hotwords);
                    eng.broadcast_state();
                    format!("OK removed '{phrase}'\n")
                }
                _ => "ERR usage: vocab <list|add|remove> [phrase]\n".to_string(),
            }
        }
        "replace" => {
            let mut eng = engine_arc.lock().unwrap();
            let sub = parts.get(1).copied().unwrap_or("list");
            match sub {
                "list" => {
                    let items: Vec<String> = eng
                        .replacements
                        .iter()
                        .map(|(f, t)| {
                            format!(
                                "{{\"from\":\"{}\",\"to\":\"{}\"}}",
                                json_escape(f),
                                json_escape(t)
                            )
                        })
                        .collect();
                    format!("[{}]\n", items.join(","))
                }
                "add" => {
                    let rest = trimmed.split_once("add").map(|(_, r)| r.trim()).unwrap_or("");
                    let pair = rest
                        .split_once("=>")
                        .or_else(|| rest.split_once('\t'))
                        .or_else(|| rest.split_once(' '));
                    let Some((f_raw, t_raw)) = pair else {
                        return "ERR usage: replace add <from> => <to>\n".to_string();
                    };
                    let f = sanitize_single_line(f_raw);
                    let t = sanitize_single_line(t_raw);
                    if f.is_empty() {
                        return "ERR empty source phrase\n".to_string();
                    }
                    eng.replacements.retain(|(ef, _)| !ef.eq_ignore_ascii_case(&f));
                    eng.replacements.push((f.clone(), t.clone()));
                    save_replacements(&eng.replacements);
                    eng.broadcast_state();
                    format!("OK replace '{f}' => '{t}'\n")
                }
                "remove" => {
                    let raw = trimmed.split_once("remove").map(|(_, r)| r).unwrap_or("");
                    let phrase = sanitize_single_line(raw);
                    eng.replacements
                        .retain(|(ef, _)| !ef.eq_ignore_ascii_case(&phrase));
                    save_replacements(&eng.replacements);
                    eng.broadcast_state();
                    format!("OK removed '{phrase}'\n")
                }
                _ => "ERR usage: replace <list|add|remove>\n".to_string(),
            }
        }
        "history" => {
            let sub = parts.get(1).copied().unwrap_or("list");
            match sub {
                "list" => {
                    let limit = parts
                        .get(2)
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(20)
                        .min(60);
                    format!("{}\n", read_history_json(limit))
                }
                "clear" => {
                    let _ = fs::remove_file(history_path());
                    engine_arc.lock().unwrap().broadcast_state();
                    "OK cleared\n".to_string()
                }
                _ => "ERR usage: history <list [N]|clear>\n".to_string(),
            }
        }
        "transcribe" => {
            let rest = trimmed
                .strip_prefix("transcribe")
                .map(str::trim)
                .unwrap_or("");
            let Some((lang_tok, path)) = rest.split_once(' ') else {
                return "ERR usage: transcribe <audio_path> [lang]\n".to_string();
            };
            let path = path.trim();
            let (reg, lid, cfg, last_det, hw, rep) = {
                let eng = engine_arc.lock().unwrap();
                (
                    Arc::clone(&eng.registry),
                    eng.lid.clone(),
                    eng.cfg.clone(),
                    eng.last_detected_lang.clone(),
                    eng.hotwords.clone(),
                    eng.replacements.clone(),
                )
            };
            let req = if lang_tok == "-" { &cfg.lang } else { lang_tok };
            let pref = cfg.preferred_variants();
            match decode_audio_ffmpeg(path) {
                Ok(pcm) => match run_transcription_job(
                    &reg,
                    lid.as_deref(),
                    &pcm,
                    req,
                    &pref,
                    &last_det,
                    cfg.beam,
                    &hw,
                    &rep,
                ) {
                    Ok((text, lang, ms)) => format!("OK [{lang}, {ms} ms] {text}\n"),
                    Err(e) => format!("ERR {e}\n"),
                },
                Err(e) => format!("ERR {e}\n"),
            }
        }
        "status" => {
            let eng = engine_arc.lock().unwrap();
            format!(
                "OK recording={} transcribing={} lang={} ({}) beam={} indicator={} glow={} live_preview={} sounds={} duck={} auto_paste={} restore_clipboard={} history={} mic={} threads={} packs={}\n",
                eng.recording.is_some(),
                eng.transcribing,
                eng.cfg.lang,
                lang_label(&eng.cfg.lang),
                eng.cfg.beam,
                eng.cfg.indicator,
                eng.cfg.glow_color,
                eng.cfg.live_preview,
                eng.cfg.sounds,
                eng.cfg.duck,
                eng.cfg.auto_paste,
                eng.cfg.restore_clipboard,
                eng.cfg.history_enabled,
                eng.cfg.mic,
                eng.threads,
                eng.registry.models.len()
            )
        }
        _ => format!("ERR unknown command '{cmd}'\n"),
    }
}

fn decode_audio_ffmpeg(path: &str) -> Result<Vec<f32>, String> {
    let out = Command::new("ffmpeg")
        .args([
            "-v", "error", "-i", path, "-ac", "1", "-ar", "16000", "-f", "f32le", "pipe:1",
        ])
        .output()
        .map_err(|e| format!("ffmpeg failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ffmpeg error: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let mut pcm = Vec::with_capacity(out.stdout.len() / 4);
    for chunk in out.stdout.chunks_exact(4) {
        pcm.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok(pcm)
}

fn run_daemon(args: &[String]) -> Result<(), String> {
    let mut models_dir = default_models_dir();
    let mut threads: usize = 4;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--models-dir" if i + 1 < args.len() => {
                models_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--threads" if i + 1 < args.len() => {
                threads = args[i + 1].parse().unwrap_or(4).max(1);
                i += 2;
            }
            _ => i += 1,
        }
    }

    let engine = Arc::new(Mutex::new(Engine::load(&models_dir, threads)?));

    let sock = socket_path();
    if sock.exists() {
        let _ = fs::remove_file(&sock);
    }
    let listener = UnixListener::bind(&sock)
        .map_err(|e| format!("cannot bind {}: {e}", sock.display()))?;
    eprintln!("[tinyasr-dictate] Listening on {}", sock.display());

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let eng_clone = Arc::clone(&engine);
        thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut line = String::new();
            {
                let mut reader = BufReader::new(&stream);
                if reader.read_line(&mut line).is_err() {
                    return;
                }
            }
            if line.trim() == "watch" {
                let _ = stream.set_read_timeout(None);
                let (broadcaster, init) = {
                    let eng = eng_clone.lock().unwrap();
                    (eng.broadcaster.clone(), eng.state_json())
                };
                broadcaster.add(stream, init);
                return;
            }
            let reply = handle_command(&eng_clone, &line);
            let mut s = stream;
            let _ = s.write_all(reply.as_bytes());
        });
    }
    Ok(())
}

fn run_watch() -> Result<(), String> {
    let sock = socket_path();
    let mut stream = UnixStream::connect(&sock).map_err(|e| format!("cannot connect ({e})"))?;
    stream
        .write_all(b"watch\n")
        .map_err(|e| format!("write error: {e}"))?;
    let reader = BufReader::new(stream);
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in reader.lines() {
        let Ok(l) = line else { break };
        if writeln!(out, "{l}").is_err() {
            break;
        }
        let _ = out.flush();
    }
    Ok(())
}

fn send_command(cmd_line: &str) -> Result<String, String> {
    let sock = socket_path();
    let mut stream = UnixStream::connect(&sock).map_err(|e| {
        format!(
            "cannot connect to daemon at {} ({e}). Is tinyasr-dictate.service running?",
            sock.display()
        )
    })?;
    stream
        .write_all(format!("{cmd_line}\n").as_bytes())
        .map_err(|e| format!("write error: {e}"))?;
    let mut resp = String::new();
    stream
        .read_to_string(&mut resp)
        .map_err(|e| format!("read error: {e}"))?;
    Ok(resp)
}

fn usage() {
    eprintln!(
        "Usage: tinyasr-dictate <command> [args]

Commands:
  daemon [--models-dir PATH] [--threads N]   Run resident CPU dictation daemon
  watch                                      Stream live JSON events (state/level/preview)
  start | stop | toggle | cancel             Control push-to-talk recording
  lang [code|auto|cycle]                     Show, set, or cycle language/dialect
  langs                                      List installed language codes (JSON)
  models <list|install|remove> [pack...]     Manage TinyASR language packs (75 languages)
  set <key> <value>                          Update setting (indicator, glow_color, live_preview, sounds, duck, auto_paste, restore_clipboard, history_enabled, mic, beam)
  beam [1..8]                                Show or set beam width (default: 4)
  mics                                       List available PipeWire microphones (JSON)
  vocab <list|add|remove> [phrase]           Manage hotword vocabulary
  replace <list|add|remove> [...]            Manage find-and-replace rules (from => to)
  history <list [N]|clear>                   View or clear dictation history (JSON)
  copy <text...>                             Copy text directly to Wayland clipboard (preserves newlines)
  transcribe <audio_file> [lang]             Transcribe an audio file via daemon
  state-json | status                        Show daemon state"
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        usage();
        std::process::exit(1);
    };

    if cmd == "daemon" {
        if let Err(e) = run_daemon(&args[1..]) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if cmd == "watch" {
        if let Err(e) = run_watch() {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if cmd == "models" {
        if let Err(e) = run_models_cli(&args[1..]) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if cmd == "copy" {
        let txt = args[1..].join(" ");
        if txt.is_empty() {
            eprintln!("error: empty text");
            std::process::exit(1);
        }
        if let Err(e) = wl_copy_text(&txt) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        println!("OK copied");
        return;
    }

    if cmd == "-h" || cmd == "--help" || cmd == "help" {
        usage();
        return;
    }

    let line = if cmd == "transcribe" && args.len() >= 2 {
        let path = &args[1];
        let lang = args.get(2).map(String::as_str).unwrap_or("-");
        format!("transcribe {lang} {path}")
    } else {
        args.join(" ")
    };

    match send_command(&line) {
        Ok(resp) => {
            print!("{resp}");
            if resp.starts_with("ERR ") {
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_escaping_handles_control_and_quotes() {
        assert_eq!(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
        assert_eq!(json_escape("أهلاً"), "أهلاً");
    }

    #[test]
    fn replacements_are_utf8_safe_and_case_insensitive_for_ascii() {
        let rules = vec![
            ("tiny a s r".to_string(), "TinyASR".to_string()),
            ("مرحبا".to_string(), "أهلاً".to_string()),
        ];
        assert_eq!(
            apply_replacements_with("Hello Tiny A S R — مرحبا!", &rules),
            "Hello TinyASR — أهلاً!"
        );
        // Unicode Turkish İ / German ß where lowercasing changes byte length must never panic
        assert_eq!(
            apply_replacements_with("İstanbul Straße tiny a s r", &rules),
            "İstanbul Straße TinyASR"
        );
    }

    #[test]
    fn single_line_sanitizes_newlines() {
        assert_eq!(sanitize_single_line("foo\nbar\tbaz\r"), "foo bar baz");
    }

    #[test]
    fn pack_allowlist_blocks_traversal() {
        assert!(is_valid_pack("en-ru-uk"));
        assert!(is_valid_pack("ar"));
        assert!(!is_valid_pack("../etc/passwd"));
        assert!(!is_valid_pack("en-ru-uk;rm -rf /"));
    }

    #[test]
    fn join_words_respects_join_and_newlines() {
        let ws = vec![
            Word { text: "Hello,".into(), start: 0.0, end: 0.5, join: false },
            Word { text: "world!".into(), start: 0.5, end: 1.0, join: false },
            Word { text: "\n\n".into(), start: 1.0, end: 1.0, join: false },
            Word { text: "Next".into(), start: 1.1, end: 1.4, join: false },
        ];
        assert_eq!(join_words(&ws), "Hello, world!\n\nNext");
    }
}
