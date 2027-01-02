use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tinyasr::{Event, Models, Options, Session, Transcription, Word};

mod extras;

// Immutable Hugging Face commit for TelegramMessenger/TinyASR models (never a mutable branch).
const HF_MODELS_COMMIT: &str = "0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239";
const HF_MODELS_BASE: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239/models/";

// Hard safety caps against oversized transfers, decompression bombs, and memory exhaustion.
const MAX_COMPRESSED_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB max download (largest pack is ~40 MiB)
const MAX_DECOMPRESSED_BYTES: u64 = 96 * 1024 * 1024; // 96 MiB max unpacked output
const MAX_STDIN_COPY_BYTES: u64 = 1024 * 1024; // 1 MiB max clipboard stdin payload
const MAX_AUDIO_PCM_BYTES: u64 = 128 * 1024 * 1024; // 128 MiB max ffmpeg PCM decode (~35 min @ 16kHz f32)
const MAX_RECORDING_SAMPLES: usize = 16000 * 60 * 10; // 10 min max single live dictation (~38 MiB)
const MAX_IPC_LINE_BYTES: u64 = 16 * 1024; // 16 KiB max single IPC request line
const MAX_VOCAB_ENTRIES: usize = 200;
const MAX_REPLACE_ENTRIES: usize = 200;
const MAX_PHRASE_CHARS: usize = 128;

#[derive(Clone, Copy)]
struct PinnedAsset {
    filename: &'static str,
    gz_size: u64,
    gz_sha256: &'static str,
}

#[derive(Clone, Copy)]
struct OfficialPack {
    name: &'static str,
    desc: &'static str,
    gz_size: u64,
    gz_sha256: &'static str,
}

const OFFICIAL_CORE_FILES: &[PinnedAsset] = &[
    PinnedAsset {
        filename: "silero_vad.onnx",
        gz_size: 1_936_861,
        gz_sha256: "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
    },
    PinnedAsset {
        filename: "tinylid.bin",
        gz_size: 3_877_996,
        gz_sha256: "40237963d6012b31ac8a62a3efe887f0a1a1a07ed6dd99bf0b3e48b739029876",
    },
    PinnedAsset {
        filename: "tinypar.tpar",
        gz_size: 714_826,
        gz_sha256: "cc84c450dd4e4fd84932e09f1e4154cced22ce2026a2e949d26ceeca072a4d50",
    },
];

// Official TinyASR runtime model packs pinned to HF_MODELS_COMMIT with LFS SHA-256 digests.
const OFFICIAL_PACKS: &[OfficialPack] = &[
    OfficialPack { name: "en-ru-uk", desc: "English, Russian, Ukrainian (~33 MB)", gz_size: 33_400_935, gz_sha256: "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53" },
    OfficialPack { name: "ar", desc: "Arabic MSA + 11 Dialects (~31 MB)", gz_size: 31_288_180, gz_sha256: "ab77dcb6a17fd2b4b0d0ecf1534f6b1147ab28dbabcd6e5a4c4340bdd5eeb4e3" },
    OfficialPack { name: "en-es-it-pt", desc: "Spanish, Italian, Portuguese (~32 MB)", gz_size: 32_201_841, gz_sha256: "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20" },
    OfficialPack { name: "fr-de", desc: "French, German (~32 MB)", gz_size: 32_274_593, gz_sha256: "bad824503ae2250abab9004e36e863746e540209e01200a2294314e185a6b226" },
    OfficialPack { name: "zh", desc: "Chinese Simplified & Traditional (~37 MB)", gz_size: 37_248_428, gz_sha256: "533cd1ccf30fc6f4e0308dfa81f80f0323bacc51a927c1850a24e7a8e176bb59" },
    OfficialPack { name: "ja", desc: "Japanese (~39 MB)", gz_size: 38_764_152, gz_sha256: "a45ae9ceefd835f445129186d305162ee40a2c7603b2c8bd762e4a51cbb303d7" },
    OfficialPack { name: "ko", desc: "Korean (~38 MB)", gz_size: 37_771_646, gz_sha256: "90628502ceb88b0d06f7d47a0d01f2a2c5be7ff5df940050c8a58837396a24f0" },
    OfficialPack { name: "hi-mr-ur", desc: "Hindi, Marathi, Urdu (~32 MB)", gz_size: 31_845_582, gz_sha256: "e3e961db0dfb0fc7508b70015280a1e7aae97d5a458840ca08b7d475e59a94ed" },
    OfficialPack { name: "tr-az", desc: "Turkish, Azerbaijani (~31 MB)", gz_size: 31_313_496, gz_sha256: "8c24de3262e4615cb0734a32be7ebf9e48eaddf60d9a9bfd4f95d16bb0691a78" },
    OfficialPack { name: "fa", desc: "Persian (~36 MB)", gz_size: 35_815_690, gz_sha256: "88dce8f9af55e337f325834222808017fe5764a35e5a8ac52375b4779808e71f" },
    OfficialPack { name: "en-fa", desc: "English, Persian (~30 MB)", gz_size: 30_111_631, gz_sha256: "026ec5da9f9eede7619f2c18e1fe2766a389dd6368f998572d2edc7cb9e36411" },
    OfficialPack { name: "he", desc: "Hebrew (~38 MB)", gz_size: 37_799_563, gz_sha256: "dcda824d137c690816796803af6dfccaab82beb3a1d9387e446803b12aa2d365" },
    OfficialPack { name: "id-ms", desc: "Indonesian, Malay (~31 MB)", gz_size: 31_307_736, gz_sha256: "5f4dc3a9a59b4ffbac3dfcef3cbd487c1859cb3967f38c1400e7a85230ae7eac" },
    OfficialPack { name: "vi", desc: "Vietnamese (~37 MB)", gz_size: 36_794_068, gz_sha256: "57435cb0ccc03aabd571b15fe550dcb5474f7abc75d4e7f541aaa7d5cf6d25fe" },
    OfficialPack { name: "pl-cs-sk", desc: "Polish, Czech, Slovak (~32 MB)", gz_size: 31_813_763, gz_sha256: "66ecf9a7b787e9dc77e8b1eb56357e38f309101ea8c531825b34961f8da891fd" },
    OfficialPack { name: "nl-sv-no-da-is-af", desc: "Dutch, Swedish, Norwegian, Danish, Icelandic, Afrikaans (~38 MB)", gz_size: 38_278_216, gz_sha256: "f3953e13b986071c11fc333ae6d9ca973fc0a67e9364fb5203e4ac7082e8d234" },
    OfficialPack { name: "bg-sr-hr-bs-sl-mk", desc: "Bulgarian, Serbian, Croatian, Bosnian, Slovenian, Macedonian (~37 MB)", gz_size: 36_792_910, gz_sha256: "5a0818f88129b4ca15a6e5684901329a056661d9b8b8025d69ac8bb242d9d189" },
    OfficialPack { name: "ro-sq", desc: "Romanian, Albanian (~37 MB)", gz_size: 36_809_390, gz_sha256: "3ded1e7a2330cf38ebabbf1521d90f91ab6f3c32fbf01be009910fc190546d91" },
    OfficialPack { name: "el", desc: "Greek (~36 MB)", gz_size: 35_845_004, gz_sha256: "d3f8672c1908d2bcc34c92ee33b32ea89deea0c0e94559b923d5b4a7f3cc2361" },
    OfficialPack { name: "hu-fi-et", desc: "Hungarian, Finnish, Estonian (~38 MB)", gz_size: 37_774_766, gz_sha256: "1a9748a89206e1dd0d34111d36e9c26e6ce81118da9258287601adcaaebca353" },
    OfficialPack { name: "lt-lv", desc: "Lithuanian, Latvian (~37 MB)", gz_size: 36_807_639, gz_sha256: "908d833e27a77289c20ff114b9567e45836d33eb7b79af037df649906b7d6991" },
    OfficialPack { name: "ka-hy", desc: "Georgian, Armenian (~37 MB)", gz_size: 36_813_389, gz_sha256: "28977ea8f4dae34968e1bc8f717dc8c34773fdbad97e5991c4fa369e22e5d73b" },
    OfficialPack { name: "kk-ky", desc: "Kazakh, Kyrgyz (~38 MB)", gz_size: 37_766_858, gz_sha256: "9af0bc3bb49824d7c5e02a9f81118b19d5d8984af75479a8ab18e8e0ccc7bd12" },
    OfficialPack { name: "uz", desc: "Uzbek (~34 MB)", gz_size: 34_192_838, gz_sha256: "28593eb4d94907077162a508c3953913e25ee1ae7e1c49888812e86e4a955546" },
    OfficialPack { name: "th-lo", desc: "Thai, Lao (~37 MB)", gz_size: 36_804_870, gz_sha256: "0293cfe94a3a344c308365e348570427d6436f7bcc737da961d69eedc4c2b7d8" },
    OfficialPack { name: "ta-te-kn-ml", desc: "Tamil, Telugu, Kannada, Malayalam (~39 MB)", gz_size: 38_749_394, gz_sha256: "650a602c38c3472f0edc7aed79419fa059dc1b8887dc2e49e2333503add04853" },
    OfficialPack { name: "gu-bn-pa-si-or-as", desc: "Gujarati, Bengali, Punjabi, Sinhala, Odia, Assamese (~38 MB)", gz_size: 38_290_793, gz_sha256: "5199fb8981ed019731d7baa1b078043607814b9c10ee76f0ef741a4583d9c83d" },
    OfficialPack { name: "bn", desc: "Bengali (~36 MB)", gz_size: 35_834_382, gz_sha256: "acf676cdf33b97072f83224a5af7af105f1a4d86d7e448b6a4afc5d387cba791" },
    OfficialPack { name: "yue", desc: "Cantonese (~40 MB)", gz_size: 39_728_127, gz_sha256: "8e7cce5aed5c546930259bb7f0eb5073b72194c2a403775b5b30e00c32fec29e" },
    OfficialPack { name: "ku", desc: "Kurdish Kurmanji & Sorani (~37 MB)", gz_size: 36_787_158, gz_sha256: "142e1985f19571e75761fecd7d40d27d67f6c21090e4245cdebbb28205b08ae8" },
    OfficialPack { name: "am", desc: "Amharic (~37 MB)", gz_size: 36_730_123, gz_sha256: "51a75b6df8bdc1b1d220015c5a9849499dfe63b8e1c59b7e9d4fa5777f6bb827" },
    OfficialPack { name: "be", desc: "Belarusian (~37 MB)", gz_size: 36_771_925, gz_sha256: "550c75a2e67f7d9a8f9a294a30d174ea3d4e6823035ce7905581f034c406f744" },
    OfficialPack { name: "en-km", desc: "Khmer (~30 MB)", gz_size: 30_127_841, gz_sha256: "3c967ecf85208ef859f8610084df306b844f01a82f072aeda1413f960774d590" },
    OfficialPack { name: "mn", desc: "Mongolian (~37 MB)", gz_size: 36_715_471, gz_sha256: "4ad0c074a4996f2e7de27a96504b5967fb53dc218b1c701c7c7b34d87f50f295" },
    OfficialPack { name: "my", desc: "Burmese (~36 MB)", gz_size: 35_838_550, gz_sha256: "d0deec7b8c745e5f66424c3b98e745d300b0c5f881372a040216dfcbdffda7ce" },
    OfficialPack { name: "tg", desc: "Tajik (~37 MB)", gz_size: 36_742_394, gz_sha256: "362f72d70df36b7c7dfeb78b440165d2c3035468dcb39eed0997aa371ebe2f69" },
    OfficialPack { name: "tk", desc: "Turkmen (~37 MB)", gz_size: 36_778_359, gz_sha256: "17c8a03f92f6a80f3d20536fea81b685b8fe801f7b2226c767cf0f27fb27c967" },
    OfficialPack { name: "tt-ba", desc: "Tatar, Bashkir (~38 MB)", gz_size: 37_754_681, gz_sha256: "3417ec872ce7cd9fff0935534a01d788d05b66d5c3e1b6c84f2b46d020442052" },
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
    s.replace(['\r', '\n', '\t'], " ")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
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

fn current_euid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid() has no preconditions and cannot fail on POSIX systems.
    unsafe { geteuid() }
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlink directory {}", path.display()));
        }
        if !meta.file_type().is_dir() {
            return Err(format!("refusing non-directory {}", path.display()));
        }
        if meta.uid() != current_euid() {
            return Err(format!(
                "refusing directory {} owned by another user",
                path.display()
            ));
        }
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() || meta.uid() != current_euid() {
        return Err(format!(
            "refusing unsafe directory {} after create",
            path.display()
        ));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("cannot chmod 0700 {}: {e}", path.display()))?;
    Ok(())
}

fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to overwrite symlink {}", path.display()));
        }
    }
    let tmp_name = format!(
        ".{}.{}.{}.tmp",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let tmp_path = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(tmp_name);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|e| format!("cannot create temp file {}: {e}", tmp_path.display()))?;
    if let Err(e) = f.write_all(bytes).and_then(|_| f.flush()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("cannot write {}: {e}", tmp_path.display()));
    }
    drop(f);
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("cannot replace {}: {e}", path.display())
    })
}

fn runtime_dir() -> PathBuf {
    if let Ok(dir) = env::var("XDG_RUNTIME_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            let d = PathBuf::from(home).join(".cache/tinyasr-dictate-run");
            let _ = ensure_private_dir(&d);
            return d;
        }
    }
    let d = env::temp_dir().join(format!("tinyasr-dictate-run-{}", std::process::id()));
    let _ = ensure_private_dir(&d);
    d
}

fn socket_path() -> PathBuf {
    runtime_dir().join("tinyasr-dictate.sock")
}

fn config_dir() -> PathBuf {
    if let Ok(dir) = env::var("XDG_CONFIG_HOME") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir).join("tinyasr-dictate");
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".config/tinyasr-dictate");
        }
    }
    runtime_dir().join("config")
}

fn data_dir() -> PathBuf {
    if let Ok(dir) = env::var("XDG_DATA_HOME") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir).join("tinyasr-dictate");
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".local/share/tinyasr-dictate");
        }
    }
    runtime_dir().join("data")
}

fn is_valid_mic_name(name: &str) -> bool {
    if name == "@DEFAULT_SOURCE@" {
        return true;
    }
    !name.is_empty()
        && name.len() <= 256
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'\'' && b != b'"' && b != b'\\' && b != b';')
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
    fn load(models_dir: &Path, threads: usize) -> Result<(Self, Vec<u8>), String> {
        let vad_core = find_official_core("silero_vad.onnx")
            .ok_or_else(|| "internal error: missing pinned VAD metadata".to_string())?;
        let vad_gz_path = models_dir.join("silero_vad.onnx.gz");
        if !vad_gz_path.exists() {
            if models_dir.join("silero_vad.onnx").exists() {
                return Err(format!(
                    "unverified legacy VAD file found at {}. Run `tinyasr-dictate models sync` to replace with SHA-256-verified models.",
                    models_dir.display()
                ));
            }
            return Err(format!(
                "missing verified VAD model at {}. Run `tinyasr-dictate models sync` or install.sh first.",
                vad_gz_path.display()
            ));
        }
        let vad_bytes = load_verified_gz_bytes(&vad_gz_path, vad_core.gz_size, vad_core.gz_sha256)?;

        let para_bytes = if let Some(para_core) = find_official_core("tinypar.tpar") {
            let para_gz_path = models_dir.join("tinypar.tpar.gz");
            if para_gz_path.exists() {
                Some(load_verified_gz_bytes(
                    &para_gz_path,
                    para_core.gz_size,
                    para_core.gz_sha256,
                )?)
            } else {
                None
            }
        } else {
            None
        };

        let mut verified_packs: Vec<(&'static OfficialPack, PathBuf)> = Vec::new();
        let mut has_legacy_unverified_tzf = false;
        for entry in fs::read_dir(models_dir)
            .map_err(|e| format!("cannot read models dir {}: {e}", models_dir.display()))?
        {
            let Ok(de) = entry else { continue };
            let path = de.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(stem) = fname.strip_suffix(".tzf.gz") {
                if let Some(pack) = find_official_pack(stem) {
                    verified_packs.push((pack, path));
                } else {
                    eprintln!(
                        "[tinyasr-dictate] Ignoring unpinned model file: {}",
                        path.display()
                    );
                }
            } else if fname.ends_with(".tzf") {
                has_legacy_unverified_tzf = true;
            }
        }

        // Prioritize en-ru-uk first so English is preferred over secondary packs that also include en
        verified_packs.sort_by_key(|(pack, _)| match pack.name {
            "en-ru-uk" => (0, pack.name.to_string()),
            "ar" => (1, pack.name.to_string()),
            _ => (2, pack.name.to_string()),
        });

        if verified_packs.is_empty() {
            if has_legacy_unverified_tzf {
                return Err(format!(
                    "only unverified legacy .tzf files found in {}. Run `tinyasr-dictate models sync` to replace with SHA-256-verified models.",
                    models_dir.display()
                ));
            }
            return Err(format!(
                "no verified .tzf.gz speech models found in {}. Run `tinyasr-dictate models sync`.",
                models_dir.display()
            ));
        }

        let mut models = Vec::new();
        let mut lang_to_model = HashMap::new();
        let mut available_langs = Vec::new();
        let mut lid_candidates = Vec::new();

        for (pack, path) in verified_packs {
            let asr_bytes = load_verified_gz_bytes(&path, pack.gz_size, pack.gz_sha256)?;
            let mut m = Models::load(tinyasr::Files {
                asr: &asr_bytes,
                vad: &vad_bytes,
            })
            .map_err(|e| format!("load {}: {e}", path.display()))?;
            m.set_para(para_bytes.as_deref())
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

        Ok((
            Self {
                models,
                lang_to_model,
                available_langs,
                lid_candidates,
            },
            vad_bytes,
        ))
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

// ---------- Pure-Rust SHA-256 & Verified Bounded Model Downloader ----------

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            let j = i * 4;
            w[i] = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);
        let mut hex = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{word:08x}");
        }
        hex
    }
}

#[cfg(any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64"))]
const LINUX_O_NOFOLLOW: i32 = 0o400000;
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
const LINUX_O_NOFOLLOW: i32 = 0o100000;
#[cfg(not(any(
    target_arch = "x86_64",
    target_arch = "x86",
    target_arch = "riscv64",
    target_arch = "aarch64",
    target_arch = "arm"
)))]
const LINUX_O_NOFOLLOW: i32 = 0;

#[cfg(any(
    target_arch = "x86_64",
    target_arch = "x86",
    target_arch = "riscv64",
    target_arch = "aarch64",
    target_arch = "arm"
))]
const LINUX_O_NONBLOCK: i32 = 0o4000;
#[cfg(not(any(
    target_arch = "x86_64",
    target_arch = "x86",
    target_arch = "riscv64",
    target_arch = "aarch64",
    target_arch = "arm"
)))]
const LINUX_O_NONBLOCK: i32 = 0;

/// Open a `.gz` file ONCE (atomically refusing symlinks via O_NOFOLLOW), read bounded up to
/// `max_bytes`, and return its exact bytes alongside its SHA-256 digest so verification and
/// decompression operate on the exact same bytes with zero TOCTOU race window.
fn read_file_bounded_and_sha256(path: &Path, max_bytes: u64) -> Result<(Vec<u8>, String), String> {
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(LINUX_O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("cannot open {} for verification (symlinks refused): {e}", path.display()))?;
    let meta = f
        .metadata()
        .map_err(|e| format!("cannot stat {} for verification: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("model artifact {} is not a regular file", path.display()));
    }
    let mut out = Vec::with_capacity((meta.len().min(max_bytes)) as usize);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut total: u64 = 0;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("read error verifying {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(format!(
                "file {} exceeded hard cap of {max_bytes} bytes",
                path.display()
            ));
        }
        hasher.update(&buf[..n]);
        out.extend_from_slice(&buf[..n]);
    }
    Ok((out, hasher.finalize_hex()))
}

/// Read an already-verified in-memory `.gz` buffer and decompress it via `gzip -dc` over stdin/stdout
/// with a hard decompressed output cap (`max_out_bytes`). Never re-opens any file by path.
fn gunzip_verified_bytes(gz_bytes: &[u8], max_out_bytes: u64) -> Result<Vec<u8>, String> {
    let mut child = Command::new("gzip")
        .arg("-dc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("gzip spawn failed: {e}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "failed to capture gzip stdin".to_string())?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "failed to capture gzip stdout".to_string())?;

    let mut out = Vec::new();
    let copy_res: Result<u64, String> = thread::scope(|s| {
        let writer = s.spawn(move || {
            let _ = stdin.write_all(gz_bytes);
            let _ = stdin.flush();
            drop(stdin);
        });
        let res = copy_bounded_stream(&mut stdout, &mut out, max_out_bytes);
        if res.is_err() {
            let _ = child.kill();
        }
        let _ = writer.join();
        res
    });

    if let Err(e) = copy_res {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let dec = child.wait().map_err(|e| format!("gzip wait failed: {e}"))?;
    if !dec.success() {
        return Err(format!("gzip exited with {dec}"));
    }
    Ok(out)
}

fn copy_bounded_stream<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    max_bytes: u64,
) -> Result<u64, String> {
    let mut buf = [0u8; 65536];
    let mut total: u64 = 0;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("stream read error: {e}"))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(format!(
                "stream output exceeded hard cap of {max_bytes} bytes"
            ));
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| format!("stream write error: {e}"))?;
    }
    writer
        .flush()
        .map_err(|e| format!("stream flush error: {e}"))?;
    Ok(total)
}

fn find_official_core(filename: &str) -> Option<&'static PinnedAsset> {
    OFFICIAL_CORE_FILES.iter().find(|c| c.filename == filename)
}

fn find_official_pack(name: &str) -> Option<&'static OfficialPack> {
    OFFICIAL_PACKS.iter().find(|p| p.name == name)
}

fn is_valid_pack(name: &str) -> bool {
    find_official_pack(name).is_some()
}

/// Read an on-disk `.gz` artifact ONCE and verify its exact size and SHA-256 digest, returning
/// the verified compressed bytes.
fn read_verified_gz_bytes(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<Vec<u8>, String> {
    if expected_size > MAX_COMPRESSED_BYTES {
        return Err(format!(
            "asset {} exceeds max compressed cap",
            path.display()
        ));
    }
    let (gz_bytes, actual_sha) = read_file_bounded_and_sha256(path, MAX_COMPRESSED_BYTES)?;
    let actual_size = gz_bytes.len() as u64;
    if actual_size != expected_size {
        return Err(format!(
            "size mismatch for {}: expected {expected_size} bytes, got {actual_size}",
            path.display()
        ));
    }
    if actual_sha != expected_sha256 {
        return Err(format!(
            "SHA-256 mismatch for {}: expected {expected_sha256}, got {actual_sha}",
            path.display()
        ));
    }
    Ok(gz_bytes)
}

/// Independently verify an on-disk `.gz` model artifact against its pinned size and SHA-256 digest.
fn verify_pinned_gz(path: &Path, expected_size: u64, expected_sha256: &str) -> Result<(), String> {
    read_verified_gz_bytes(path, expected_size, expected_sha256).map(|_| ())
}

/// Open, SHA-256-verify, and decompress a `.gz` artifact from the EXACT same single bounded read
/// (zero TOCTOU window — `gzip` receives verified bytes over stdin, never re-opens a path).
fn load_verified_gz_bytes(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<Vec<u8>, String> {
    let gz_bytes = read_verified_gz_bytes(path, expected_size, expected_sha256)?;
    gunzip_verified_bytes(&gz_bytes, MAX_DECOMPRESSED_BYTES)
        .map_err(|e| format!("failed to decompress {}: {e}", path.display()))
}

/// Download a pinned `.gz` model artifact from HF_MODELS_COMMIT, read once into memory to verify
/// exact size & SHA-256 and bounded decompression, then atomically write the verified bytes to `<filename>.gz`.
fn download_verified_gz(
    filename: &str,
    gz_size: u64,
    gz_sha256: &str,
    dest_dir: &Path,
) -> Result<PathBuf, String> {
    if gz_size > MAX_COMPRESSED_BYTES {
        return Err(format!("asset {filename} exceeds max compressed cap"));
    }
    ensure_private_dir(dest_dir)?;
    let gz_name = format!("{filename}.gz");
    let url = format!("{HF_MODELS_BASE}{gz_name}");
    let unique_tmp = dest_dir.join(format!(
        ".{gz_name}.{}.{}.dl",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let gz_dest = dest_dir.join(&gz_name);
    // Pre-create exclusive 0600 file so curl cannot follow a pre-existing symlink.
    drop(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&unique_tmp)
            .map_err(|e| format!("cannot create download temp {}: {e}", unique_tmp.display()))?,
    );

    let max_filesize_arg = gz_size.min(MAX_COMPRESSED_BYTES).to_string();
    eprintln!(
        "[tinyasr-dictate] Downloading {gz_name} (pinned commit {}) ...",
        &HF_MODELS_COMMIT[..12]
    );
    let status = Command::new("curl")
        .args([
            "-fL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "--connect-timeout",
            "15",
            "--max-time",
            "300",
            "--max-filesize",
            &max_filesize_arg,
            "--progress-bar",
            "-o",
        ])
        .arg(&unique_tmp)
        .arg("--")
        .arg(&url)
        .status()
        .map_err(|e| {
            let _ = fs::remove_file(&unique_tmp);
            format!("curl failed: {e}")
        })?;
    if !status.success() {
        let _ = fs::remove_file(&unique_tmp);
        return Err(format!("failed to download {gz_name} (curl exit {status})"));
    }

    // Read once, verify exact size & SHA-256, then remove download temp immediately.
    let gz_bytes = match read_verified_gz_bytes(&unique_tmp, gz_size, gz_sha256) {
        Ok(b) => {
            let _ = fs::remove_file(&unique_tmp);
            b
        }
        Err(e) => {
            let _ = fs::remove_file(&unique_tmp);
            return Err(e);
        }
    };

    // Validate bounded decompression of the EXACT verified in-memory bytes before persisting.
    gunzip_verified_bytes(&gz_bytes, MAX_DECOMPRESSED_BYTES)
        .map_err(|e| format!("failed to validate gzip stream {gz_name}: {e}"))?;

    // Atomically write the verified in-memory bytes to the destination (zero TOCTOU).
    write_private_file_atomic(&gz_dest, &gz_bytes)?;
    Ok(gz_dest)
}

/// Verify an existing `.gz` artifact (never trusting filename alone); re-download if missing or invalid.
/// Also removes any legacy unverified unpacked file of the same name.
fn ensure_verified_gz(
    filename: &str,
    gz_size: u64,
    gz_sha256: &str,
    dest_dir: &Path,
) -> Result<bool, String> {
    let gz_path = dest_dir.join(format!("{filename}.gz"));
    let legacy_path = dest_dir.join(filename);
    let already_valid = if gz_path.exists() {
        match verify_pinned_gz(&gz_path, gz_size, gz_sha256) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("[tinyasr-dictate] Re-downloading invalid artifact ({e})");
                let _ = fs::remove_file(&gz_path);
                false
            }
        }
    } else {
        false
    };
    if !already_valid {
        download_verified_gz(filename, gz_size, gz_sha256, dest_dir)?;
    }
    if legacy_path.exists() {
        eprintln!(
            "[tinyasr-dictate] Removing unverified legacy model file {}",
            legacy_path.display()
        );
        let _ = fs::remove_file(&legacy_path);
    }
    Ok(!already_valid)
}

fn discover_existing_pack_names(dir: &Path) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let stem = fname
            .strip_suffix(".tzf.gz")
            .or_else(|| fname.strip_suffix(".tzf"));
        if let Some(s) = stem {
            if let Some(pack) = find_official_pack(s) {
                if !found.contains(&pack.name) {
                    found.push(pack.name);
                }
            }
        }
    }
    found.sort_by_key(|&name| match name {
        "en-ru-uk" => (0, name),
        "ar" => (1, name),
        _ => (2, name),
    });
    found
}

fn run_models_cli(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let dir = default_models_dir();
    match sub {
        "list" => {
            println!("Models directory: {}", dir.display());
            println!("Pinned commit:    {}", HF_MODELS_COMMIT);
            println!();
            for pack in OFFICIAL_PACKS {
                let gz_path = dir.join(format!("{}.tzf.gz", pack.name));
                let legacy_path = dir.join(format!("{}.tzf", pack.name));
                let mark = if gz_path.exists() {
                    "[installed]"
                } else if legacy_path.exists() {
                    "[legacy]   "
                } else {
                    "           "
                };
                println!("  {mark}  {:<20}  {}", pack.name, pack.desc);
            }
            println!("\nInstall a pack:  tinyasr-dictate models install <pack>");
            println!("Verify/migrate:  tinyasr-dictate models sync");
            println!("Check digests:   tinyasr-dictate models verify");
            println!("Remove a pack:   tinyasr-dictate models remove <pack>");
            Ok(())
        }
        "install" | "sync" => {
            let target_packs: Vec<String> = if sub == "sync" {
                let existing = discover_existing_pack_names(&dir);
                if existing.is_empty() {
                    vec!["en-ru-uk".to_string()]
                } else {
                    existing.into_iter().map(String::from).collect()
                }
            } else {
                if args.len() < 2 {
                    return Err(
                        "usage: tinyasr-dictate models install <pack> [pack2 ...]".to_string()
                    );
                }
                args[1..].iter().map(|s| s.trim().to_string()).collect()
            };

            for p in &target_packs {
                if !is_valid_pack(p) {
                    return Err(format!(
                        "unknown pack '{p}'. Run `tinyasr-dictate models list` to see official packs."
                    ));
                }
            }

            // Always verify (or replace) core support files via SHA-256 — never trust filenames alone.
            for &core in OFFICIAL_CORE_FILES {
                let downloaded =
                    ensure_verified_gz(core.filename, core.gz_size, core.gz_sha256, &dir)?;
                if downloaded {
                    println!("Verified and installed core asset: {}", core.filename);
                }
            }
            for p in &target_packs {
                let pack = find_official_pack(p).unwrap();
                let filename = format!("{}.tzf", pack.name);
                let downloaded =
                    ensure_verified_gz(&filename, pack.gz_size, pack.gz_sha256, &dir)?;
                if downloaded {
                    println!("Installed and verified: {p}");
                } else {
                    println!("Verified existing pack: {p}");
                }
            }
            println!("Restarting daemon if running...");
            let _ = Command::new("systemctl")
                .args(["--user", "try-restart", "tinyasr-dictate.service"])
                .status();
            Ok(())
        }
        "verify" => {
            let mut failures = Vec::new();
            for &core in OFFICIAL_CORE_FILES {
                let gz = dir.join(format!("{}.gz", core.filename));
                if !gz.exists() {
                    failures.push(format!("missing core asset {}", gz.display()));
                } else if let Err(e) = verify_pinned_gz(&gz, core.gz_size, core.gz_sha256) {
                    failures.push(e);
                } else {
                    println!("OK  {}.gz", core.filename);
                }
                let legacy = dir.join(core.filename);
                if legacy.exists() {
                    failures.push(format!(
                        "unverified legacy file present: {} (run `tinyasr-dictate models sync`)",
                        legacy.display()
                    ));
                }
            }
            let mut verified_pack_count = 0usize;
            for pack in OFFICIAL_PACKS {
                let gz = dir.join(format!("{}.tzf.gz", pack.name));
                if gz.exists() {
                    match verify_pinned_gz(&gz, pack.gz_size, pack.gz_sha256) {
                        Ok(()) => {
                            println!("OK  {}.tzf.gz", pack.name);
                            verified_pack_count += 1;
                        }
                        Err(e) => failures.push(e),
                    }
                }
                let legacy = dir.join(format!("{}.tzf", pack.name));
                if legacy.exists() {
                    failures.push(format!(
                        "unverified legacy file present: {} (run `tinyasr-dictate models sync`)",
                        legacy.display()
                    ));
                }
            }
            if verified_pack_count == 0 {
                failures.push(format!(
                    "no verified language packs found in {}",
                    dir.display()
                ));
            }
            if failures.is_empty() {
                println!(
                    "All {} installed pack(s) and core files match pinned commit {}.",
                    verified_pack_count, HF_MODELS_COMMIT
                );
                Ok(())
            } else {
                Err(failures.join("\n"))
            }
        }
        "remove" => {
            let Some(pack) = args.get(1) else {
                return Err("usage: tinyasr-dictate models remove <pack>".to_string());
            };
            let p = pack.trim();
            if !is_valid_pack(p) {
                return Err(format!("unknown pack '{p}'"));
            }
            let mut removed = false;
            for fname in [format!("{p}.tzf.gz"), format!("{p}.tzf")] {
                let path = dir.join(fname);
                if path.exists() {
                    fs::remove_file(&path)
                        .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
                    removed = true;
                }
            }
            if removed {
                println!("Removed: {p}");
                let _ = Command::new("systemctl")
                    .args(["--user", "try-restart", "tinyasr-dictate.service"])
                    .status();
            } else {
                println!("Not installed: {p}");
            }
            Ok(())
        }
        _ => Err("usage: tinyasr-dictate models <list|install|sync|verify|remove> [pack]".to_string()),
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
    let _ = write_private_file_atomic(path, &buf);
}

fn ensure_sounds(style: &str, volume: u8) -> SoundFiles {
    let dir = runtime_dir().join("tinyasr-sounds");
    let _ = ensure_private_dir(&dir);
    let start = dir.join("start.wav");
    let stop = dir.join("stop.wav");
    let cancel = dir.join("cancel.wav");

    write_wav_16k(&start, &extras::synth_chime_styled(style, volume, "start"));
    write_wav_16k(&stop, &extras::synth_chime_styled(style, volume, "stop"));
    write_wav_16k(&cancel, &extras::synth_chime_styled(style, volume, "cancel"));

    SoundFiles { start, stop, cancel }
}

fn play_sound(path: &Path, enabled: bool) {
    if !enabled {
        return;
    }
    let mut cmd = Command::new("paplay");
    cmd.arg("--").arg(path);
    spawn_and_reap(cmd);
}

// ---------- Persistent Settings ----------

#[derive(Clone, Debug)]
struct ConfigState {
    lang: String,
    ar_dialect: String,
    beam: usize,
    indicator: String,     // "both" | "pill" | "edgeGlow" | "off"
    glow_color: String,    // "aurora" | "theme" | "ocean" | "emerald" | "violet" | "amber"
    live_preview: bool,
    sounds: bool,
    sound_style: String,   // "simple" | "classic" | "mechanical" | "off"
    sound_volume: u8,      // 0..=100
    duck: bool,            // kept in sync with playback_mode == "duck" for backward compatibility
    playback_mode: String, // "duck" | "pause" | "mute" | "keep"
    auto_paste: bool,
    smart_spacing: bool,
    confirm_paste: bool,
    auto_learn: bool,
    restore_clipboard: bool,
    history_enabled: bool,
    auto_unload_min: u32,  // 0 = disabled, otherwise idle minutes before unloading models
    mic: String,
    favorite_mics: Vec<String>,
    ignored_mics: Vec<String>,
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
            sound_style: "simple".to_string(),
            sound_volume: 100,
            duck: true,
            playback_mode: "duck".to_string(),
            auto_paste: true,
            smart_spacing: true,
            confirm_paste: true,
            auto_learn: false,
            restore_clipboard: true,
            history_enabled: true,
            auto_unload_min: 0,
            mic: "@DEFAULT_SOURCE@".to_string(),
            favorite_mics: Vec::new(),
            ignored_mics: Vec::new(),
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

fn parse_mic_list(v: &str) -> Vec<String> {
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && is_valid_mic_name(s))
        .map(String::from)
        .collect()
}

impl ConfigState {
    fn path() -> PathBuf {
        config_dir().join("state.txt")
    }

    fn load() -> Self {
        let mut s = Self::default();
        let mut saw_playback_mode = false;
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
                        "sound_style"
                            if matches!(v, "simple" | "classic" | "mechanical" | "off") =>
                        {
                            s.sound_style = v.to_string();
                        }
                        "sound_volume" => {
                            if let Ok(vol) = v.parse::<u8>() {
                                s.sound_volume = vol.min(100);
                            }
                        }
                        "duck" => {
                            if let Some(b) = parse_bool(v) {
                                s.duck = b;
                            }
                        }
                        "playback_mode"
                            if matches!(v, "duck" | "pause" | "mute" | "keep") =>
                        {
                            s.playback_mode = v.to_string();
                            saw_playback_mode = true;
                        }
                        "auto_paste" => {
                            if let Some(b) = parse_bool(v) {
                                s.auto_paste = b;
                            }
                        }
                        "smart_spacing" => {
                            if let Some(b) = parse_bool(v) {
                                s.smart_spacing = b;
                            }
                        }
                        "confirm_paste" => {
                            if let Some(b) = parse_bool(v) {
                                s.confirm_paste = b;
                            }
                        }
                        "auto_learn" => {
                            if let Some(b) = parse_bool(v) {
                                s.auto_learn = b;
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
                        "auto_unload_min" => {
                            if let Ok(m) = v.parse::<u32>() {
                                s.auto_unload_min = m.min(120);
                            }
                        }
                        "mic" if is_valid_mic_name(v) => s.mic = v.to_string(),
                        "favorite_mics" => s.favorite_mics = parse_mic_list(v),
                        "ignored_mics" => s.ignored_mics = parse_mic_list(v),
                        _ => {}
                    }
                }
            }
        }
        if !saw_playback_mode {
            s.playback_mode = if s.duck { "duck" } else { "keep" }.to_string();
        } else {
            s.duck = s.playback_mode == "duck";
        }
        s
    }

    fn save(&self) {
        let body = format!(
            "lang={}\nar_dialect={}\nbeam={}\nindicator={}\nglow_color={}\nlive_preview={}\nsounds={}\nsound_style={}\nsound_volume={}\nduck={}\nplayback_mode={}\nauto_paste={}\nsmart_spacing={}\nconfirm_paste={}\nauto_learn={}\nrestore_clipboard={}\nhistory_enabled={}\nauto_unload_min={}\nmic={}\nfavorite_mics={}\nignored_mics={}\n",
            self.lang,
            self.ar_dialect,
            self.beam,
            self.indicator,
            self.glow_color,
            self.live_preview,
            self.sounds,
            self.sound_style,
            self.sound_volume,
            self.duck,
            self.playback_mode,
            self.auto_paste,
            self.smart_spacing,
            self.confirm_paste,
            self.auto_learn,
            self.restore_clipboard,
            self.history_enabled,
            self.auto_unload_min,
            self.mic,
            self.favorite_mics.join(","),
            self.ignored_mics.join(",")
        );
        let _ = write_private_file_atomic(&Self::path(), body.as_bytes());
    }

    fn sounds_active(&self) -> bool {
        self.sounds && self.sound_style != "off" && self.sound_volume > 0
    }

    fn preferred_variants(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        map.insert("ar".to_string(), self.ar_dialect.clone());
        map
    }
}

// ---------- Vocabulary, Replacements & History ----------

const STARTER_HOTWORDS: &[&str] = &[
    "TinyASR",
    "Omarchy",
    "Hyprland",
    "Wayland",
    "PipeWire",
    "WirePlumber",
    "pacman",
    "Quickshell",
];

fn load_hotwords() -> Vec<String> {
    let path = hotwords_path();
    if !path.exists() {
        let starter: Vec<String> = STARTER_HOTWORDS.iter().map(|s| (*s).to_string()).collect();
        save_hotwords(&starter);
        return starter;
    }
    match fs::read_to_string(path) {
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
    let content = words.join("\n") + if words.is_empty() { "" } else { "\n" };
    let _ = write_private_file_atomic(&hotwords_path(), content.as_bytes());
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
    let mut content = String::new();
    for (f, t) in rules {
        content.push_str(f);
        content.push('\t');
        content.push_str(t);
        content.push('\n');
    }
    let _ = write_private_file_atomic(&replacements_path(), content.as_bytes());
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
                    let need_left = needle[0].is_ascii_alphanumeric();
                    let need_right = needle[nlen - 1].is_ascii_alphanumeric();
                    let left_ok = !need_left || i == 0 || !hay[i - 1].is_ascii_alphanumeric();
                    let right_ok = !need_right
                        || i + nlen == hay.len()
                        || !hay[i + nlen].is_ascii_alphanumeric();
                    if left_ok && right_ok {
                        out.push_str(to);
                        i += nlen;
                        continue;
                    }
                }
                if let Some(ch) = result[i..].chars().next() {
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

static HISTORY_GEN: AtomicU64 = AtomicU64::new(0);
static HISTORY_IO_LOCK: Mutex<()> = Mutex::new(());
static LEARN_GEN: AtomicU64 = AtomicU64::new(0);
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

fn append_history_locked(lang: &str, dur_s: f32, ms: u128, text: &str) {
    let _ = ensure_private_dir(&data_dir());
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
    let hpath = history_path();
    let mut lines: Vec<String> = fs::read_to_string(&hpath)
        .ok()
        .map(|all| all.lines().map(String::from).collect())
        .unwrap_or_default();
    lines.push(line.trim_end_matches('\n').to_string());
    if lines.len() > 60 {
        let drop_n = lines.len() - 60;
        lines.drain(..drop_n);
    }
    let content = lines.join("\n") + "\n";
    let _ = write_private_file_atomic(&hpath, content.as_bytes());
}

fn append_failed_history_locked(ts: u64, dur_s: f32, error: &str, audio_file: &str) {
    let _ = ensure_private_dir(&data_dir());
    let line = format!(
        "{{\"ts\":{},\"lang\":\"\",\"dur\":{:.2},\"ms\":0,\"text\":\"\",\"failed\":true,\"error\":\"{}\",\"audio\":\"{}\"}}",
        ts,
        dur_s,
        json_escape(error),
        json_escape(audio_file)
    );
    let hpath = history_path();
    let mut lines: Vec<String> = fs::read_to_string(&hpath)
        .ok()
        .map(|all| all.lines().map(String::from).collect())
        .unwrap_or_default();
    lines.push(line);
    if lines.len() > 60 {
        let drop_n = lines.len() - 60;
        lines.drain(..drop_n);
    }
    let content = lines.join("\n") + "\n";
    let _ = write_private_file_atomic(&hpath, content.as_bytes());
}

fn read_history_raw_line(index: usize) -> Option<String> {
    let all = fs::read_to_string(history_path()).ok()?;
    all.lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{') && l.ends_with('}'))
        .rev()
        .nth(index)
        .map(String::from)
}

fn is_history_retry_valid(history_enabled: bool, gen_counter: &AtomicU64, retry_gen: u64) -> bool {
    history_enabled && gen_counter.load(Ordering::SeqCst) == retry_gen
}

fn replace_history_entry_matching_at(path: &Path, orig_line: &str, new_line: &str) -> bool {
    let target_orig = orig_line.trim();
    if target_orig.is_empty() {
        return false;
    }
    let Ok(all) = fs::read_to_string(path) else {
        return false;
    };
    let mut lines: Vec<String> = all
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{') && l.ends_with('}'))
        .map(String::from)
        .collect();
    let Some(pos) = lines.iter().rposition(|l| l == target_orig) else {
        return false;
    };
    lines[pos] = new_line.to_string();
    let content = lines.join("\n") + "\n";
    write_private_file_atomic(path, content.as_bytes()).is_ok()
}

fn replace_history_entry_matching(orig_line: &str, new_line: &str) -> bool {
    replace_history_entry_matching_at(&history_path(), orig_line, new_line)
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

fn extract_json_string_field(json_line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = json_line.find(&needle)? + needle.len();
    let bytes = json_line.as_bytes();
    let mut i = start;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return Some(out);
        }
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                return None;
            }
            match bytes[i] {
                b'"' => {
                    out.push('"');
                    i += 1;
                }
                b'\\' => {
                    out.push('\\');
                    i += 1;
                }
                b'/' => {
                    out.push('/');
                    i += 1;
                }
                b'b' => {
                    out.push('\x08');
                    i += 1;
                }
                b'f' => {
                    out.push('\x0c');
                    i += 1;
                }
                b'n' => {
                    out.push('\n');
                    i += 1;
                }
                b'r' => {
                    out.push('\r');
                    i += 1;
                }
                b't' => {
                    out.push('\t');
                    i += 1;
                }
                b'u' => {
                    if i + 5 > bytes.len() {
                        return None;
                    }
                    let hex = std::str::from_utf8(&bytes[i + 1..i + 5]).ok()?;
                    let code = u16::from_str_radix(hex, 16).ok()?;
                    i += 5;
                    if (0xD800..=0xDBFF).contains(&code)
                        && i + 6 <= bytes.len()
                        && bytes[i] == b'\\'
                        && bytes[i + 1] == b'u'
                    {
                        let hex2 = std::str::from_utf8(&bytes[i + 2..i + 6]).ok()?;
                        let low = u16::from_str_radix(hex2, 16).ok()?;
                        if (0xDC00..=0xDFFF).contains(&low) {
                            let cp = 0x10000
                                + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            if let Some(ch) = char::from_u32(cp) {
                                out.push(ch);
                            }
                            i += 6;
                            continue;
                        }
                    }
                    if let Some(ch) = char::from_u32(code as u32) {
                        out.push(ch);
                    }
                }
                _ => {
                    out.push(bytes[i] as char);
                    i += 1;
                }
            }
        } else {
            let ch = json_line[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

fn read_history_entry_text(index: usize) -> Option<String> {
    let all = fs::read_to_string(history_path()).ok()?;
    let line = all
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{') && l.ends_with('}'))
        .rev()
        .nth(index)?;
    extract_json_string_field(line, "text")
}

// ---------- Media Ducking & Mic Discovery via pactl (locale-safe LC_ALL=C) ----------

const PA_NORM_VOLUME: u32 = 65_536;
const DUCK_FLOOR_VOLUME: u32 = 5_243; // ~8% of PA_NORM_VOLUME
const DUCK_VOL_TOLERANCE: u32 = 1_024; // ~1.5% tolerance for PipeWire cubic float <-> PA u32 round-trip

#[derive(Clone, Debug, PartialEq, Eq)]
struct SinkInputInfo {
    id: String,
    corked: bool,
    muted: bool,
    raw_volumes: Vec<u32>,
    restore_key: Option<String>,
    is_self: bool,
    is_notification: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DuckedStream {
    id: String,
    restore_key: Option<String>,
    orig_vols: Vec<u32>,
    duck_vols: Vec<u32>,
}

#[derive(Clone, Debug)]
struct PendingRestore {
    orig_vols: Vec<u32>,
    duck_vols: Vec<u32>,
    created_at: Instant,
}

const PENDING_RESTORE_TTL: Duration = Duration::from_secs(30 * 60);
const PENDING_RESTORE_MAX: usize = 32;

fn parse_volume_line(rest: &str) -> Vec<u32> {
    let mut vols = Vec::new();
    for seg in rest.split(',') {
        let after_colon = seg.split_once(':').map(|(_, r)| r).unwrap_or(seg);
        if let Some(tok) = after_colon.split_whitespace().next() {
            if let Ok(raw) = tok.parse::<u32>() {
                if raw <= PA_NORM_VOLUME * 10 {
                    vols.push(raw);
                }
            }
        }
    }
    vols
}

fn parse_quoted_prop<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(key)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim();
    rest.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
}

fn is_self_stream_token(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("paplay") || lower.contains("pw-play") || lower.contains("tinyasr")
}

fn parse_sink_inputs(text: &str) -> Vec<SinkInputInfo> {
    let mut out = Vec::new();
    let mut cur_id: Option<String> = None;
    let mut corked = false;
    let mut muted = false;
    let mut raw_volumes: Vec<u32> = Vec::new();
    let mut app_id: Option<String> = None;
    let mut app_name: Option<String> = None;
    let mut media_name: Option<String> = None;
    let mut node_name: Option<String> = None;
    let mut proc_binary: Option<String> = None;
    let mut media_role: Option<String> = None;

    let flush = |cur_id: &mut Option<String>,
                 corked: &mut bool,
                 muted: &mut bool,
                 raw_volumes: &mut Vec<u32>,
                 app_id: &mut Option<String>,
                 app_name: &mut Option<String>,
                 media_name: &mut Option<String>,
                 node_name: &mut Option<String>,
                 proc_binary: &mut Option<String>,
                 media_role: &mut Option<String>,
                 out: &mut Vec<SinkInputInfo>| {
        if let Some(id) = cur_id.take() {
            let is_self = [
                app_id.as_deref(),
                app_name.as_deref(),
                media_name.as_deref(),
                node_name.as_deref(),
                proc_binary.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(is_self_stream_token);

            let is_notification = media_role
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case("Notification"));

            // Match WirePlumber state-stream.lua formKey() priority so restores map to the same persisted stream entry.
            let restore_key = if let Some(v) = app_id.take().filter(|s| !s.is_empty()) {
                Some(format!("application.id:{v}"))
            } else if let Some(v) = app_name.take().filter(|s| !s.is_empty()) {
                Some(format!("application.name:{v}"))
            } else if let Some(v) = media_name.take().filter(|s| !s.is_empty()) {
                Some(format!("media.name:{v}"))
            } else if let Some(v) = node_name.take().filter(|s| !s.is_empty()) {
                Some(format!("node.name:{v}"))
            } else {
                proc_binary
                    .take()
                    .filter(|s| !s.is_empty())
                    .map(|v| format!("application.process.binary:{v}"))
            };

            if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                out.push(SinkInputInfo {
                    id,
                    corked: *corked,
                    muted: *muted,
                    raw_volumes: std::mem::take(raw_volumes),
                    restore_key,
                    is_self,
                    is_notification,
                });
            }
        }
        *corked = false;
        *muted = false;
        raw_volumes.clear();
        *app_id = None;
        *app_name = None;
        *media_name = None;
        *node_name = None;
        *proc_binary = None;
        *media_role = None;
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink Input #") {
            flush(
                &mut cur_id,
                &mut corked,
                &mut muted,
                &mut raw_volumes,
                &mut app_id,
                &mut app_name,
                &mut media_name,
                &mut node_name,
                &mut proc_binary,
                &mut media_role,
                &mut out,
            );
            cur_id = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("Corked:") {
            corked = rest.trim().eq_ignore_ascii_case("yes");
        } else if let Some(rest) = trimmed.strip_prefix("Mute:") {
            muted = rest.trim().eq_ignore_ascii_case("yes");
        } else if let Some(rest) = trimmed.strip_prefix("Volume:") {
            if raw_volumes.is_empty() {
                raw_volumes = parse_volume_line(rest);
            }
        } else if let Some(v) = parse_quoted_prop(trimmed, "application.id") {
            app_id = Some(v.to_string());
        } else if let Some(v) = parse_quoted_prop(trimmed, "application.name") {
            app_name = Some(v.to_string());
        } else if let Some(v) = parse_quoted_prop(trimmed, "media.name") {
            media_name = Some(v.to_string());
        } else if let Some(v) = parse_quoted_prop(trimmed, "node.name") {
            node_name = Some(v.to_string());
        } else if let Some(v) = parse_quoted_prop(trimmed, "application.process.binary") {
            proc_binary = Some(v.to_string());
        } else if let Some(v) = parse_quoted_prop(trimmed, "media.role") {
            media_role = Some(v.to_string());
        }
    }

    flush(
        &mut cur_id,
        &mut corked,
        &mut muted,
        &mut raw_volumes,
        &mut app_id,
        &mut app_name,
        &mut media_name,
        &mut node_name,
        &mut proc_binary,
        &mut media_role,
        &mut out,
    );
    out
}

fn list_sink_inputs() -> Vec<SinkInputInfo> {
    let Ok(out) = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["list", "sink-inputs"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_sink_inputs(&String::from_utf8_lossy(&out.stdout))
}

fn compute_duck_volumes(orig_vols: &[u32]) -> Vec<u32> {
    orig_vols
        .iter()
        .map(|&v| (v / 4).max(DUCK_FLOOR_VOLUME).min(v))
        .collect()
}

fn volumes_near(actual: &[u32], expected: &[u32], tolerance: u32) -> bool {
    if actual.is_empty() || expected.is_empty() {
        return false;
    }
    if actual.len() == expected.len() {
        actual
            .iter()
            .zip(expected.iter())
            .all(|(&a, &e)| a.abs_diff(e) <= tolerance)
    } else {
        let avg_a = (actual.iter().map(|&v| v as u64).sum::<u64>() / actual.len() as u64) as u32;
        let avg_e = (expected.iter().map(|&v| v as u64).sum::<u64>() / expected.len() as u64) as u32;
        avg_a.abs_diff(avg_e) <= tolerance
    }
}

fn set_sink_input_volume(id: &str, target_vols: &[u32], current_channels: usize) -> bool {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) || target_vols.is_empty() {
        return false;
    }
    let mut cmd = Command::new("pactl");
    cmd.env("LC_ALL", "C")
        .arg("set-sink-input-volume")
        .arg(id);
    if current_channels == 0 || target_vols.len() == current_channels {
        for v in target_vols {
            cmd.arg(v.to_string());
        }
    } else {
        let avg =
            (target_vols.iter().map(|&v| v as u64).sum::<u64>() / target_vols.len() as u64) as u32;
        cmd.arg(avg.to_string());
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn set_sink_input_mute(id: &str, muted: bool) -> bool {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["set-sink-input-mute", id, if muted { "1" } else { "0" }])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MutedStream {
    id: String,
    restore_key: Option<String>,
}

enum PlaybackAction {
    None,
    Ducked(Vec<DuckedStream>),
    Paused(Vec<String>),
    Muted(Vec<MutedStream>),
}

struct MediaDuckState {
    recording_active: bool,
    pending: HashMap<String, PendingRestore>,
    pending_unmute: HashMap<String, Instant>,
    watcher_running: bool,
}

impl MediaDuckState {
    fn prune(&mut self) {
        let now = Instant::now();
        self.pending
            .retain(|_, v| now.duration_since(v.created_at) < PENDING_RESTORE_TTL);
        self.pending_unmute
            .retain(|_, ts| now.duration_since(*ts) < PENDING_RESTORE_TTL);
        while self.pending.len() > PENDING_RESTORE_MAX {
            let Some(oldest_key) = self
                .pending
                .iter()
                .min_by_key(|(_, v)| v.created_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.pending.remove(&oldest_key);
        }
        while self.pending_unmute.len() > PENDING_RESTORE_MAX {
            let Some(oldest_key) = self
                .pending_unmute
                .iter()
                .min_by_key(|(_, ts)| **ts)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.pending_unmute.remove(&oldest_key);
        }
    }
}

struct MediaDuckManager {
    state: Mutex<MediaDuckState>,
}

impl MediaDuckManager {
    fn new() -> Self {
        Self {
            state: Mutex::new(MediaDuckState {
                recording_active: false,
                pending: HashMap::new(),
                pending_unmute: HashMap::new(),
                watcher_running: false,
            }),
        }
    }

    fn apply_mode(self: &Arc<Self>, mode: &str) -> PlaybackAction {
        match mode {
            "duck" => PlaybackAction::Ducked(self.duck()),
            "pause" => PlaybackAction::Paused(extras::MprisController::pause_playing()),
            "mute" => PlaybackAction::Muted(self.mute_active()),
            _ => PlaybackAction::None,
        }
    }

    fn restore_action(self: &Arc<Self>, action: PlaybackAction) {
        match action {
            PlaybackAction::None => {}
            PlaybackAction::Ducked(d) => self.restore(d),
            PlaybackAction::Paused(p) => extras::MprisController::resume_paused(p),
            PlaybackAction::Muted(m) => self.unmute_streams(m),
        }
    }

    fn mute_active(self: &Arc<Self>) -> Vec<MutedStream> {
        let pending_unmute_snap = {
            let mut st = self.state.lock().unwrap();
            st.recording_active = true;
            st.pending_unmute.clone()
        };

        let mut muted = Vec::new();
        for si in list_sink_inputs() {
            if si.is_self || si.is_notification || si.corked {
                continue;
            }
            if si.muted {
                // Stream reopened muted from an earlier orphaned hold; keep tracking it so release unmutes it.
                if si
                    .restore_key
                    .as_deref()
                    .is_some_and(|k| pending_unmute_snap.contains_key(k))
                {
                    muted.push(MutedStream {
                        id: si.id,
                        restore_key: si.restore_key,
                    });
                }
                continue;
            }
            if set_sink_input_mute(&si.id, true) {
                muted.push(MutedStream {
                    id: si.id,
                    restore_key: si.restore_key,
                });
            }
        }
        muted
    }

    fn unmute_streams(self: &Arc<Self>, muted: Vec<MutedStream>) {
        let existing_pending = {
            let mut st = self.state.lock().unwrap();
            st.recording_active = false;
            if muted.is_empty() && st.pending_unmute.is_empty() {
                return;
            }
            st.pending_unmute.clone()
        };

        let live = list_sink_inputs();
        let live_by_id: HashMap<&str, &SinkInputInfo> =
            live.iter().map(|s| (s.id.as_str(), s)).collect();

        let mut restored_ids = HashSet::<String>::new();
        let mut restored_keys = HashSet::<String>::new();

        // Layer 1: Unmute any stream whose original Sink Input ID is still live.
        for m in &muted {
            if let Some(si) = live_by_id.get(m.id.as_str()) {
                if si.muted {
                    let _ = set_sink_input_mute(&m.id, false);
                }
                restored_ids.insert(m.id.clone());
                if let Some(k) = &m.restore_key {
                    restored_keys.insert(k.clone());
                }
            }
        }

        // Layer 2: Fallback by WirePlumber restore_key if a muted stream was recreated mid-hold.
        let mut key_candidates = Vec::<String>::new();
        for m in &muted {
            if !restored_ids.contains(&m.id) {
                if let Some(k) = &m.restore_key {
                    if !restored_keys.contains(k) {
                        key_candidates.push(k.clone());
                    }
                }
            }
        }
        for k in existing_pending.keys() {
            if !restored_keys.contains(k) {
                key_candidates.push(k.clone());
            }
        }

        for key in key_candidates {
            if restored_keys.contains(&key) {
                continue;
            }
            let matching: Vec<&SinkInputInfo> = live
                .iter()
                .filter(|si| {
                    !restored_ids.contains(&si.id)
                        && si.restore_key.as_deref() == Some(key.as_str())
                })
                .collect();
            if !matching.is_empty() {
                for si in matching {
                    if si.muted {
                        let _ = set_sink_input_mute(&si.id, false);
                    }
                    restored_ids.insert(si.id.clone());
                }
                restored_keys.insert(key);
            }
        }

        // Layer 3: Keep watching `pactl subscribe` so an app that closed all streams while muted
        // gets unmuted immediately when it opens its next stream (clearing WirePlumber's mute state).
        let should_spawn = {
            let mut st = self.state.lock().unwrap();
            for k in &restored_keys {
                st.pending_unmute.remove(k);
            }
            for m in muted {
                if !restored_ids.contains(&m.id) {
                    if let Some(k) = m.restore_key {
                        if !restored_keys.contains(&k) {
                            st.pending_unmute.entry(k).or_insert_with(Instant::now);
                        }
                    }
                }
            }
            st.prune();
            if (!st.pending.is_empty() || !st.pending_unmute.is_empty()) && !st.watcher_running {
                st.watcher_running = true;
                true
            } else {
                false
            }
        };

        if should_spawn {
            Arc::clone(self).spawn_pending_watcher();
        }
    }

    fn duck(self: &Arc<Self>) -> Vec<DuckedStream> {
        let pending_snap = {
            let mut st = self.state.lock().unwrap();
            st.recording_active = true;
            st.pending.clone()
        };

        let live = list_sink_inputs();
        let mut ducked = Vec::new();

        for si in live {
            if si.is_self
                || si.is_notification
                || si.corked
                || si.muted
                || si.raw_volumes.is_empty()
                || si.raw_volumes.iter().all(|&v| v == 0)
            {
                continue;
            }

            // If this app's previous stream disappeared while ducked and WirePlumber reopened it at
            // the ducked volume, keep its true original pre-duck volume instead of double-ducking.
            if let Some(key) = si.restore_key.as_deref() {
                if let Some(prev) = pending_snap.get(key) {
                    if volumes_near(&si.raw_volumes, &prev.duck_vols, DUCK_VOL_TOLERANCE) {
                        ducked.push(DuckedStream {
                            id: si.id,
                            restore_key: si.restore_key,
                            orig_vols: prev.orig_vols.clone(),
                            duck_vols: prev.duck_vols.clone(),
                        });
                        continue;
                    }
                }
            }

            let duck_vols = compute_duck_volumes(&si.raw_volumes);
            if duck_vols == si.raw_volumes {
                continue;
            }
            if set_sink_input_volume(&si.id, &duck_vols, si.raw_volumes.len()) {
                ducked.push(DuckedStream {
                    id: si.id,
                    restore_key: si.restore_key,
                    orig_vols: si.raw_volumes,
                    duck_vols,
                });
            }
        }
        ducked
    }

    fn restore(self: &Arc<Self>, ducked: Vec<DuckedStream>) {
        let existing_pending = {
            let mut st = self.state.lock().unwrap();
            st.recording_active = false;
            if ducked.is_empty() && st.pending.is_empty() {
                return;
            }
            st.pending.clone()
        };

        let live = list_sink_inputs();
        let live_by_id: HashMap<&str, &SinkInputInfo> =
            live.iter().map(|s| (s.id.as_str(), s)).collect();

        let mut restored_ids = HashSet::<String>::new();
        let mut restored_keys = HashSet::<String>::new();

        // Layer 1: Restore any stream whose original Sink Input ID is still live.
        for d in &ducked {
            if let Some(si) = live_by_id.get(d.id.as_str()) {
                if volumes_near(&si.raw_volumes, &d.duck_vols, DUCK_VOL_TOLERANCE) {
                    let _ = set_sink_input_volume(&d.id, &d.orig_vols, si.raw_volumes.len());
                }
                restored_ids.insert(d.id.clone());
                if let Some(k) = &d.restore_key {
                    restored_keys.insert(k.clone());
                }
            }
        }

        // Layer 2: If a ducked stream was recreated under a new Sink Input ID during a long hold
        // (e.g. browser idle stream teardown or Bluetooth A2DP<->HFP profile switch), restore any
        // matching live stream by WirePlumber restore_key so both live audio and WirePlumber's
        // persisted stream-properties return to the exact original volume.
        let mut key_candidates: Vec<(String, Vec<u32>, Vec<u32>)> = Vec::new();
        for d in &ducked {
            if !restored_ids.contains(&d.id) {
                if let Some(k) = &d.restore_key {
                    if !restored_keys.contains(k) {
                        key_candidates.push((k.clone(), d.orig_vols.clone(), d.duck_vols.clone()));
                    }
                }
            }
        }
        for (k, p) in &existing_pending {
            if !restored_keys.contains(k) {
                key_candidates.push((k.clone(), p.orig_vols.clone(), p.duck_vols.clone()));
            }
        }

        for (key, orig_vols, duck_vols) in key_candidates {
            if restored_keys.contains(&key) {
                continue;
            }
            let matching: Vec<&SinkInputInfo> = live
                .iter()
                .filter(|si| {
                    !restored_ids.contains(&si.id)
                        && si.restore_key.as_deref() == Some(key.as_str())
                })
                .collect();
            if !matching.is_empty() {
                for si in matching {
                    if volumes_near(&si.raw_volumes, &duck_vols, DUCK_VOL_TOLERANCE) {
                        let _ = set_sink_input_volume(&si.id, &orig_vols, si.raw_volumes.len());
                    }
                    restored_ids.insert(si.id.clone());
                }
                restored_keys.insert(key);
            }
        }

        // Layer 3: If an app closed all its audio streams while ducked, WirePlumber still holds
        // the ducked volume in stream-properties. Watch `pactl subscribe` until that app opens its
        // next stream, then immediately restore its exact original volume.
        let should_spawn = {
            let mut st = self.state.lock().unwrap();
            for k in &restored_keys {
                st.pending.remove(k);
            }
            for d in ducked {
                if !restored_ids.contains(&d.id) {
                    if let Some(k) = d.restore_key {
                        if !restored_keys.contains(&k) {
                            st.pending.entry(k).or_insert(PendingRestore {
                                orig_vols: d.orig_vols,
                                duck_vols: d.duck_vols,
                                created_at: Instant::now(),
                            });
                        }
                    }
                }
            }
            st.prune();
            if (!st.pending.is_empty() || !st.pending_unmute.is_empty()) && !st.watcher_running {
                st.watcher_running = true;
                true
            } else {
                false
            }
        };

        if should_spawn {
            Arc::clone(self).spawn_pending_watcher();
        }
    }

    fn try_restore_pending_live(&self) -> bool {
        let (snap_vol, snap_mute) = {
            let mut st = self.state.lock().unwrap();
            st.prune();
            if st.recording_active {
                return !st.pending.is_empty() || !st.pending_unmute.is_empty();
            }
            if st.pending.is_empty() && st.pending_unmute.is_empty() {
                return false;
            }
            (st.pending.clone(), st.pending_unmute.clone())
        };

        let live = list_sink_inputs();
        if live.is_empty() {
            return true;
        }

        let mut resolved_vol = Vec::new();
        for (key, pend) in &snap_vol {
            let matching: Vec<&SinkInputInfo> = live
                .iter()
                .filter(|si| si.restore_key.as_deref() == Some(key.as_str()))
                .collect();
            if !matching.is_empty() {
                for si in matching {
                    if volumes_near(&si.raw_volumes, &pend.duck_vols, DUCK_VOL_TOLERANCE) {
                        let _ =
                            set_sink_input_volume(&si.id, &pend.orig_vols, si.raw_volumes.len());
                    }
                }
                resolved_vol.push(key.clone());
            }
        }

        let mut resolved_mute = Vec::new();
        for key in snap_mute.keys() {
            let matching: Vec<&SinkInputInfo> = live
                .iter()
                .filter(|si| si.restore_key.as_deref() == Some(key.as_str()))
                .collect();
            if !matching.is_empty() {
                for si in matching {
                    if si.muted {
                        let _ = set_sink_input_mute(&si.id, false);
                    }
                }
                resolved_mute.push(key.clone());
            }
        }

        let mut st = self.state.lock().unwrap();
        for k in resolved_vol {
            st.pending.remove(&k);
        }
        for k in resolved_mute {
            st.pending_unmute.remove(&k);
        }
        !st.pending.is_empty() || !st.pending_unmute.is_empty()
    }

    fn spawn_pending_watcher(self: Arc<Self>) {
        thread::spawn(move || {
            let mut child = match Command::new("pactl")
                .env("LC_ALL", "C")
                .arg("subscribe")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(c) => c,
                Err(_) => {
                    self.state.lock().unwrap().watcher_running = false;
                    return;
                }
            };

            let Some(stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                self.state.lock().unwrap().watcher_running = false;
                return;
            };

            // Close any tiny race window between restore() releasing the lock and subscribe starting.
            if self.try_restore_pending_live() {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    let Ok(l) = line else { break };
                    if l.contains("sink-input") && (l.contains("'new'") || l.contains("'change'")) {
                        // Let WirePlumber's restore-stream hook finish applying stored Props first.
                        thread::sleep(Duration::from_millis(40));
                        if !self.try_restore_pending_live() {
                            break;
                        }
                    } else {
                        let st = self.state.lock().unwrap();
                        if st.pending.is_empty() && st.pending_unmute.is_empty() {
                            break;
                        }
                    }
                }
            }

            let _ = child.kill();
            let _ = child.wait();
            let mut st = self.state.lock().unwrap();
            st.watcher_running = false;
        });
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

fn list_mics_json(favorites: &[String], ignored: &[String]) -> String {
    let mut items = vec![
        r#"{"name":"@DEFAULT_SOURCE@","label":"System Default","switches_profile":false,"favorite":false,"ignored":false,"state":"READY"}"#
            .to_string(),
    ];
    let Ok(out) = Command::new("pactl")
        .env("LC_ALL", "C")
        .args(["list", "sources"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return format!("[{}]", items.join(","));
    };
    if !out.status.success() {
        return format!("[{}]", items.join(","));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut cur_name: Option<String> = None;
    let mut cur_desc: Option<String> = None;
    let mut cur_state: Option<String> = None;

    let flush = |name: &mut Option<String>,
                 desc: &mut Option<String>,
                 state: &mut Option<String>,
                 out_vec: &mut Vec<String>| {
        if let Some(n) = name.take() {
            let d = desc.take().unwrap_or_else(|| n.clone());
            let st = state.take().unwrap_or_else(|| "UNKNOWN".to_string());
            if !n.ends_with(".monitor") && is_valid_mic_name(&n) {
                let switches_profile = n.starts_with("bluez_input.") || n.contains("bluez");
                let favorite = favorites.iter().any(|f| f == &n);
                let is_ignored = ignored.iter().any(|ig| ig == &n);
                out_vec.push(format!(
                    "{{\"name\":\"{}\",\"label\":\"{}\",\"switches_profile\":{},\"favorite\":{},\"ignored\":{},\"state\":\"{}\"}}",
                    json_escape(&n),
                    json_escape(&d),
                    switches_profile,
                    favorite,
                    is_ignored,
                    json_escape(&st)
                ));
            }
        } else {
            *desc = None;
            *state = None;
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Source #") {
            flush(&mut cur_name, &mut cur_desc, &mut cur_state, &mut items);
        } else if let Some(rest) = trimmed.strip_prefix("Name:") {
            if cur_name.is_none() {
                cur_name = Some(rest.trim().to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("Description:") {
            if cur_desc.is_none() {
                cur_desc = Some(rest.trim().to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("State:") {
            if cur_state.is_none() {
                cur_state = Some(rest.trim().to_string());
            }
        }
    }
    flush(&mut cur_name, &mut cur_desc, &mut cur_state, &mut items);
    format!("[{}]", items.join(","))
}

fn resolve_effective_mic(cfg: &ConfigState, device_override: Option<&str>) -> String {
    if let Some(d) = device_override {
        if !d.is_empty() && is_valid_mic_name(d) {
            return d.to_string();
        }
    }
    if !cfg.mic.is_empty() && cfg.mic != "@DEFAULT_SOURCE@" && is_valid_mic_name(&cfg.mic) {
        return cfg.mic.clone();
    }
    for fav in &cfg.favorite_mics {
        if !cfg.ignored_mics.iter().any(|ig| ig == fav) && source_exists(fav) {
            return fav.clone();
        }
    }
    "@DEFAULT_SOURCE@".to_string()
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
                        if clients.len() >= 32 {
                            continue;
                        }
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
        "--",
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
    let payload = data.to_vec();
    let (tx, rx) = mpsc::channel();
    if let Some(mut stdin) = child.stdin.take() {
        thread::spawn(move || {
            let res = stdin
                .write_all(&payload)
                .map_err(|e| format!("wl-copy write failed: {e}"));
            drop(stdin);
            let _ = tx.send(res);
        });
    } else {
        let _ = tx.send(Ok(()));
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("wl-copy timed out".to_string());
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("wl-copy wait failed: {e}"));
            }
        }
    };
    let rem = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(rem.max(Duration::from_millis(100))) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err("wl-copy stdin writer timed out".to_string()),
    }
    if !status.success() {
        return Err(format!("wl-copy exited with {status}"));
    }
    Ok(())
}

fn wl_copy_text(text: &str) -> Result<(), String> {
    wl_copy_bytes(None, text.as_bytes())
}

fn run_command_stdout_bounded_timeout(
    mut cmd: Command,
    max_bytes: u64,
    timeout: Duration,
) -> Option<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut out = Vec::new();
        let res = copy_bounded_stream(&mut stdout, &mut out, max_bytes);
        let _ = tx.send(res.map(|_| out));
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let rem = deadline.saturating_duration_since(Instant::now());
    let data = rx
        .recv_timeout(rem.max(Duration::from_millis(100)))
        .ok()?
        .ok()?;
    if !status.success() {
        return None;
    }
    Some(data)
}

fn run_command_stdout_bounded(cmd: Command, max_bytes: u64) -> Option<Vec<u8>> {
    run_command_stdout_bounded_timeout(cmd, max_bytes, Duration::from_millis(1500))
}

fn is_sensitive_clipboard_types(types: &[&str]) -> bool {
    types.iter().any(|t| {
        let lc = t.trim().to_ascii_lowercase();
        lc == "x-kde-passwordmanagerhint"
            || lc == "application/x-qt-password"
            || lc == "application/x-password"
            || lc.contains("password")
            || lc.contains("secret")
    })
}

fn read_clipboard_text() -> Option<String> {
    let mut cmd = Command::new("wl-paste");
    cmd.args(["--no-newline", "--type", "text/plain;charset=utf-8"]);
    let bytes = run_command_stdout_bounded(cmd, 256 * 1024)?;
    String::from_utf8(bytes).ok()
}

fn snapshot_clipboard() -> Option<(String, Vec<u8>)> {
    let mut types_cmd = Command::new("wl-paste");
    types_cmd.arg("--list-types");
    let types_bytes = run_command_stdout_bounded(types_cmd, 64 * 1024)?;
    let types_str = String::from_utf8_lossy(&types_bytes);
    let types: Vec<&str> = types_str.lines().map(str::trim).filter(|s| !s.is_empty()).collect();

    if is_sensitive_clipboard_types(&types) {
        return None;
    }

    let chosen_mime = if types.contains(&"image/png") {
        "image/png"
    } else if types.contains(&"text/plain;charset=utf-8") {
        "text/plain;charset=utf-8"
    } else if types.contains(&"text/plain") {
        "text/plain"
    } else {
        return None;
    };

    let mut cmd = Command::new("wl-paste");
    if chosen_mime.starts_with("text/") {
        cmd.arg("--no-newline");
    }
    cmd.args(["--type", chosen_mime]);
    let bytes = run_command_stdout_bounded(cmd, 4 * 1024 * 1024)?;
    if bytes.is_empty() {
        return None;
    }
    Some((chosen_mime.to_string(), bytes))
}

fn copy_and_paste(
    text: &str,
    auto_paste: bool,
    restore_clipboard: bool,
    confirm_paste: bool,
    active_win: Option<&extras::ActiveWindow>,
    chars_before: Option<usize>,
) -> Result<extras::PasteCheck, String> {
    let paste_id = PASTE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let prev_clip = if auto_paste
        && restore_clipboard
        && !active_win.is_some_and(|w| extras::is_sensitive_window_class(&w.class))
    {
        snapshot_clipboard()
    } else {
        None
    };

    wl_copy_text(text)?;

    if !auto_paste {
        return Ok(extras::PasteCheck::Unknown);
    }

    thread::sleep(Duration::from_millis(65));
    let paste_args = active_win
        .map(|w| extras::paste_args_for_class(&w.class))
        .unwrap_or(&["dispatch", "o.universal_paste"]);
    let mut hypr_cmd = Command::new("hyprctl");
    hypr_cmd.args(paste_args);
    let dispatch_ok = run_command_stdout_bounded_timeout(
        hypr_cmd,
        64 * 1024,
        Duration::from_millis(1500),
    )
    .is_some_and(|out| {
        let s = String::from_utf8_lossy(&out);
        s.trim().eq_ignore_ascii_case("ok")
    });
    if !dispatch_ok {
        notify(
            "TinyASR",
            "Paste dispatch failed — text kept in clipboard",
            3200,
        );
        return Ok(extras::PasteCheck::Missing);
    }

    let mut check = extras::PasteCheck::Unknown;
    let mut waited_ms = 0u64;
    if confirm_paste {
        if let Some(win) = active_win {
            if !extras::is_sensitive_window_class(&win.class) {
                thread::sleep(Duration::from_millis(180));
                waited_ms = 180;
                check = extras::atspi_confirm_paste(win.pid, text, chars_before);
            }
        }
    }

    if matches!(check, extras::PasteCheck::Missing | extras::PasteCheck::NotText) {
        // Never overwrite clipboard when paste didn't land — keep the dictation safe for manual paste.
        notify(
            "TinyASR",
            "Paste not confirmed — text kept in clipboard",
            3200,
        );
        return Ok(check);
    }

    if confirm_paste && check != extras::PasteCheck::Landed {
        // Confirmation was requested but unavailable (Unknown); preserve dictated text in clipboard.
        return Ok(check);
    }

    if let Some((mime, prev_bytes)) = prev_clip {
        let expected = text.to_string();
        let remain_ms = 950u64.saturating_sub(waited_ms);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(remain_ms));
            if PASTE_GEN.load(Ordering::SeqCst) != paste_id {
                return;
            }
            if read_clipboard_text().as_deref() == Some(expected.as_str()) {
                let _ = wl_copy_bytes(Some(&mime), &prev_bytes);
            }
        });
    }
    Ok(check)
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

/// Final transcript produced while recording: words, exact model language, and ms spent after capture ended.
type FinalResult = (Vec<Word>, String, u128);

fn spawn_parec(device: &str) -> Result<Child, String> {
    let mut cmd = Command::new("parec");
    cmd.args([
        "--format=float32le",
        "--rate=16000",
        "--channels=1",
        "--latency-msec=40",
        "--client-name=tinyasr-dictate",
    ]);
    if !device.is_empty() && device != "@DEFAULT_SOURCE@" {
        cmd.arg(format!("--device={device}"));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to start parec: {e}"))
}

struct Recording {
    child: Arc<Mutex<Option<Child>>>,
    buf: Arc<Mutex<Vec<f32>>>,
    reader: Option<JoinHandle<()>>,
    streamer: Option<JoinHandle<()>>,
    finalizer: Option<JoinHandle<Option<(Vec<Word>, String)>>>,
    cold_loader: Option<JoinHandle<Result<LoadedModels, String>>>,
    stop_flag: Arc<AtomicBool>,
    cancel_flag: Arc<AtomicBool>,
    last_voice_ms: Arc<AtomicU64>,
    started: Instant,
    ducker: Arc<MediaDuckManager>,
    playback_job: Option<JoinHandle<PlaybackAction>>,
    playback_active: bool,
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.restore_playback();
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
        if let Some(h) = self.streamer.take() {
            let _ = h.join();
        }
        // The finalizer sees the cancel flag / closed channel and exits on its own; never block on it here.
        self.finalizer.take();
        self.cold_loader.take();
    }
}

impl Recording {
    #[allow(clippy::too_many_arguments)]
    fn start(
        cfg: &ConfigState,
        device_override: Option<&str>,
        last_detected_lang: String,
        hotwords: Vec<String>,
        replacements: Vec<(String, String)>,
        loaded: Option<LoadedModels>,
        cold_loader: Option<JoinHandle<Result<LoadedModels, String>>>,
        broadcaster: Broadcaster,
        ducker: Arc<MediaDuckManager>,
    ) -> Result<Self, String> {
        let initial_mic = resolve_effective_mic(cfg, device_override);

        // Start capture immediately with zero blocking subprocesses (no pactl / paplay ahead of
        // parec). If a saved non-default mic is gone, the reader thread falls back on EOF.
        let mut child = spawn_parec(&initial_mic)?;

        let mut stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("parec stdout not captured".to_string());
            }
        };
        let child_arc = Arc::new(Mutex::new(Some(child)));

        let mode = cfg.playback_mode.clone();
        let playback_active = mode != "keep";
        let playback_job = if playback_active {
            let d = Arc::clone(&ducker);
            Some(thread::spawn(move || d.apply_mode(&mode)))
        } else {
            None
        };

        let buf = Arc::new(Mutex::new(Vec::<f32>::with_capacity(16000 * 15)));
        let buf_clone = Arc::clone(&buf);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let last_voice_ms = Arc::new(AtomicU64::new(0));
        let shared_auto_lang: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let started = Instant::now();

        // When models are already warm, decode the final transcript incrementally while speaking.
        // When waking from idle auto-unload, capture immediately with zero clipped syllables while
        // `cold_loader` reloads the models in parallel.
        let (final_tx, finalizer): (
            Option<mpsc::Sender<Vec<f32>>>,
            Option<JoinHandle<Option<(Vec<Word>, String)>>>,
        ) = if let Some(ref lm) = loaded {
            let (tx, rx) = mpsc::channel::<Vec<f32>>();
            let registry = Arc::clone(&lm.registry);
            let lid = lm.lid.clone();
            let req_lang = cfg.lang.clone();
            let pref = cfg.preferred_variants();
            let last_det = last_detected_lang.clone();
            let hotwords = hotwords.clone();
            let beam = cfg.beam;
            let cancel = Arc::clone(&cancel_flag);
            let shared_lang = if cfg.lang == "auto" {
                Some(Arc::clone(&shared_auto_lang))
            } else {
                None
            };
            let h = thread::spawn(move || {
                let mut inc = IncrementalFinal::new(
                    &registry,
                    lid.as_deref(),
                    &req_lang,
                    pref,
                    last_det,
                    beam,
                    hotwords,
                    shared_lang,
                );
                while let Ok(chunk) = rx.recv() {
                    if cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    inc.push(&chunk);
                }
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                inc.finish()
            });
            (Some(tx), Some(h))
        } else {
            (None, None)
        };

        let (stream_tx, stream_rx): (Option<SyncSender<Vec<f32>>>, Option<Receiver<Vec<f32>>>) =
            if cfg.live_preview && loaded.is_some() {
                let (tx, rx) = mpsc::sync_channel(64);
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };

        let bcast_lvl = broadcaster.clone();
        let stop_reader = Arc::clone(&stop_flag);
        let child_arc_reader = Arc::clone(&child_arc);
        let last_voice_reader = Arc::clone(&last_voice_ms);
        let reader_mic = initial_mic;
        let reader = thread::spawn(move || {
            let mut raw = [0u8; 2560];
            let mut leftover = Vec::<u8>::new();
            let mut chunk_f32 = Vec::<f32>::with_capacity(640);
            let mut bars = [0.08f32; 9];
            let mut last_emit = Instant::now();
            let mut total_samples_read: usize = 0;
            let mut tried_fallback = false;

            loop {
                match stdout.read(&mut raw) {
                    Ok(0) => {
                        if total_samples_read == 0
                            && !tried_fallback
                            && !stop_reader.load(Ordering::Relaxed)
                            && reader_mic != "@DEFAULT_SOURCE@"
                        {
                            tried_fallback = true;
                            if !source_exists(&reader_mic) {
                                notify(
                                    "TinyASR Microphone",
                                    "Saved mic disconnected; using System Default",
                                    2500,
                                );
                                if !stop_reader.load(Ordering::Relaxed) {
                                    if let Ok(mut fb) = spawn_parec("@DEFAULT_SOURCE@") {
                                        if let Some(fb_out) = fb.stdout.take() {
                                            let old = child_arc_reader.lock().unwrap().replace(fb);
                                            if let Some(mut o) = old {
                                                let _ = o.kill();
                                                let _ = o.wait();
                                            }
                                            // Re-check stop flag so a simultaneous stop cannot orphan the fallback parec.
                                            if stop_reader.load(Ordering::Relaxed) {
                                                if let Some(mut cur) =
                                                    child_arc_reader.lock().unwrap().take()
                                                {
                                                    let _ = cur.kill();
                                                    let _ = cur.wait();
                                                }
                                                break;
                                            }
                                            stdout = fb_out;
                                            leftover.clear();
                                            continue;
                                        } else {
                                            let _ = fb.kill();
                                            let _ = fb.wait();
                                        }
                                    }
                                }
                            }
                        }
                        break;
                    }
                    Err(_) => break,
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
                            total_samples_read += chunk_f32.len();

                            let rms = (sum_sq / chunk_f32.len().max(1) as f32).sqrt();
                            if rms >= 0.012 {
                                last_voice_reader
                                    .store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                            }

                            {
                                let mut guard = buf_clone.lock().unwrap();
                                if guard.len() < MAX_RECORDING_SAMPLES {
                                    let room = MAX_RECORDING_SAMPLES - guard.len();
                                    let take = room.min(chunk_f32.len());
                                    guard.extend_from_slice(&chunk_f32[..take]);
                                    if take > 0 {
                                        if let Some(ref ftx) = final_tx {
                                            let _ = ftx.send(chunk_f32[..take].to_vec());
                                        }
                                    }
                                }
                            }

                            if let Some(ref tx) = stream_tx {
                                if !stop_reader.load(Ordering::Relaxed) {
                                    let _ = tx.try_send(chunk_f32.clone());
                                }
                            }

                            if !stop_reader.load(Ordering::Relaxed)
                                && last_emit.elapsed() >= Duration::from_millis(45)
                            {
                                last_emit = Instant::now();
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

        let streamer = if let (Some(rx), Some(lm)) = (stream_rx, loaded) {
            let registry = Arc::clone(&lm.registry);
            let lid = lm.lid.clone();
            let req_lang = cfg.lang.clone();
            let pref_variants = cfg.preferred_variants();
            let stop_stream = Arc::clone(&stop_flag);
            let bcast_stream = broadcaster.clone();
            let shared_auto_lang_stream = Arc::clone(&shared_auto_lang);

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
                                        if (next_lid_idx == 2 && p >= 0.85)
                                            || (next_lid_idx == 3 && p >= 0.60)
                                        {
                                            let mut slot = shared_auto_lang_stream.lock().unwrap();
                                            if slot.is_none() {
                                                *slot = Some(target.clone());
                                            }
                                        }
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
                                                all_pcm = Vec::new();
                                            }
                                            continue;
                                        }
                                    }
                                    if next_lid_idx >= lid_checkpoints.len() {
                                        all_pcm = Vec::new();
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
            child: child_arc,
            buf,
            reader: Some(reader),
            streamer,
            finalizer,
            cold_loader,
            stop_flag,
            cancel_flag,
            last_voice_ms,
            started,
            ducker,
            playback_job,
            playback_active,
        })
    }

    fn restore_playback(&mut self) {
        if self.playback_active {
            self.playback_active = false;
            let action = self
                .playback_job
                .take()
                .and_then(|h| h.join().ok())
                .unwrap_or(PlaybackAction::None);
            self.ducker.restore_action(action);
        }
    }

    /// Stops capture. With `drain_tail` (normal release) also returns the incrementally decoded
    /// final transcript when available and any pending cold-wake model loader handle.
    fn stop(
        mut self,
        drain_tail: bool,
    ) -> (
        Vec<f32>,
        Duration,
        Option<FinalResult>,
        Option<JoinHandle<Result<LoadedModels, String>>>,
    ) {
        let dur = self.started.elapsed();
        if !drain_tail {
            self.cancel_flag.store(true, Ordering::SeqCst);
        }
        self.stop_flag.store(true, Ordering::SeqCst);
        if drain_tail {
            // Wait at least 60 ms to flush PipeWire's 40 ms buffer, then exit early once 120 ms of
            // post-speech silence has elapsed (capped at 160 ms total).
            let tail_start = Instant::now();
            thread::sleep(Duration::from_millis(60));
            while tail_start.elapsed() < Duration::from_millis(160) {
                let now_ms = self.started.elapsed().as_millis() as u64;
                let last_v = self.last_voice_ms.load(Ordering::Relaxed);
                if now_ms >= last_v.saturating_add(120) {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Restore ducked/paused/muted media immediately once capture ends, without waiting on decoding.
        self.restore_playback();
        // Reader exit drops the finalizer's sender, which tells it the audio has ended.
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
        let t_tail = Instant::now();
        let fin = if drain_tail {
            self.finalizer
                .take()
                .and_then(|h| h.join().ok())
                .flatten()
                .map(|(words, lang)| (words, lang, t_tail.elapsed().as_millis()))
        } else {
            self.finalizer.take();
            None
        };
        if let Some(h) = self.streamer.take() {
            let _ = h.join();
        }
        let cold_loader = self.cold_loader.take();
        let samples = std::mem::take(&mut *self.buf.lock().unwrap());
        (samples, dur, fin, cold_loader)
    }
}

// ---------- Incremental Final Transcription (decode while speaking) ----------

/// Voiced audio for high-confidence early auto-LID commit (2.0 s, matching streamer checkpoint 2).
const FINAL_LID_EARLY_VOICED: usize = 32_000;
/// Voiced audio needed before auto language detection commits unconditionally (same 4 s as streamer checkpoint 3).
const FINAL_LID_MIN_VOICED: usize = 64_000;
/// Re-probe language detection after every extra second of audio until it commits.
const FINAL_LID_PROBE_STEP: usize = 16_000;
/// Commit a language after this much audio even if speech is sparse, so probing never repeats forever.
const FINAL_LID_MAX_WAIT: usize = 16_000 * 20;
/// Pull decoded pieces every 0.32 s of new audio.
const FINAL_POLL_SAMPLES: usize = 5_120;

struct IncrementalFinal<'m> {
    registry: &'m ModelRegistry,
    lid: Option<&'m tinyasr::lid::Model>,
    pref: HashMap<String, String>,
    last_det: String,
    beam: usize,
    hotwords: Vec<String>,
    shared_auto_lang: Option<Arc<Mutex<Option<String>>>>,
    lang: Option<String>,
    pre: Vec<f32>,
    next_probe: usize,
    tr: Option<Transcription<'m>>,
    exact_lang: String,
    words: Vec<Word>,
    since_poll: usize,
    failed: bool,
}

impl<'m> IncrementalFinal<'m> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        registry: &'m ModelRegistry,
        lid: Option<&'m tinyasr::lid::Model>,
        req_lang: &str,
        pref: HashMap<String, String>,
        last_det: String,
        beam: usize,
        hotwords: Vec<String>,
        shared_auto_lang: Option<Arc<Mutex<Option<String>>>>,
    ) -> Self {
        let mut failed = false;
        let lang = if req_lang == "auto" {
            let cands = &registry.lid_candidates;
            if cands.len() <= 1 {
                Some(registry.resolve_variant(
                    cands.first().map(String::as_str).unwrap_or("en"),
                    &pref,
                ))
            } else if lid.is_none() {
                Some(registry.resolve_variant(&last_det, &pref))
            } else {
                None
            }
        } else {
            let norm = registry.normalize_lang(req_lang);
            failed = norm.is_none();
            norm
        };
        let mut s = Self {
            registry,
            lid,
            pref,
            last_det,
            beam,
            hotwords,
            shared_auto_lang,
            lang,
            pre: Vec::new(),
            next_probe: FINAL_LID_EARLY_VOICED,
            tr: None,
            exact_lang: String::new(),
            words: Vec::new(),
            since_poll: 0,
            failed,
        };
        if s.lang.is_some() && !s.failed {
            s.begin();
        }
        s
    }

    fn adopt_shared_lang(&mut self) {
        if self.lang.is_none() {
            if let Some(shared) = self.shared_auto_lang.as_ref() {
                if let Some(lang) = shared.lock().unwrap().clone() {
                    self.lang = Some(lang);
                }
            }
        }
    }

    fn push(&mut self, chunk: &[f32]) {
        if self.failed || chunk.is_empty() {
            return;
        }
        if let Some(tr) = self.tr.as_mut() {
            tr.push(chunk);
            self.since_poll += chunk.len();
            if self.since_poll >= FINAL_POLL_SAMPLES {
                self.since_poll = 0;
                while let Some(piece) = tr.next() {
                    self.words.extend(piece);
                }
            }
            return;
        }
        self.pre.extend_from_slice(chunk);
        self.adopt_shared_lang();
        if self.lang.is_none() && self.pre.len() >= self.next_probe {
            self.probe_lang();
        }
        if self.lang.is_some() {
            self.begin();
        }
    }

    fn probe_lang(&mut self) {
        self.next_probe = self.pre.len() + FINAL_LID_PROBE_STEP;
        let Some(lid) = self.lid else {
            return;
        };
        let speech = lid.speech(&self.pre);
        let voiced = speech.as_ref().map_or(0, Vec::len);
        if voiced >= FINAL_LID_EARLY_VOICED && voiced < FINAL_LID_MIN_VOICED {
            if let Some(ref s) = speech {
                let cands: Vec<&str> =
                    self.registry.lid_candidates.iter().map(String::as_str).collect();
                if let Some((det, p)) = lid.detect(s, &cands) {
                    if p >= 0.85 {
                        self.lang = Some(self.registry.resolve_variant(&det, &self.pref));
                        return;
                    }
                }
            }
            if self.pre.len() < FINAL_LID_MAX_WAIT {
                return;
            }
        }
        if voiced >= FINAL_LID_MIN_VOICED || self.pre.len() >= FINAL_LID_MAX_WAIT {
            self.lang = Some(detect_auto_lang(
                self.registry,
                lid,
                &self.pre,
                speech,
                &self.pref,
                &self.last_det,
            ));
        }
    }

    fn begin(&mut self) {
        let Some(lang) = self.lang.clone() else {
            return;
        };
        let registry: &'m ModelRegistry = self.registry;
        let Some((model, exact)) = registry.model_for(&lang) else {
            self.failed = true;
            return;
        };
        let mut tr = match Transcription::new(model, &exact, self.beam) {
            Ok(t) => t,
            Err(_) => {
                self.failed = true;
                return;
            }
        };
        if !self.hotwords.is_empty() {
            let refs: Vec<&str> = self.hotwords.iter().map(String::as_str).collect();
            tr.set_context_phrases(&refs, tinyasr::DEFAULT_CONTEXT_SCORE);
        }
        let pre = std::mem::take(&mut self.pre);
        if !pre.is_empty() {
            tr.push(&pre);
            while let Some(piece) = tr.next() {
                self.words.extend(piece);
            }
        }
        self.exact_lang = exact;
        self.tr = Some(tr);
    }

    /// End of audio: decode what is left. `None` if no language was committed yet (short clip) or
    /// setup failed, in which case the caller falls back to the one-shot path over the whole clip.
    fn finish(mut self) -> Option<(Vec<Word>, String)> {
        if self.failed {
            return None;
        }
        if self.tr.is_none() {
            self.adopt_shared_lang();
            if self.lang.is_some() {
                self.begin();
            }
        }
        let mut tr = self.tr.take()?;
        tr.finish();
        while let Some(piece) = tr.next() {
            self.words.extend(piece);
        }
        Some((self.words, self.exact_lang))
    }
}

// ---------- Shared Engine State ----------

#[derive(Clone)]
struct LoadedModels {
    registry: Arc<ModelRegistry>,
    lid: Option<Arc<tinyasr::lid::Model>>,
}

fn load_models(models_dir: &Path, threads: usize) -> Result<LoadedModels, String> {
    let (registry_raw, vad_bytes) = ModelRegistry::load(models_dir, threads)?;
    let registry = Arc::new(registry_raw);

    let lid_gz_path = models_dir.join("tinylid.bin.gz");
    let lid = if lid_gz_path.exists() {
        let lid_core = find_official_core("tinylid.bin")
            .ok_or_else(|| "internal error: missing pinned LID metadata".to_string())?;
        let lid_bytes =
            load_verified_gz_bytes(&lid_gz_path, lid_core.gz_size, lid_core.gz_sha256)?;
        let mut m = tinyasr::lid::Model::from_bytes(&lid_bytes)
            .map_err(|e| format!("load {}: {e}", lid_gz_path.display()))?;
        m.set_vad(&vad_bytes)
            .map_err(|e| format!("lid set_vad: {e}"))?;
        m.set_threads(threads);
        Some(Arc::new(m))
    } else {
        None
    };

    Ok(LoadedModels { registry, lid })
}

struct Engine {
    loaded: Option<LoadedModels>,
    models_dir: PathBuf,
    available_langs: Vec<String>,
    langs_json: String,
    pack_count: usize,
    sounds: SoundFiles,
    threads: usize,
    has_superwhisper: bool,
    cfg: ConfigState,
    hotwords: Vec<String>,
    replacements: Vec<(String, String)>,
    stats: extras::UsageStats,
    recording: Option<Recording>,
    ducker: Arc<MediaDuckManager>,
    broadcaster: Broadcaster,
    phase: String,
    transcribing: bool,
    cancelling: bool,
    last_activity: Instant,
    last_detected_lang: String,
    last_text: String,
    last_lang: String,
    last_ms: u128,
    last_dur: f32,
    recording_history_gen: u64,
    recording_history_enabled: bool,
}

impl Engine {
    fn load(models_dir: &Path, threads: usize) -> Result<Self, String> {
        let t0 = Instant::now();
        let lm = load_models(models_dir, threads)?;
        let available_langs = lm.registry.available_langs.clone();
        let langs_json = lm.registry.langs_json();
        let pack_count = lm.registry.models.len();

        let mut cfg = ConfigState::load();
        if !cfg.history_enabled {
            extras::clear_failed_audio_dir(&extras::failed_audio_dir());
        }
        if cfg.lang != "auto" && lm.registry.normalize_lang(&cfg.lang).is_none() {
            cfg.lang = "auto".to_string();
        }
        let hotwords = load_hotwords();
        let replacements = load_replacements();
        let sounds = ensure_sounds(&cfg.sound_style, cfg.sound_volume);
        let stats = extras::UsageStats::load();
        let has_superwhisper = command_in_path("superwhisper");
        let default_lang = available_langs
            .first()
            .cloned()
            .unwrap_or_else(|| "en".to_string());

        eprintln!(
            "[tinyasr-dictate] Loaded {} model pack(s) covering {} lang(s) in {:.0} ms (threads={}, lang={}, beam={}, indicator={}, glow={}, playback={})",
            pack_count,
            available_langs.len(),
            t0.elapsed().as_secs_f64() * 1000.0,
            threads,
            cfg.lang,
            cfg.beam,
            cfg.indicator,
            cfg.glow_color,
            cfg.playback_mode
        );

        Ok(Self {
            loaded: Some(lm),
            models_dir: models_dir.to_path_buf(),
            available_langs,
            langs_json,
            pack_count,
            sounds,
            threads,
            has_superwhisper,
            cfg,
            hotwords,
            replacements,
            stats,
            recording: None,
            ducker: Arc::new(MediaDuckManager::new()),
            broadcaster: Broadcaster::new(),
            phase: "idle".to_string(),
            transcribing: false,
            cancelling: false,
            last_activity: Instant::now(),
            last_detected_lang: default_lang,
            last_text: String::new(),
            last_lang: String::new(),
            last_ms: 0,
            last_dur: 0.0,
            recording_history_gen: 0,
            recording_history_enabled: false,
        })
    }

    fn ensure_loaded(&mut self) -> Result<LoadedModels, String> {
        self.last_activity = Instant::now();
        if let Some(ref lm) = self.loaded {
            return Ok(lm.clone());
        }
        let lm = load_models(&self.models_dir, self.threads)?;
        self.available_langs = lm.registry.available_langs.clone();
        self.langs_json = lm.registry.langs_json();
        self.pack_count = lm.registry.models.len();
        self.loaded = Some(lm.clone());
        release_free_memory();
        self.broadcast_state();
        Ok(lm)
    }

    fn state_json(&self) -> String {
        let (today_words, streak_days) = self.stats.live_today_and_streak();
        format!(
            "{{\"type\":\"state\",\"phase\":\"{}\",\"recording\":{},\"lang\":\"{}\",\"lang_label\":\"{}\",\"ar_dialect\":\"{}\",\"beam\":{},\"indicator\":\"{}\",\"glow_color\":\"{}\",\"live_preview\":{},\"sounds\":{},\"sound_style\":\"{}\",\"sound_volume\":{},\"duck\":{},\"playback_mode\":\"{}\",\"auto_paste\":{},\"smart_spacing\":{},\"confirm_paste\":{},\"auto_learn\":{},\"restore_clipboard\":{},\"history_enabled\":{},\"auto_unload_min\":{},\"models_loaded\":{},\"has_superwhisper\":{},\"mic\":\"{}\",\"threads\":{},\"vocab_count\":{},\"replace_count\":{},\"stats_dictations\":{},\"stats_words\":{},\"stats_today_words\":{},\"stats_streak\":{},\"last_text\":\"{}\",\"last_lang\":\"{}\",\"last_ms\":{},\"last_dur\":{:.2}}}",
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
            json_escape(&self.cfg.sound_style),
            self.cfg.sound_volume,
            self.cfg.duck,
            json_escape(&self.cfg.playback_mode),
            self.cfg.auto_paste,
            self.cfg.smart_spacing,
            self.cfg.confirm_paste,
            self.cfg.auto_learn,
            self.cfg.restore_clipboard,
            self.cfg.history_enabled,
            self.cfg.auto_unload_min,
            self.loaded.is_some(),
            self.has_superwhisper,
            json_escape(&self.cfg.mic),
            self.threads,
            self.hotwords.len(),
            self.replacements.len(),
            self.stats.total_dictations,
            self.stats.total_words,
            today_words,
            streak_days,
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

/// Trim leading and trailing silence using Silero VAD ranges while preserving internal pauses
/// for `Transcription`, and simultaneously build the concatenated voiced audio slice for LID.
fn trim_outer_silence_with_ranges<'a>(
    pcm: &'a [f32],
    ranges: &[(usize, usize)],
) -> (&'a [f32], Vec<f32>) {
    if ranges.is_empty() {
        return (&[], Vec::new());
    }
    let len = pcm.len();
    let first = ranges.first().unwrap().0.min(len);
    let last = ranges.last().unwrap().1.min(len).max(first);
    let total_voiced: usize = ranges
        .iter()
        .map(|&(s, e)| e.min(len).saturating_sub(s.min(len)))
        .sum();
    let mut voiced = Vec::with_capacity(total_voiced);
    for &(s, e) in ranges {
        let s = s.min(len);
        let e = e.min(len);
        if e > s {
            voiced.extend_from_slice(&pcm[s..e]);
        }
    }
    (&pcm[first..last], voiced)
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

    let (decode_pcm, voiced_opt): (&[f32], Option<Vec<f32>>) = if let Some(lid_model) = lid {
        match lid_model.speech_ranges(pcm) {
            Some(ranges) => {
                if ranges.is_empty() {
                    return Ok((
                        String::new(),
                        last_detected_lang.to_string(),
                        t0.elapsed().as_millis(),
                    ));
                }
                let (trimmed, voiced) = trim_outer_silence_with_ranges(pcm, &ranges);
                (trimmed, Some(voiced))
            }
            None => (pcm, None),
        }
    } else {
        (pcm, None)
    };

    let resolved_lang: String = if req_lang == "auto" {
        let cands: Vec<&str> = registry.lid_candidates.iter().map(String::as_str).collect();
        if cands.len() <= 1 {
            registry.resolve_variant(cands.first().copied().unwrap_or("en"), pref_variants)
        } else if let Some(lid_model) = lid {
            detect_auto_lang(
                registry,
                lid_model,
                decode_pcm,
                voiced_opt,
                pref_variants,
                last_detected_lang,
            )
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

    for chunk in decode_pcm.chunks(80_000) {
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

/// Auto language detection over `pcm` (its voiced part when long enough), restricted to installed packs.
fn detect_auto_lang(
    registry: &ModelRegistry,
    lid_model: &tinyasr::lid::Model,
    pcm: &[f32],
    speech: Option<Vec<f32>>,
    pref_variants: &HashMap<String, String>,
    last_detected_lang: &str,
) -> String {
    let cands: Vec<&str> = registry.lid_candidates.iter().map(String::as_str).collect();
    let speech = speech.unwrap_or_else(|| pcm.to_vec());
    let probe = if speech.len() >= 3200 { speech.as_slice() } else { pcm };
    if let Some((detected, _prob)) = lid_model.detect(probe, &cands) {
        return registry.resolve_variant(&detected, pref_variants);
    }
    let probs = lid_model.predict_parallel(probe, tinyasr::lid::Mode::Fast);
    let restricted = lid_model.restrict(&probs, &cands);
    match lid_model.top(&restricted, 1).into_iter().next() {
        Some((top_lang, top_p)) if top_p >= 0.65 => registry.resolve_variant(top_lang, pref_variants),
        _ => registry.resolve_variant(last_detected_lang, pref_variants),
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" {
    fn malloc_trim(pad: usize) -> i32;
    fn mallopt(param: i32, value: i32) -> i32;
}

/// Bound glibc per-thread malloc arenas before spawning threads so repeated IPC requests and
/// recordings do not accumulate idle multi-megabyte arenas.
fn configure_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: glibc mallopt(M_ARENA_MAX, 2) is safe to call at startup before spawning worker threads.
    unsafe {
        const M_ARENA_MAX: i32 = -8;
        mallopt(M_ARENA_MAX, 2);
    }
}

/// Hand freed heap pages back to the OS after model loading or a dictation.
fn release_free_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: glibc malloc_trim only releases unused pages; it is thread-safe and has no preconditions.
    unsafe {
        malloc_trim(0);
    }
}

fn handle_start(eng: &mut Engine, device_override: Option<&str>) -> String {
    if eng.recording.is_some() {
        return "ALREADY_RECORDING\n".to_string();
    }
    if eng.transcribing || eng.cancelling {
        return "BUSY transcribing\n".to_string();
    }
    eng.last_activity = Instant::now();
    // If models were unloaded while idle, start capture immediately and reload them in parallel.
    let loaded = eng.loaded.clone();
    let cold_loader = if loaded.is_none() {
        let dir = eng.models_dir.clone();
        let threads = eng.threads;
        Some(thread::spawn(move || load_models(&dir, threads)))
    } else {
        None
    };
    match Recording::start(
        &eng.cfg,
        device_override,
        eng.last_detected_lang.clone(),
        eng.hotwords.clone(),
        eng.replacements.clone(),
        loaded,
        cold_loader,
        eng.broadcaster.clone(),
        Arc::clone(&eng.ducker),
    ) {
        Ok(rec) => {
            LEARN_GEN.fetch_add(1, Ordering::SeqCst);
            eng.recording_history_gen = HISTORY_GEN.load(Ordering::SeqCst);
            eng.recording_history_enabled = eng.cfg.history_enabled;
            eng.recording = Some(rec);
            eng.phase = "recording".to_string();
            eng.broadcast_state();
            play_sound(&eng.sounds.start, eng.cfg.sounds_active());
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

fn save_failed_dictation(
    eng_bg: &Arc<Mutex<Engine>>,
    pcm: &[f32],
    dur_s: f32,
    err: &str,
    expected_history_gen: u64,
    rec_hist_enabled: bool,
) {
    if pcm.len() < 2400 || !rec_hist_enabled {
        return;
    }
    if HISTORY_GEN.load(Ordering::SeqCst) != expected_history_gen
        || !eng_bg.lock().unwrap().cfg.history_enabled
    {
        return;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Encode in memory first; check history_enabled + generation under lock before touching disk.
    let wav_bytes = extras::encode_wav_16k_mono(pcm);
    let eng = eng_bg.lock().unwrap();
    let _io = HISTORY_IO_LOCK.lock().unwrap();
    if !eng.cfg.history_enabled || HISTORY_GEN.load(Ordering::SeqCst) != expected_history_gen {
        return;
    }
    if let Some(fname) = extras::write_failed_wav_bytes_checked(
        &extras::failed_audio_dir(),
        eng.cfg.history_enabled,
        &HISTORY_GEN,
        expected_history_gen,
        ts,
        &wav_bytes,
    ) {
        append_failed_history_locked(ts, dur_s, err, &fname);
    }
}

fn handle_stop(engine_arc: &Arc<Mutex<Engine>>) -> String {
    let (rec, cfg, loaded_opt, hotwords, replacements, last_det, sounds, broadcaster, expected_history_gen, rec_hist_enabled) = {
        let mut eng = engine_arc.lock().unwrap();
        let Some(rec) = eng.recording.take() else {
            return "NOT_RECORDING\n".to_string();
        };
        eng.transcribing = true;
        eng.last_activity = Instant::now();
        eng.phase = "transcribing".to_string();
        eng.broadcast_state();
        (
            rec,
            eng.cfg.clone(),
            eng.loaded.clone(),
            eng.hotwords.clone(),
            eng.replacements.clone(),
            eng.last_detected_lang.clone(),
            eng.sounds.clone(),
            eng.broadcaster.clone(),
            eng.recording_history_gen,
            eng.recording_history_enabled,
        )
    };

    let eng_bg = Arc::clone(engine_arc);
    thread::spawn(move || {
        struct TrimOnExit;
        impl Drop for TrimOnExit {
            fn drop(&mut self) {
                release_free_memory();
            }
        }
        let _trim = TrimOnExit;

        let (pcm, dur, fin, cold_loader) = rec.stop(true);
        let dur_s = dur.as_secs_f32();
        play_sound(&sounds.stop, cfg.sounds_active());

        // Resolve models if woken from idle auto-unload.
        let loaded = match (loaded_opt, cold_loader) {
            (Some(lm), _) => lm,
            (None, Some(h)) => match h.join().map_err(|_| "model loader panicked".to_string()).and_then(|r| r) {
                Ok(lm) => {
                    let mut eng = eng_bg.lock().unwrap();
                    eng.available_langs = lm.registry.available_langs.clone();
                    eng.langs_json = lm.registry.langs_json();
                    eng.pack_count = lm.registry.models.len();
                    eng.loaded = Some(lm.clone());
                    lm
                }
                Err(e) => {
                    save_failed_dictation(
                        &eng_bg,
                        &pcm,
                        dur_s,
                        &e,
                        expected_history_gen,
                        rec_hist_enabled && cfg.history_enabled,
                    );
                    let mut eng = eng_bg.lock().unwrap();
                    eng.transcribing = false;
                    eng.phase = "idle".to_string();
                    eng.broadcast_state();
                    notify("TinyASR Error", &e, 4000);
                    return;
                }
            },
            (None, None) => {
                let res = eng_bg.lock().unwrap().ensure_loaded();
                match res {
                    Ok(lm) => lm,
                    Err(e) => {
                        save_failed_dictation(
                            &eng_bg,
                            &pcm,
                            dur_s,
                            &e,
                            expected_history_gen,
                            rec_hist_enabled && cfg.history_enabled,
                        );
                        let mut eng = eng_bg.lock().unwrap();
                        eng.transcribing = false;
                        eng.phase = "idle".to_string();
                        eng.broadcast_state();
                        notify("TinyASR Error", &e, 4000);
                        return;
                    }
                }
            }
        };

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
        let mode = if fin.is_some() { "incremental" } else { "full" };
        let result = match fin {
            Some((words, lang, ms)) => Ok((
                apply_replacements_with(&join_words(&words), &replacements),
                lang,
                ms,
            )),
            None => run_transcription_job(
                &loaded.registry,
                loaded.lid.as_deref(),
                &pcm,
                &cfg.lang,
                &pref_variants,
                &last_det,
                cfg.beam,
                &hotwords,
                &replacements,
            ),
        };
        if let Ok((_, ref lang, ms)) = result {
            eprintln!(
                "[tinyasr-dictate] final={mode} lang={lang} audio={:.2}s decode_after_release={ms}ms",
                dur_s
            );
        }
        match result {
            Ok((mut text, lang, ms)) => {
                // Transcription succeeded: drop raw mic PCM immediately so clipboard/paste errors never write audio to disk.
                drop(pcm);
                if text.is_empty() {
                    let mut eng = eng_bg.lock().unwrap();
                    eng.transcribing = false;
                    eng.last_activity = Instant::now();
                    eng.phase = "idle".to_string();
                    eng.broadcast_state();
                    if !broadcaster.has_clients() {
                        notify("TinyASR", "No speech detected", 1800);
                    }
                    return;
                }

                // Query active window + AT-SPI cursor context for smart spacing, casing, and paste routing.
                let active_win = if cfg.auto_paste {
                    extras::query_active_window()
                } else {
                    None
                };
                let is_sensitive_win = active_win
                    .as_ref()
                    .is_some_and(|w| extras::is_sensitive_window_class(&w.class));
                let cursor_ctx = if cfg.auto_paste && cfg.smart_spacing && !is_sensitive_win {
                    active_win.as_ref().and_then(|w| extras::atspi_cursor(w.pid))
                } else {
                    None
                };
                if let Some(ref ctx) = cursor_ctx {
                    text = extras::apply_cursor_context(&text, ctx, &hotwords);
                }
                let chars_before = cursor_ctx.as_ref().and_then(|c| c.chars);

                let paste_res = copy_and_paste(
                    &text,
                    cfg.auto_paste,
                    cfg.restore_clipboard,
                    cfg.confirm_paste,
                    active_win.as_ref(),
                    chars_before,
                );
                let paste_check = match paste_res {
                    Ok(pc) => pc,
                    Err(e) => {
                        let save_text = {
                            let mut eng = eng_bg.lock().unwrap();
                            let _io = HISTORY_IO_LOCK.lock().unwrap();
                            let save_text = rec_hist_enabled
                                && cfg.history_enabled
                                && eng.cfg.history_enabled
                                && HISTORY_GEN.load(Ordering::SeqCst) == expected_history_gen;
                            eng.transcribing = false;
                            eng.last_activity = Instant::now();
                            eng.phase = "idle".to_string();
                            if save_text {
                                append_history_locked(&lang, dur_s, ms, &text);
                                eng.last_text = text.clone();
                                eng.last_lang = lang.clone();
                                eng.last_detected_lang = lang.clone();
                                eng.last_ms = ms;
                                eng.last_dur = dur_s;
                            } else {
                                eng.last_text.clear();
                                eng.last_lang.clear();
                                eng.last_ms = 0;
                                eng.last_dur = 0.0;
                            }
                            eng.broadcast_state();
                            save_text
                        };
                        if save_text {
                            notify(
                                "TinyASR Paste Error",
                                &format!("{e} (text saved to history)"),
                                4000,
                            );
                        } else {
                            notify("TinyASR Paste Error", &e, 4000);
                        }
                        return;
                    }
                };

                let save_hist = {
                    let mut eng = eng_bg.lock().unwrap();
                    let _io = HISTORY_IO_LOCK.lock().unwrap();
                    let save_hist = rec_hist_enabled
                        && cfg.history_enabled
                        && eng.cfg.history_enabled
                        && HISTORY_GEN.load(Ordering::SeqCst) == expected_history_gen;
                    if save_hist {
                        append_history_locked(&lang, dur_s, ms, &text);
                        eng.last_text = text.clone();
                        eng.last_lang = lang.clone();
                        eng.last_ms = ms;
                        eng.last_dur = dur_s;
                    } else {
                        eng.last_text.clear();
                        eng.last_lang.clear();
                        eng.last_ms = 0;
                        eng.last_dur = 0.0;
                    }
                    eng.transcribing = false;
                    eng.last_activity = Instant::now();
                    eng.last_detected_lang = lang.clone();
                    eng.stats.record(dur_s, &text);
                    eng.phase = "done".to_string();
                    eng.broadcast_state();
                    eng.phase = "idle".to_string();
                    save_hist
                };

                // Auto-learn small user corrections right after paste lands in a non-sensitive editor.
                if cfg.auto_learn
                    && save_hist
                    && paste_check == extras::PasteCheck::Landed
                    && !is_sensitive_win
                {
                    if let Some(win) = active_win {
                        let eng_learn = Arc::clone(&eng_bg);
                        let pasted_snap = text.clone();
                        let learn_gen = LEARN_GEN.load(Ordering::SeqCst);
                        thread::spawn(move || {
                            let Some((before, after)) =
                                extras::atspi_watch_edits(&win, &pasted_snap, 12)
                            else {
                                return;
                            };
                            if LEARN_GEN.load(Ordering::SeqCst) != learn_gen
                                || HISTORY_GEN.load(Ordering::SeqCst) != expected_history_gen
                            {
                                return;
                            }
                            let corrections =
                                extras::extract_corrections(&pasted_snap, &before, &after);
                            if corrections.is_empty() {
                                return;
                            }
                            let mut learned_count = 0usize;
                            {
                                let mut eng = eng_learn.lock().unwrap();
                                if !eng.cfg.auto_learn
                                    || !eng.cfg.history_enabled
                                    || LEARN_GEN.load(Ordering::SeqCst) != learn_gen
                                    || HISTORY_GEN.load(Ordering::SeqCst) != expected_history_gen
                                {
                                    return;
                                }
                                let mut hw_dirty = false;
                                let mut rep_dirty = false;
                                for (from, to) in corrections {
                                    if !eng
                                        .hotwords
                                        .iter()
                                        .any(|w| w.eq_ignore_ascii_case(&to))
                                        && eng.hotwords.len() < MAX_VOCAB_ENTRIES
                                    {
                                        eng.hotwords.push(to.clone());
                                        hw_dirty = true;
                                    }
                                    if !eng
                                        .replacements
                                        .iter()
                                        .any(|(ef, _)| ef.eq_ignore_ascii_case(&from))
                                        && eng.replacements.len() < MAX_REPLACE_ENTRIES
                                    {
                                        eng.replacements.push((from.clone(), to.clone()));
                                        rep_dirty = true;
                                        learned_count += 1;
                                    }
                                }
                                if hw_dirty {
                                    save_hotwords(&eng.hotwords);
                                }
                                if rep_dirty {
                                    save_replacements(&eng.replacements);
                                }
                                if hw_dirty || rep_dirty {
                                    eng.broadcast_state();
                                }
                            }
                            if learned_count > 0 {
                                notify(
                                    "TinyASR Vocabulary",
                                    &format!("Learned {learned_count} vocabulary update(s)"),
                                    2800,
                                );
                            }
                        });
                    }
                }

                if !broadcaster.has_clients() || cfg.indicator == "off" {
                    let body = if cfg.auto_paste {
                        "Dictation pasted"
                    } else {
                        "Dictation copied to clipboard"
                    };
                    notify(
                        &format!("✓ TinyASR ({}, {:.1}s → {} ms)", lang, dur_s, ms),
                        body,
                        2600,
                    );
                }
            }
            Err(e) => {
                save_failed_dictation(
                    &eng_bg,
                    &pcm,
                    dur_s,
                    &e,
                    expected_history_gen,
                    rec_hist_enabled && cfg.history_enabled,
                );
                let mut eng = eng_bg.lock().unwrap();
                eng.transcribing = false;
                eng.last_activity = Instant::now();
                eng.phase = "idle".to_string();
                eng.broadcast_state();
                notify("TinyASR Error", &e, 4000);
            }
        }
    });

    "OK transcribing\n".to_string()
}

fn handle_cancel(engine_arc: &Arc<Mutex<Engine>>) -> String {
    let rec_opt = {
        let mut eng = engine_arc.lock().unwrap();
        let rec = eng.recording.take();
        if rec.is_some() {
            eng.cancelling = true;
        }
        rec
    };
    if let Some(rec) = rec_opt {
        let _ = rec.stop(false);
        release_free_memory();
        let (cancel_wav, sounds_active, has_clients) = {
            let mut eng = engine_arc.lock().unwrap();
            eng.cancelling = false;
            eng.last_activity = Instant::now();
            if eng.recording.is_none() && !eng.transcribing {
                eng.phase = "idle".to_string();
            }
            eng.broadcast_state();
            (
                eng.sounds.cancel.clone(),
                eng.cfg.sounds_active(),
                eng.broadcaster.has_clients(),
            )
        };
        play_sound(&cancel_wav, sounds_active);
        if !has_clients {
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
        "start" => {
            let mut dev_override: Option<&str> = None;
            if parts.len() >= 3 && parts[1] == "--device" {
                dev_override = Some(parts[2]);
            }
            handle_start(&mut engine_arc.lock().unwrap(), dev_override)
        }
        "stop" => handle_stop(engine_arc),
        "toggle" => {
            let is_rec = engine_arc.lock().unwrap().recording.is_some();
            if is_rec {
                handle_stop(engine_arc)
            } else {
                handle_start(&mut engine_arc.lock().unwrap(), None)
            }
        }
        "cancel" => handle_cancel(engine_arc),
        "unload" => {
            let mut eng = engine_arc.lock().unwrap();
            if eng.recording.is_some() || eng.transcribing {
                return "BUSY recording or transcribing\n".to_string();
            }
            eng.loaded = None;
            release_free_memory();
            eng.broadcast_state();
            "OK unloaded\n".to_string()
        }
        "load" => {
            let mut eng = engine_arc.lock().unwrap();
            match eng.ensure_loaded() {
                Ok(_) => format!("OK loaded packs={}\n", eng.pack_count),
                Err(e) => format!("ERR {e}\n"),
            }
        }
        "read" => {
            let text = engine_arc.lock().unwrap().last_text.clone();
            if text.is_empty() {
                "ERR no recent dictation\n".to_string()
            } else {
                format!("{text}\n")
            }
        }
        "stats" => format!("{}\n", engine_arc.lock().unwrap().stats.to_json()),
        "state-json" => format!("{}\n", engine_arc.lock().unwrap().state_json()),
        "langs" => format!("{}\n", engine_arc.lock().unwrap().langs_json),
        "mics" => {
            let (favs, ignored) = {
                let eng = engine_arc.lock().unwrap();
                (eng.cfg.favorite_mics.clone(), eng.cfg.ignored_mics.clone())
            };
            format!("{}\n", list_mics_json(&favs, &ignored))
        }
        "mic" => {
            let sub = parts.get(1).copied().unwrap_or("list");
            match sub {
                "list" => {
                    let (favs, ignored) = {
                        let eng = engine_arc.lock().unwrap();
                        (eng.cfg.favorite_mics.clone(), eng.cfg.ignored_mics.clone())
                    };
                    format!("{}\n", list_mics_json(&favs, &ignored))
                }
                "favorite" => {
                    let Some(name) = parts.get(2).copied() else {
                        return "ERR usage: mic favorite <name>\n".to_string();
                    };
                    if !is_valid_mic_name(name) {
                        return "ERR invalid microphone identifier\n".to_string();
                    }
                    let mut eng = engine_arc.lock().unwrap();
                    let enabled = if let Some(pos) = eng.cfg.favorite_mics.iter().position(|m| m == name) {
                        eng.cfg.favorite_mics.remove(pos);
                        false
                    } else {
                        eng.cfg.favorite_mics.push(name.to_string());
                        eng.cfg.ignored_mics.retain(|m| m != name);
                        true
                    };
                    eng.cfg.save();
                    eng.broadcast_state();
                    format!("OK favorite={name} enabled={enabled}\n")
                }
                "ignore" => {
                    let Some(name) = parts.get(2).copied() else {
                        return "ERR usage: mic ignore <name>\n".to_string();
                    };
                    if !is_valid_mic_name(name) {
                        return "ERR invalid microphone identifier\n".to_string();
                    }
                    let mut eng = engine_arc.lock().unwrap();
                    let enabled = if let Some(pos) = eng.cfg.ignored_mics.iter().position(|m| m == name) {
                        eng.cfg.ignored_mics.remove(pos);
                        false
                    } else {
                        eng.cfg.ignored_mics.push(name.to_string());
                        eng.cfg.favorite_mics.retain(|m| m != name);
                        true
                    };
                    eng.cfg.save();
                    eng.broadcast_state();
                    format!("OK ignored={name} enabled={enabled}\n")
                }
                "keep-ready" => {
                    let arg = parts.get(2).copied().unwrap_or("status");
                    match arg {
                        "on" | "true" | "1" => match extras::set_keep_mic_ready(true) {
                            Ok(s) => s,
                            Err(e) => format!("ERR {e}\n"),
                        },
                        "off" | "false" | "0" => match extras::set_keep_mic_ready(false) {
                            Ok(s) => s,
                            Err(e) => format!("ERR {e}\n"),
                        },
                        "status" => format!(
                            "OK keep_mic_ready={}\n",
                            if extras::wireplumber_keep_ready_path().exists() {
                                "on"
                            } else {
                                "off"
                            }
                        ),
                        _ => "ERR usage: mic keep-ready <on|off|status>\n".to_string(),
                    }
                }
                _ => "ERR usage: mic <list|favorite <name>|ignore <name>|keep-ready <on|off|status>>\n".to_string(),
            }
        }
        "sound" => {
            if parts.get(1).copied() == Some("preview") {
                let which = parts.get(2).copied().unwrap_or("start");
                let eng = engine_arc.lock().unwrap();
                let path = match which {
                    "stop" => &eng.sounds.stop,
                    "cancel" => &eng.sounds.cancel,
                    _ => &eng.sounds.start,
                };
                play_sound(path, eng.cfg.sound_style != "off" && eng.cfg.sound_volume > 0);
                format!("OK preview {which}\n")
            } else {
                "ERR usage: sound preview <start|stop|cancel>\n".to_string()
            }
        }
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
                for c in &eng.available_langs {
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
            } else {
                let lm = match eng.ensure_loaded() {
                    Ok(lm) => lm,
                    Err(e) => return format!("ERR {e}\n"),
                };
                match lm.registry.normalize_lang(arg) {
                    Some(norm) => norm,
                    None => return format!("ERR language '{arg}' is not installed\n"),
                }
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
                "sound_style"
                    if matches!(val, "simple" | "classic" | "mechanical" | "off") =>
                {
                    eng.cfg.sound_style = val.to_string();
                    eng.sounds = ensure_sounds(&eng.cfg.sound_style, eng.cfg.sound_volume);
                }
                "sound_volume" => match val.parse::<u8>() {
                    Ok(v) if v <= 100 => {
                        eng.cfg.sound_volume = v;
                        eng.sounds = ensure_sounds(&eng.cfg.sound_style, eng.cfg.sound_volume);
                    }
                    _ => return "ERR sound_volume must be 0..100\n".to_string(),
                },
                "duck" => match parse_bool(val) {
                    Some(b) => {
                        eng.cfg.duck = b;
                        eng.cfg.playback_mode = if b { "duck" } else { "keep" }.to_string();
                    }
                    None => return "ERR boolean expected\n".to_string(),
                },
                "playback_mode" if matches!(val, "duck" | "pause" | "mute" | "keep") => {
                    eng.cfg.playback_mode = val.to_string();
                    eng.cfg.duck = val == "duck";
                }
                "auto_paste" => match parse_bool(val) {
                    Some(b) => eng.cfg.auto_paste = b,
                    None => return "ERR boolean expected\n".to_string(),
                },
                "smart_spacing" => match parse_bool(val) {
                    Some(b) => eng.cfg.smart_spacing = b,
                    None => return "ERR boolean expected\n".to_string(),
                },
                "confirm_paste" => match parse_bool(val) {
                    Some(b) => eng.cfg.confirm_paste = b,
                    None => return "ERR boolean expected\n".to_string(),
                },
                "auto_learn" => match parse_bool(val) {
                    Some(b) => {
                        eng.cfg.auto_learn = b;
                        if !b {
                            LEARN_GEN.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    None => return "ERR boolean expected\n".to_string(),
                },
                "restore_clipboard" => match parse_bool(val) {
                    Some(b) => eng.cfg.restore_clipboard = b,
                    None => return "ERR boolean expected\n".to_string(),
                },
                "history_enabled" => match parse_bool(val) {
                    Some(b) => {
                        eng.cfg.history_enabled = b;
                        if !b {
                            HISTORY_GEN.fetch_add(1, Ordering::SeqCst);
                            LEARN_GEN.fetch_add(1, Ordering::SeqCst);
                            let _io = HISTORY_IO_LOCK.lock().unwrap();
                            extras::clear_failed_audio_dir(&extras::failed_audio_dir());
                            eng.last_text.clear();
                            eng.last_lang.clear();
                            eng.last_ms = 0;
                            eng.last_dur = 0.0;
                        }
                    }
                    None => return "ERR boolean expected\n".to_string(),
                },
                "auto_unload_min" => match val.parse::<u32>() {
                    Ok(m) if m <= 120 => eng.cfg.auto_unload_min = m,
                    _ => return "ERR auto_unload_min must be 0..120\n".to_string(),
                },
                "mic" => {
                    if val.is_empty() {
                        eng.cfg.mic = "@DEFAULT_SOURCE@".to_string();
                    } else if is_valid_mic_name(val) {
                        eng.cfg.mic = val.to_string();
                    } else {
                        return "ERR invalid microphone identifier\n".to_string();
                    }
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
                    if phrase.chars().count() > MAX_PHRASE_CHARS {
                        return format!("ERR hotword exceeds {MAX_PHRASE_CHARS} characters\n");
                    }
                    if eng.hotwords.len() >= MAX_VOCAB_ENTRIES {
                        return format!("ERR vocabulary limit reached ({MAX_VOCAB_ENTRIES})\n");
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
                "pronounce" => {
                    if parts.len() < 4 {
                        return "ERR usage: vocab pronounce <word> <alias1, alias2>\n".to_string();
                    }
                    let word = sanitize_single_line(parts[2]);
                    let rest_pos = trimmed
                        .find(parts[2])
                        .map(|p| p + parts[2].len())
                        .unwrap_or(trimmed.len());
                    let aliases_raw = trimmed[rest_pos..].trim();
                    if word.is_empty() || word.chars().count() > MAX_PHRASE_CHARS {
                        return "ERR invalid target word\n".to_string();
                    }
                    if !eng.hotwords.iter().any(|w| w.eq_ignore_ascii_case(&word))
                        && eng.hotwords.len() < MAX_VOCAB_ENTRIES
                    {
                        eng.hotwords.push(word.clone());
                        save_hotwords(&eng.hotwords);
                    }
                    let mut added = 0usize;
                    for a_raw in aliases_raw.split(',') {
                        let a = sanitize_single_line(a_raw);
                        if a.is_empty() || a.chars().count() > MAX_PHRASE_CHARS {
                            continue;
                        }
                        if eng.replacements.len() >= MAX_REPLACE_ENTRIES
                            && !eng.replacements.iter().any(|(ef, _)| ef.eq_ignore_ascii_case(&a))
                        {
                            continue;
                        }
                        eng.replacements.retain(|(ef, _)| !ef.eq_ignore_ascii_case(&a));
                        eng.replacements.push((a, word.clone()));
                        added += 1;
                    }
                    save_replacements(&eng.replacements);
                    eng.broadcast_state();
                    format!("OK pronounce '{word}' ({added} alias(es))\n")
                }
                "suggest" => {
                    let (existing, include_history) = (eng.hotwords.clone(), eng.cfg.history_enabled);
                    let hist_gen = HISTORY_GEN.load(Ordering::SeqCst);
                    drop(eng);
                    let mut suggestions = extras::suggest_vocab_terms(&existing, None);
                    if include_history {
                        let hist_snap = {
                            let eng = engine_arc.lock().unwrap();
                            let _io = HISTORY_IO_LOCK.lock().unwrap();
                            if is_history_retry_valid(eng.cfg.history_enabled, &HISTORY_GEN, hist_gen) {
                                fs::read_to_string(history_path()).ok()
                            } else {
                                None
                            }
                        };
                        if let Some(ref hist) = hist_snap {
                            suggestions = extras::merge_history_vocab_suggestions(
                                suggestions,
                                &existing,
                                hist.as_str(),
                            );
                        }
                    }
                    let items: Vec<String> = suggestions
                        .iter()
                        .map(|w| format!("\"{}\"", json_escape(w)))
                        .collect();
                    format!("[{}]\n", items.join(","))
                }
                _ => "ERR usage: vocab <list|add|remove|pronounce|suggest> [phrase]\n".to_string(),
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
                    if f.chars().count() > MAX_PHRASE_CHARS || t.chars().count() > MAX_PHRASE_CHARS {
                        return format!("ERR replacement exceeds {MAX_PHRASE_CHARS} characters\n");
                    }
                    if eng.replacements.len() >= MAX_REPLACE_ENTRIES
                        && !eng.replacements.iter().any(|(ef, _)| ef.eq_ignore_ascii_case(&f))
                    {
                        return format!("ERR replacement limit reached ({MAX_REPLACE_ENTRIES})\n");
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
        "copy-last" => {
            let eng = engine_arc.lock().unwrap();
            if !eng.cfg.history_enabled || eng.last_text.is_empty() {
                "ERR no recent dictation\n".to_string()
            } else {
                match wl_copy_text(&eng.last_text) {
                    Ok(()) => "OK copied\n".to_string(),
                    Err(e) => format!("ERR {e}\n"),
                }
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
                    let eng = engine_arc.lock().unwrap();
                    let _io = HISTORY_IO_LOCK.lock().unwrap();
                    if !eng.cfg.history_enabled {
                        "[]\n".to_string()
                    } else {
                        format!("{}\n", read_history_json(limit))
                    }
                }
                "copy" => {
                    let Some(idx) = parts.get(2).and_then(|s| s.parse::<usize>().ok()) else {
                        return "ERR usage: history copy <index>\n".to_string();
                    };
                    let eng = engine_arc.lock().unwrap();
                    let _io = HISTORY_IO_LOCK.lock().unwrap();
                    if !eng.cfg.history_enabled {
                        return "ERR history is disabled\n".to_string();
                    }
                    match read_history_entry_text(idx) {
                        Some(text) if !text.is_empty() => match wl_copy_text(&text) {
                            Ok(()) => "OK copied\n".to_string(),
                            Err(e) => format!("ERR {e}\n"),
                        },
                        _ => "ERR history entry not found\n".to_string(),
                    }
                }
                "clear" => {
                    let mut eng = engine_arc.lock().unwrap();
                    HISTORY_GEN.fetch_add(1, Ordering::SeqCst);
                    LEARN_GEN.fetch_add(1, Ordering::SeqCst);
                    {
                        let _io = HISTORY_IO_LOCK.lock().unwrap();
                        let _ = fs::remove_file(history_path());
                        extras::clear_failed_audio_dir(&extras::failed_audio_dir());
                    }
                    eng.last_text.clear();
                    eng.last_lang.clear();
                    eng.last_ms = 0;
                    eng.last_dur = 0.0;
                    eng.broadcast_state();
                    "OK cleared\n".to_string()
                }
                "retry" => {
                    let Some(idx) = parts.get(2).and_then(|s| s.parse::<usize>().ok()) else {
                        return "ERR usage: history retry <index>\n".to_string();
                    };
                    let (retry_gen, orig_line, wav_path, lm, cfg, last_det, hw, rep) = {
                        let mut eng = engine_arc.lock().unwrap();
                        let (retry_gen, orig_line, wav_path) = {
                            let _io = HISTORY_IO_LOCK.lock().unwrap();
                            if !eng.cfg.history_enabled {
                                return "ERR history is disabled\n".to_string();
                            }
                            let retry_gen = HISTORY_GEN.load(Ordering::SeqCst);
                            let Some(line) = read_history_raw_line(idx) else {
                                return "ERR history entry not found\n".to_string();
                            };
                            if !line.contains("\"failed\":true") {
                                return "ERR history entry did not fail\n".to_string();
                            }
                            let Some(audio_file) = extract_json_string_field(&line, "audio") else {
                                return "ERR failed entry has no saved audio\n".to_string();
                            };
                            if !extras::is_valid_failed_audio_name(&audio_file) {
                                return "ERR invalid saved audio reference\n".to_string();
                            }
                            (retry_gen, line, extras::failed_audio_dir().join(&audio_file))
                        };
                        let lm = match eng.ensure_loaded() {
                            Ok(lm) => lm,
                            Err(e) => return format!("ERR {e}\n"),
                        };
                        (
                            retry_gen,
                            orig_line,
                            wav_path,
                            lm,
                            eng.cfg.clone(),
                            eng.last_detected_lang.clone(),
                            eng.hotwords.clone(),
                            eng.replacements.clone(),
                        )
                    };
                    let pcm = match extras::read_wav_16k_mono(&wav_path) {
                        Ok(p) => p,
                        Err(e) => return format!("ERR {e}\n"),
                    };
                    if !is_history_retry_valid(
                        engine_arc.lock().unwrap().cfg.history_enabled,
                        &HISTORY_GEN,
                        retry_gen,
                    ) {
                        drop(pcm);
                        return "ERR history retry invalidated\n".to_string();
                    }
                    let dur_s = pcm.len() as f32 / 16000.0;
                    let pref = cfg.preferred_variants();
                    let res = run_transcription_job(
                        &lm.registry,
                        lm.lid.as_deref(),
                        &pcm,
                        &cfg.lang,
                        &pref,
                        &last_det,
                        cfg.beam,
                        &hw,
                        &rep,
                    );
                    drop(pcm);
                    release_free_memory();
                    match res {
                        Ok((text, lang, ms)) => {
                            if text.is_empty() {
                                let valid = is_history_retry_valid(
                                    engine_arc.lock().unwrap().cfg.history_enabled,
                                    &HISTORY_GEN,
                                    retry_gen,
                                );
                                return if valid {
                                    "ERR no speech detected\n".to_string()
                                } else {
                                    "ERR history retry invalidated\n".to_string()
                                };
                            }
                            let ts = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            let new_line = format!(
                                "{{\"ts\":{},\"lang\":\"{}\",\"dur\":{:.2},\"ms\":{},\"text\":\"{}\"}}",
                                ts,
                                json_escape(&lang),
                                dur_s,
                                ms,
                                json_escape(&text)
                            );
                            let commit_res: Result<bool, &'static str> = {
                                let mut eng = engine_arc.lock().unwrap();
                                let _io = HISTORY_IO_LOCK.lock().unwrap();
                                if !is_history_retry_valid(
                                    eng.cfg.history_enabled,
                                    &HISTORY_GEN,
                                    retry_gen,
                                ) {
                                    Err("ERR history retry invalidated\n")
                                } else if !replace_history_entry_matching(&orig_line, &new_line) {
                                    Err("ERR history entry no longer present\n")
                                } else {
                                    // Copy to clipboard and commit state while holding locks so a
                                    // concurrent disable/clear or duplicate retry cannot race with output.
                                    let copied = wl_copy_text(&text).is_ok();
                                    let _ = fs::remove_file(&wav_path);
                                    eng.last_text = text.clone();
                                    eng.last_lang = lang.clone();
                                    eng.last_detected_lang = lang.clone();
                                    eng.last_ms = ms;
                                    eng.last_dur = dur_s;
                                    eng.stats.record(dur_s, &text);
                                    eng.broadcast_state();
                                    Ok(copied)
                                }
                            };
                            let copied = match commit_res {
                                Ok(c) => c,
                                Err(msg) => return msg.to_string(),
                            };
                            let note = if copied {
                                "Copied recovered text to clipboard"
                            } else {
                                "Recovered text saved to history (clipboard copy failed)"
                            };
                            notify("✓ TinyASR Retry Recovered", note, 2600);
                            format!("OK [{lang}, {ms} ms] {text}\n")
                        }
                        Err(e) => {
                            let valid = is_history_retry_valid(
                                engine_arc.lock().unwrap().cfg.history_enabled,
                                &HISTORY_GEN,
                                retry_gen,
                            );
                            if valid {
                                format!("ERR {e}\n")
                            } else {
                                "ERR history retry invalidated\n".to_string()
                            }
                        }
                    }
                }
                _ => "ERR usage: history <list [N]|copy <index>|retry <index>|clear>\n".to_string(),
            }
        }
        "transcribe-incremental" => {
            // Replays a file through the live incremental path in 40 ms chunks and compares it with
            // the one-shot path: same text expected, far less work left at "release".
            let rest = trimmed
                .strip_prefix("transcribe-incremental")
                .map(str::trim)
                .unwrap_or("");
            let Some((lang_tok, path)) = rest.split_once(' ') else {
                return "ERR usage: transcribe-incremental <audio_path> [lang]\n".to_string();
            };
            let path = path.trim();
            let (lm, cfg, last_det, hw, rep) = {
                let mut eng = engine_arc.lock().unwrap();
                let lm = match eng.ensure_loaded() {
                    Ok(lm) => lm,
                    Err(e) => return format!("ERR {e}\n"),
                };
                (
                    lm,
                    eng.cfg.clone(),
                    eng.last_detected_lang.clone(),
                    eng.hotwords.clone(),
                    eng.replacements.clone(),
                )
            };
            let req = if lang_tok == "-" { cfg.lang.clone() } else { lang_tok.to_string() };
            let pref = cfg.preferred_variants();
            let pcm = match decode_audio_ffmpeg(path) {
                Ok(p) => p,
                Err(e) => return format!("ERR {e}\n"),
            };
            let t_feed = Instant::now();
            let mut inc = IncrementalFinal::new(
                &lm.registry,
                lm.lid.as_deref(),
                &req,
                pref.clone(),
                last_det.clone(),
                cfg.beam,
                hw.clone(),
                None,
            );
            for chunk in pcm.chunks(640) {
                inc.push(chunk);
            }
            let feed_ms = t_feed.elapsed().as_millis();
            let t_tail = Instant::now();
            let inc_out = inc.finish();
            let tail_ms = t_tail.elapsed().as_millis();
            let full = run_transcription_job(
                &lm.registry,
                lm.lid.as_deref(),
                &pcm,
                &req,
                &pref,
                &last_det,
                cfg.beam,
                &hw,
                &rep,
            );
            release_free_memory();
            let audio_s = pcm.len() as f32 / 16000.0;
            match (inc_out, full) {
                (Some((words, lang)), Ok((full_text, full_lang, full_ms))) => {
                    let inc_text = apply_replacements_with(&join_words(&words), &rep);
                    format!(
                        "OK audio={audio_s:.2}s incremental[lang={lang} feed={feed_ms}ms after_release={tail_ms}ms] full[lang={full_lang} {full_ms}ms] identical={}\nINC: {inc_text}\nFULL: {full_text}\n",
                        inc_text == full_text
                    )
                }
                (None, Ok((full_text, full_lang, full_ms))) => format!(
                    "OK audio={audio_s:.2}s incremental[fallback: no language committed] full[lang={full_lang} {full_ms}ms]\nFULL: {full_text}\n"
                ),
                (_, Err(e)) => format!("ERR {e}\n"),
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
            let (lm, cfg, last_det, hw, rep) = {
                let mut eng = engine_arc.lock().unwrap();
                let lm = match eng.ensure_loaded() {
                    Ok(lm) => lm,
                    Err(e) => return format!("ERR {e}\n"),
                };
                (
                    lm,
                    eng.cfg.clone(),
                    eng.last_detected_lang.clone(),
                    eng.hotwords.clone(),
                    eng.replacements.clone(),
                )
            };
            let req = if lang_tok == "-" { &cfg.lang } else { lang_tok };
            let pref = cfg.preferred_variants();
            match decode_audio_ffmpeg(path) {
                Ok(pcm) => {
                    let res = run_transcription_job(
                        &lm.registry,
                        lm.lid.as_deref(),
                        &pcm,
                        req,
                        &pref,
                        &last_det,
                        cfg.beam,
                        &hw,
                        &rep,
                    );
                    drop(pcm);
                    release_free_memory();
                    match res {
                        Ok((text, lang, ms)) => format!("OK [{lang}, {ms} ms] {text}\n"),
                        Err(e) => format!("ERR {e}\n"),
                    }
                }
                Err(e) => format!("ERR {e}\n"),
            }
        }
        "status" => {
            let eng = engine_arc.lock().unwrap();
            format!(
                "OK recording={} transcribing={} models_loaded={} lang={} ({}) beam={} indicator={} glow={} live_preview={} sounds={} sound_style={} sound_volume={} playback_mode={} duck={} auto_paste={} smart_spacing={} confirm_paste={} auto_learn={} restore_clipboard={} history={} auto_unload_min={} mic={} threads={} packs={}\n",
                eng.recording.is_some(),
                eng.transcribing,
                eng.loaded.is_some(),
                eng.cfg.lang,
                lang_label(&eng.cfg.lang),
                eng.cfg.beam,
                eng.cfg.indicator,
                eng.cfg.glow_color,
                eng.cfg.live_preview,
                eng.cfg.sounds,
                eng.cfg.sound_style,
                eng.cfg.sound_volume,
                eng.cfg.playback_mode,
                eng.cfg.duck,
                eng.cfg.auto_paste,
                eng.cfg.smart_spacing,
                eng.cfg.confirm_paste,
                eng.cfg.auto_learn,
                eng.cfg.restore_clipboard,
                eng.cfg.history_enabled,
                eng.cfg.auto_unload_min,
                eng.cfg.mic,
                eng.threads,
                eng.pack_count
            )
        }
        _ => format!("ERR unknown command '{cmd}'\n"),
    }
}

fn decode_audio_ffmpeg(path: &str) -> Result<Vec<f32>, String> {
    if path.is_empty() || path.starts_with('-') {
        return Err("invalid audio file path".to_string());
    }
    let canon = fs::canonicalize(path)
        .map_err(|e| format!("cannot resolve audio file {path}: {e}"))?;
    let meta = fs::metadata(&canon)
        .map_err(|e| format!("cannot stat audio file {}: {e}", canon.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", canon.display()));
    }
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-i",
    ])
    .arg(&canon)
    .args(["-ac", "1", "-ar", "16000", "-f", "f32le", "pipe:1"]);
    let raw = run_command_stdout_bounded_timeout(
        cmd,
        MAX_AUDIO_PCM_BYTES,
        Duration::from_secs(30),
    )
    .ok_or_else(|| "ffmpeg decode failed or timed out".to_string())?;
    let mut pcm = Vec::with_capacity(raw.len() / 4);
    for chunk in raw.chunks_exact(4) {
        pcm.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok(pcm)
}

fn run_daemon(args: &[String]) -> Result<(), String> {
    configure_allocator();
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
    release_free_memory();

    // Idle auto-unload watchdog: drops loaded models after `auto_unload_min` minutes of inactivity.
    {
        let eng_wd = Arc::clone(&engine);
        thread::spawn(move || loop {
            thread::sleep(Duration::from_secs(30));
            let mut unloaded = false;
            {
                let mut eng = eng_wd.lock().unwrap();
                if eng.cfg.auto_unload_min > 0
                    && eng.loaded.is_some()
                    && eng.recording.is_none()
                    && !eng.transcribing
                    && eng.last_activity.elapsed()
                        >= Duration::from_secs(eng.cfg.auto_unload_min as u64 * 60)
                {
                    eng.loaded = None;
                    unloaded = true;
                    eng.broadcast_state();
                }
            }
            if unloaded {
                release_free_memory();
                eprintln!("[tinyasr-dictate] Models auto-unloaded after idle timeout");
            }
        });
    }

    let sock = socket_path();
    if let Ok(meta) = fs::symlink_metadata(&sock) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlink at socket path {}", sock.display()));
        }
        let _ = fs::remove_file(&sock);
    }
    extern "C" fn on_shutdown_signal(_sig: i32) {
        SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
    }
    unsafe extern "C" {
        fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
    }
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    // SAFETY: on_shutdown_signal only sets an AtomicBool (async-signal-safe).
    unsafe {
        signal(SIGINT, on_shutdown_signal);
        signal(SIGTERM, on_shutdown_signal);
    }

    let listener = UnixListener::bind(&sock)
        .map_err(|e| format!("cannot bind {}: {e}", sock.display()))?;
    fs::set_permissions(&sock, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("cannot chmod 0600 {}: {e}", sock.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("cannot set nonblocking on {}: {e}", sock.display()))?;
    eprintln!("[tinyasr-dictate] Listening on {}", sock.display());

    let active_workers = Arc::new(AtomicU64::new(0));
    while !SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
        let stream = match listener.accept() {
            Ok((s, _)) => {
                let _ = s.set_nonblocking(false);
                s
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        if active_workers.load(Ordering::Relaxed) >= 16 {
            continue;
        }
        let eng_clone = Arc::clone(&engine);
        let workers_clone = Arc::clone(&active_workers);
        workers_clone.fetch_add(1, Ordering::Relaxed);
        thread::spawn(move || {
            struct Guard(Arc<AtomicU64>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::Relaxed);
                }
            }
            let _guard = Guard(workers_clone);

            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            let mut line = String::new();
            {
                let mut reader = BufReader::new((&stream).take(MAX_IPC_LINE_BYTES));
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

    // Graceful shutdown: restore any active media duck/mute/pause before exiting.
    let rec_opt = { engine.lock().unwrap().recording.take() };
    if let Some(rec) = rec_opt {
        let _ = rec.stop(false);
    }
    let _ = fs::remove_file(&sock);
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
  start [--device NAME] | stop | toggle | cancel
                                             Control push-to-talk recording
  read                                       Print last dictation text to stdout
  unload | load                              Free or warm loaded models in RAM
  stats                                      Show persistent dictation stats (JSON)
  doctor [--self-check]                      Check daemon, tools, models, AT-SPI & mics
  lang [code|auto|cycle]                     Show, set, or cycle language/dialect
  langs                                      List installed language codes (JSON)
  models <list|install|sync|verify|remove>   Manage & SHA-256 verify TinyASR language packs (75 languages)
  set <key> <value>                          Update setting (indicator, glow_color, live_preview, sounds, sound_style, sound_volume, playback_mode, duck, auto_paste, smart_spacing, confirm_paste, auto_learn, restore_clipboard, history_enabled, auto_unload_min, mic, beam)
  sound preview <start|stop|cancel>          Preview synthesized chime
  beam [1..8]                                Show or set beam width (default: 4)
  mics                                       List available PipeWire microphones (JSON)
  mic <list|favorite|ignore|keep-ready>      Manage favorite/ignored mics & ALSA keep-ready
  vocab <list|add|remove|pronounce|suggest>  Manage hotwords, aliases & suggestions
  replace <list|add|remove> [...]            Manage find-and-replace rules (from => to)
  history <list [N]|copy|retry|clear>        View, copy, retry failed, or clear history
  copy-last                                  Copy last dictation to clipboard via daemon (no transcript in argv)
  copy                                       Copy text from stdin to Wayland clipboard (never passes text in argv)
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

    if cmd == "doctor" {
        let self_check = args.iter().any(|a| a == "--self-check");
        if let Err(e) = extras::run_doctor(self_check) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if cmd == "copy" {
        let mut buf = Vec::new();
        let mut stdin = std::io::stdin().take(MAX_STDIN_COPY_BYTES + 1);
        if let Err(e) = stdin.read_to_end(&mut buf) {
            eprintln!("error: cannot read stdin: {e}");
            std::process::exit(1);
        }
        if buf.len() as u64 > MAX_STDIN_COPY_BYTES {
            eprintln!("error: clipboard input exceeds {} bytes", MAX_STDIN_COPY_BYTES);
            std::process::exit(1);
        }
        let txt = String::from_utf8_lossy(&buf);
        if txt.is_empty() {
            eprintln!("error: empty stdin (pipe text to `tinyasr-dictate copy` or use `copy-last` / `history copy <idx>`)");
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

    let line = if (cmd == "transcribe" || cmd == "transcribe-incremental") && args.len() >= 2 {
        let path = &args[1];
        let lang = args.get(2).map(String::as_str).unwrap_or("-");
        format!("{cmd} {lang} {path}")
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
        assert_eq!(sanitize_single_line("ok\x1b[31m\x00end"), "ok[31mend");
    }

    #[test]
    fn replacements_enforce_ascii_word_boundaries() {
        let rules = vec![("key".to_string(), "VAL".to_string())];
        assert_eq!(
            apply_replacements_with("the key here, monkey keyboard", &rules),
            "the VAL here, monkey keyboard"
        );
    }

    #[test]
    fn sensitive_clipboard_types_detects_password_manager_hints() {
        assert!(is_sensitive_clipboard_types(&[
            "text/plain;charset=utf-8",
            "x-kde-passwordManagerHint"
        ]));
        assert!(is_sensitive_clipboard_types(&["application/x-qt-password"]));
        assert!(is_sensitive_clipboard_types(&["application/x-secret"]));
        assert!(!is_sensitive_clipboard_types(&[
            "text/plain;charset=utf-8",
            "UTF8_STRING"
        ]));
    }

    #[test]
    fn replace_history_entry_matching_handles_index_shift_and_missing_entry() {
        let dir = runtime_dir().join(format!("tinyasr-hist-match-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.jsonl");
        let orig = "{\"ts\":1,\"failed\":true,\"audio\":\"1.wav\"}";
        let newer = "{\"ts\":2,\"lang\":\"en\",\"dur\":1.0,\"ms\":50,\"text\":\"newer\"}";
        let recovered = "{\"ts\":3,\"lang\":\"en\",\"dur\":1.0,\"ms\":40,\"text\":\"recovered\"}";
        fs::write(&path, format!("{orig}\n{newer}\n")).unwrap();

        assert!(replace_history_entry_matching_at(&path, orig, recovered));
        let content = fs::read_to_string(&path).unwrap();
        assert_eq!(content, format!("{recovered}\n{newer}\n"));

        // Missing/cleared file must not be recreated.
        fs::remove_file(&path).unwrap();
        assert!(!replace_history_entry_matching_at(&path, orig, recovered));
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_retry_validity_requires_enabled_and_matching_generation() {
        let g = AtomicU64::new(5);
        assert!(is_history_retry_valid(true, &g, 5));
        assert!(!is_history_retry_valid(false, &g, 5));
        g.fetch_add(1, Ordering::SeqCst);
        assert!(!is_history_retry_valid(true, &g, 5));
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

    #[test]
    fn sha256_matches_nist_test_vectors() {
        let h_empty = Sha256::new().finalize_hex();
        assert_eq!(
            h_empty,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut h_abc = Sha256::new();
        h_abc.update(b"abc");
        assert_eq!(
            h_abc.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut h_multi = Sha256::new();
        h_multi.update(b"abcdbcdecdefdefgefghfghighijhijk");
        h_multi.update(b"ijkljklmklmnlmnomnopnopq");
        assert_eq!(
            h_multi.finalize_hex(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn pinned_assets_have_valid_sha256_and_bounds() {
        assert_eq!(HF_MODELS_COMMIT.len(), 40);
        assert!(HF_MODELS_COMMIT.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(HF_MODELS_BASE.contains(HF_MODELS_COMMIT));
        assert!(!HF_MODELS_BASE.contains("/main/"));
        for c in OFFICIAL_CORE_FILES {
            assert_eq!(c.gz_sha256.len(), 64);
            assert!(c.gz_sha256.chars().all(|x| x.is_ascii_hexdigit()));
            assert!(c.gz_size > 0 && c.gz_size <= MAX_COMPRESSED_BYTES);
        }
        for p in OFFICIAL_PACKS {
            assert_eq!(p.gz_sha256.len(), 64);
            assert!(p.gz_sha256.chars().all(|x| x.is_ascii_hexdigit()));
            assert!(p.gz_size > 0 && p.gz_size <= MAX_COMPRESSED_BYTES);
        }
    }

    #[test]
    fn copy_bounded_stream_rejects_oversized_decompression() {
        let data = vec![0x42u8; 1024];
        let mut src = &data[..];
        let mut dst = Vec::new();
        assert_eq!(copy_bounded_stream(&mut src, &mut dst, 1024).unwrap(), 1024);

        let mut src2 = &data[..];
        let mut dst2 = Vec::new();
        assert!(copy_bounded_stream(&mut src2, &mut dst2, 512).is_err());
    }

    #[test]
    fn extract_json_string_field_handles_escapes_and_unicode() {
        let line = r#"{"ts":123,"lang":"ar","text":"Line 1\n\"أهلاً\" \\ \u0041"}"#;
        assert_eq!(
            extract_json_string_field(line, "text").as_deref(),
            Some("Line 1\n\"أهلاً\" \\ A")
        );
    }

    #[test]
    fn verify_pinned_gz_rejects_missing_wrong_size_and_tampered() {
        let dir = env::temp_dir().join(format!("tinyasr-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let p = dir.join("sample.gz");
        assert!(verify_pinned_gz(&p, 3, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad").is_err());

        fs::write(&p, b"abc").unwrap();
        assert!(verify_pinned_gz(&p, 3, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad").is_ok());
        assert!(verify_pinned_gz(&p, 4, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad").is_err());
        assert!(verify_pinned_gz(&p, 3, "0000000000000000000000000000000000000000000000000000000000000000").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_registry_refuses_legacy_unverified_and_tampered_files() {
        let dir = env::temp_dir().join(format!("tinyasr-reg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Legacy unpacked files alone must be rejected (never loaded on filename).
        fs::write(dir.join("silero_vad.onnx"), b"fake-vad").unwrap();
        fs::write(dir.join("en-ru-uk.tzf"), b"fake-asr").unwrap();
        let err = ModelRegistry::load(&dir, 1).err().expect("must reject legacy unpacked files");
        assert!(err.contains("unverified legacy"), "unexpected error: {err}");

        // Tampered .gz file with pinned name must fail SHA-256 verification before decompression.
        fs::write(dir.join("silero_vad.onnx.gz"), b"tampered-vad").unwrap();
        let err2 = ModelRegistry::load(&dir, 1).err().expect("must reject tampered .gz");
        assert!(err2.contains("size mismatch") || err2.contains("SHA-256 mismatch"), "unexpected error: {err2}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gunzip_verified_bytes_decompresses_from_memory_and_enforces_cap() {
        // Produce a genuine gzip stream via gzip -c to verify stdin/stdout round-trip and cap.
        let mut child = Command::new("gzip")
            .arg("-c")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("gzip -c should spawn");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"hello tinyasr\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());

        let out = gunzip_verified_bytes(&output.stdout, 64).expect("valid gzip should decompress");
        assert_eq!(out, b"hello tinyasr\n");
        // Cap smaller than decompressed output must fail
        assert!(gunzip_verified_bytes(&output.stdout, 5).is_err());
    }

    #[test]
    fn mic_validation_rejects_options_and_shell_metacharacters() {
        assert!(is_valid_mic_name("@DEFAULT_SOURCE@"));
        assert!(is_valid_mic_name("bluez_input.A4:C1:39:45:F8:E2"));
        assert!(!is_valid_mic_name("--device=evil"));
        assert!(!is_valid_mic_name("mic;rm -rf /"));
        assert!(!is_valid_mic_name("mic with spaces"));
    }

    #[test]
    fn symlink_artifact_is_refused_before_read() {
        let dir = env::temp_dir().join(format!("tinyasr-sym-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.gz");
        let link = dir.join("link.gz");
        fs::write(&target, b"abc").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = read_verified_gz_bytes(
            &link,
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )
        .err()
        .expect("must refuse symlink");
        assert!(err.contains("symlink"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_sink_inputs_extracts_exact_channels_flags_and_wireplumber_keys() {
        let sample = r#"Sink Input #142
	Driver: PipeWire
	Corked: no
	Mute: no
	Volume: front-left: 65536 / 100% / 0.00 dB,   front-right: 52429 /  80% / -5.81 dB
	        balance -0.20
	Properties:
		media.name = "Playback"
		application.name = "Brave"
		application.process.binary = "brave"
		node.name = "Brave"

Sink Input #143
	Driver: PipeWire
	Corked: yes
	Mute: no
	Volume: front-left: 65536 / 100% / 0.00 dB,   front-right: 65536 / 100% / 0.00 dB
	Properties:
		application.id = "org.VideoLAN.VLC"
		application.name = "VLC media player"

Sink Input #144
	Driver: PipeWire
	Corked: no
	Mute: no
	Volume: mono: 65536 / 100% / 0.00 dB
	Properties:
		application.name = "paplay"
		media.role = "Notification"
"#;
        let parsed = parse_sink_inputs(sample);
        assert_eq!(parsed.len(), 3);

        assert_eq!(parsed[0].id, "142");
        assert!(!parsed[0].corked);
        assert!(!parsed[0].muted);
        assert_eq!(parsed[0].raw_volumes, vec![65536, 52429]);
        assert_eq!(
            parsed[0].restore_key.as_deref(),
            Some("application.name:Brave")
        );
        assert!(!parsed[0].is_self);
        assert!(!parsed[0].is_notification);

        assert_eq!(parsed[1].id, "143");
        assert!(parsed[1].corked);
        assert_eq!(
            parsed[1].restore_key.as_deref(),
            Some("application.id:org.VideoLAN.VLC")
        );

        assert_eq!(parsed[2].id, "144");
        assert_eq!(parsed[2].raw_volumes, vec![65536]);
        assert!(parsed[2].is_self);
        assert!(parsed[2].is_notification);
    }

    #[test]
    fn duck_volume_math_and_tolerance_preserve_balance_and_detect_user_changes() {
        let orig = vec![65536, 40000];
        let ducked = compute_duck_volumes(&orig);
        assert_eq!(ducked, vec![16384, 10000]);

        // Small PipeWire cubic float round-trip jitter stays within tolerance
        assert!(volumes_near(&[16390, 9992], &ducked, DUCK_VOL_TOLERANCE));
        // Deliberate user adjustment outside tolerance is respected
        assert!(!volumes_near(&[52429, 52429], &ducked, DUCK_VOL_TOLERANCE));
        // Channel count change (stereo -> mono) compares average
        assert!(volumes_near(&[13192], &ducked, DUCK_VOL_TOLERANCE));

        // Quiet stream below floor is not raised above its original volume
        assert_eq!(compute_duck_volumes(&[3000, 3000]), vec![3000, 3000]);
    }

    #[test]
    fn trim_outer_silence_with_ranges_strips_edges_and_keeps_internal_pauses() {
        let pcm: Vec<f32> = (0..100).map(|i| i as f32).collect();

        let (empty_trim, empty_voiced) = trim_outer_silence_with_ranges(&pcm, &[]);
        assert!(empty_trim.is_empty());
        assert!(empty_voiced.is_empty());

        let (single_trim, single_voiced) = trim_outer_silence_with_ranges(&pcm, &[(20, 50)]);
        assert_eq!(single_trim.len(), 30);
        assert_eq!(single_trim[0], 20.0);
        assert_eq!(single_trim[29], 49.0);
        assert_eq!(single_voiced, single_trim);

        // Multiple ranges: outer silence stripped, internal gap [40..60) preserved in trimmed slice
        // and omitted from concatenated voiced slice.
        let (multi_trim, multi_voiced) = trim_outer_silence_with_ranges(&pcm, &[(15, 40), (60, 85)]);
        assert_eq!(multi_trim.len(), 70);
        assert_eq!(multi_trim[0], 15.0);
        assert_eq!(multi_trim[69], 84.0);
        assert_eq!(multi_voiced.len(), 50);
        assert_eq!(multi_voiced[24], 39.0);
        assert_eq!(multi_voiced[25], 60.0);

        // Out-of-bounds ranges are safely clamped.
        let (clamped_trim, clamped_voiced) = trim_outer_silence_with_ranges(&pcm, &[(90, 200)]);
        assert_eq!(clamped_trim.len(), 10);
        assert_eq!(clamped_trim[0], 90.0);
        assert_eq!(clamped_trim[9], 99.0);
        assert_eq!(clamped_voiced, clamped_trim);
    }
}
