use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

const VALID_CHUNK_MS: &[usize] = &[80, 160, 560, 1120];
const VALID_THEMES: &[&str] = &["light", "dark", "system"];
/// Feature-gated so a build without the Soniox client cannot be configured into
/// a provider that `create_backend` would then reject at Start.
#[cfg(feature = "asr-soniox")]
pub const VALID_ASR_PROVIDERS: &[&str] = &["nemotron", "soniox"];
#[cfg(not(feature = "asr-soniox"))]
pub const VALID_ASR_PROVIDERS: &[&str] = &["nemotron"];

/// Sortformer streaming presets, from lowest to highest diarization accuracy:
/// 0.32 s, 0.64 s and 1.04 s of buffer latency.
pub const VALID_DIARIZATION_LATENCIES: &[&str] = &["ultra", "very_low", "low"];

/// NVIDIA's quality tiers for Nemotron 3.5 locales, from the model card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageTier {
    TranscriptionReady,
    BroadCoverage,
    /// Needs fine-tuning for production quality; the UI labels it as such.
    AdaptationReady,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct NemotronLanguage {
    pub code: &'static str,
    pub name: &'static str,
    pub tier: LanguageTier,
}

const fn lang(code: &'static str, name: &'static str, tier: LanguageTier) -> NemotronLanguage {
    NemotronLanguage { code, name, tier }
}

/// Locales accepted for `nemotron_language`, besides `"auto"`: the 40 on
/// NVIDIA's Nemotron 3.5 model card, ordered by tier. parakeet-rs accepts more
/// codes than this (its prompt dictionary is private and has slots for
/// languages the card does not list), but those are unvalidated.
pub const NEMOTRON_LANGUAGES: &[NemotronLanguage] = {
    use LanguageTier::*;
    &[
        lang("en-US", "English (US)", TranscriptionReady),
        lang("en-GB", "English (UK)", TranscriptionReady),
        lang("es-US", "Spanish (US)", TranscriptionReady),
        lang("es-ES", "Spanish (Spain)", TranscriptionReady),
        lang("fr-FR", "French (France)", TranscriptionReady),
        lang("fr-CA", "French (Canada)", TranscriptionReady),
        lang("it-IT", "Italian", TranscriptionReady),
        lang("pt-BR", "Portuguese (Brazil)", TranscriptionReady),
        lang("pt-PT", "Portuguese (Portugal)", TranscriptionReady),
        lang("nl-NL", "Dutch", TranscriptionReady),
        lang("de-DE", "German", TranscriptionReady),
        lang("tr-TR", "Turkish", TranscriptionReady),
        lang("ru-RU", "Russian", TranscriptionReady),
        lang("ar-AR", "Arabic", TranscriptionReady),
        lang("hi-IN", "Hindi", TranscriptionReady),
        lang("ja-JP", "Japanese", TranscriptionReady),
        lang("ko-KR", "Korean", TranscriptionReady),
        lang("vi-VN", "Vietnamese", TranscriptionReady),
        lang("uk-UA", "Ukrainian", TranscriptionReady),
        lang("pl-PL", "Polish", BroadCoverage),
        lang("sv-SE", "Swedish", BroadCoverage),
        lang("cs-CZ", "Czech", BroadCoverage),
        lang("nb-NO", "Norwegian Bokmål", BroadCoverage),
        lang("da-DK", "Danish", BroadCoverage),
        lang("bg-BG", "Bulgarian", BroadCoverage),
        lang("fi-FI", "Finnish", BroadCoverage),
        lang("hr-HR", "Croatian", BroadCoverage),
        lang("sk-SK", "Slovak", BroadCoverage),
        lang("zh-CN", "Mandarin", BroadCoverage),
        lang("hu-HU", "Hungarian", BroadCoverage),
        lang("ro-RO", "Romanian", BroadCoverage),
        lang("et-EE", "Estonian", BroadCoverage),
        lang("el-GR", "Greek", AdaptationReady),
        lang("lt-LT", "Lithuanian", AdaptationReady),
        lang("lv-LV", "Latvian", AdaptationReady),
        lang("mt-MT", "Maltese", AdaptationReady),
        lang("sl-SI", "Slovenian", AdaptationReady),
        lang("he-IL", "Hebrew", AdaptationReady),
        lang("th-TH", "Thai", AdaptationReady),
        lang("nn-NO", "Norwegian Nynorsk", AdaptationReady),
    ]
};

/// Language-agnostic decoding: the model detects the language itself.
pub const NEMOTRON_LANGUAGE_AUTO: &str = "auto";

pub fn is_valid_nemotron_language(code: &str) -> bool {
    code == NEMOTRON_LANGUAGE_AUTO || NEMOTRON_LANGUAGES.iter().any(|l| l.code == code)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Which speech backend to use. See `VALID_ASR_PROVIDERS`.
    pub asr_provider: String,
    pub model_path: String,
    pub chunk_ms: usize,
    pub intra_threads: usize,
    pub inter_threads: usize,
    pub punctuation_reset: bool,
    pub empty_reset_threshold: u32,
    /// Target language for a multilingual Nemotron model: `"auto"` or a code
    /// from [`NEMOTRON_LANGUAGES`]. Ignored by the English-only model.
    pub nemotron_language: String,
    /// Label Nemotron's output with speakers from a Sortformer v3 diarizer.
    /// On by default; applies at the next Start. Without the model file or
    /// the `diarization` feature, Nemotron runs without speakers.
    pub nemotron_diarization: bool,
    /// Sortformer v3 (Nemotron-3 Diarization) ONNX file. Tilde is expanded.
    pub diarization_model_path: String,
    /// Streaming preset; see [`VALID_DIARIZATION_LATENCIES`].
    pub diarization_latency: String,
    /// Font family for transcript display. Empty string = use default.
    pub font_family: String,
    /// Font size in px for transcript display. 0 = use default.
    pub font_size_px: u32,
    /// Theme mode: "light", "dark", or "system"
    pub theme_mode: String,
    /// VAD speech-start threshold (probability to open a speech segment)
    pub vad_threshold_start: f32,
    /// VAD speech-end threshold (probability to close a speech segment)
    pub vad_threshold_end: f32,
    /// Whether to write per-chunk diagnostics to the SQLite DB.
    pub diagnostics_enabled: bool,
    /// Path to the diagnostics SQLite file. Tilde is expanded at use.
    pub diagnostics_db_path: String,
    /// Whether AGC (Automatic Gain Control) is active.
    pub agc_enabled: bool,
    /// AGC target RMS level in dBFS (e.g. -20.0).
    pub agc_target_rms_dbfs: f32,
    /// AGC maximum gain in dB (ceiling to prevent noise-floor amplification).
    pub agc_max_gain_db: f32,
    /// AGC attack time in ms (fast gain reduction when signal gets loud).
    pub agc_attack_ms: f32,
    /// AGC release time in ms (slow gain increase when signal gets quiet).
    pub agc_release_ms: f32,
    /// Soniox API key. Never sent to a webview — see [`Settings::redacted`].
    pub soniox_api_key: String,
    pub soniox_model: String,
    /// Comma-separated language hints, e.g. "en" or "en,es".
    pub soniox_language_hints: String,
    pub soniox_diarization: bool,
    pub soniox_endpoint_detection: bool,
    /// Directional cues on the caption border. Off by default; Windows only.
    pub directional: DirectionalSettings,
}

/// Directional audio cues, saved as one block. Owned by the directional
/// window: saving the other preferences keeps whatever is stored here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DirectionalSettings {
    pub enabled: bool,
    /// Windows endpoint ID of the playback device carrying game audio.
    /// Empty means the default playback device.
    pub device_id: String,
    /// How much more prominent than usual a direction must be to show, in
    /// dB. Lower is more sensitive.
    pub threshold_db: f32,
    /// Extra threshold for the front centre, which carries what is already
    /// in front of the player.
    pub center_offset_db: f32,
    /// Per-direction adjustment on top of `threshold_db`, in dB; negative is
    /// more sensitive. Front includes the centre.
    pub front_offset_db: f32,
    /// 7.1 side pair.
    pub side_offset_db: f32,
    /// 7.1 back pair.
    pub rear_offset_db: f32,
    /// 5.1 surround pair. Kept apart from side and rear so a 5.1 device
    /// doesn't overwrite the 7.1 balance, or the other way round.
    pub surround_offset_db: f32,
    /// Cue highlight colour, `#rrggbb`.
    pub color: String,
    /// How long a cue stays at full strength before fading.
    pub hold_ms: f32,
    /// How long a full cue takes to fade out.
    pub fade_ms: f32,
    /// Show only sides and rear (5.1: surrounds), never the front.
    pub surround_only: bool,
}

impl Default for DirectionalSettings {
    fn default() -> Self {
        let cue = crate::directional_audio::cues::CueParams::default();
        Self {
            enabled: false,
            device_id: String::new(),
            threshold_db: cue.threshold_db,
            center_offset_db: cue.center_offset_db,
            front_offset_db: cue.front_offset_db,
            side_offset_db: cue.side_offset_db,
            rear_offset_db: cue.rear_offset_db,
            surround_offset_db: cue.surround_offset_db,
            color: Self::DEFAULT_COLOR.to_string(),
            hold_ms: cue.hold_ms,
            fade_ms: cue.fade_ms,
            surround_only: false,
        }
    }
}

impl DirectionalSettings {
    pub const THRESHOLD_DB_RANGE: std::ops::RangeInclusive<f32> = 3.0..=24.0;
    pub const CENTER_OFFSET_DB_RANGE: std::ops::RangeInclusive<f32> = 0.0..=24.0;
    pub const HOLD_MS_RANGE: std::ops::RangeInclusive<f32> = 0.0..=1000.0;
    pub const FADE_MS_RANGE: std::ops::RangeInclusive<f32> = 50.0..=2000.0;
    pub const ZONE_OFFSET_DB_RANGE: std::ops::RangeInclusive<f32> = -12.0..=12.0;
    /// Amber.
    pub const DEFAULT_COLOR: &'static str = "#ffb830";

    pub fn validate(&self) -> Result<(), String> {
        let checks = [
            ("threshold_db", self.threshold_db, Self::THRESHOLD_DB_RANGE),
            (
                "center_offset_db",
                self.center_offset_db,
                Self::CENTER_OFFSET_DB_RANGE,
            ),
            ("hold_ms", self.hold_ms, Self::HOLD_MS_RANGE),
            ("fade_ms", self.fade_ms, Self::FADE_MS_RANGE),
            (
                "front_offset_db",
                self.front_offset_db,
                Self::ZONE_OFFSET_DB_RANGE,
            ),
            (
                "side_offset_db",
                self.side_offset_db,
                Self::ZONE_OFFSET_DB_RANGE,
            ),
            (
                "rear_offset_db",
                self.rear_offset_db,
                Self::ZONE_OFFSET_DB_RANGE,
            ),
            (
                "surround_offset_db",
                self.surround_offset_db,
                Self::ZONE_OFFSET_DB_RANGE,
            ),
        ];
        for (name, value, range) in checks {
            if !range.contains(&value) {
                return Err(format!(
                    "directional {name} must be between {} and {}, got {value}",
                    range.start(),
                    range.end()
                ));
            }
        }
        let hex = self.color.strip_prefix('#').unwrap_or("");
        if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!(
                "directional color must be #rrggbb, got {:?}",
                self.color
            ));
        }
        Ok(())
    }

    /// The live-adjustable part, for a running worker.
    pub fn tuning(&self, meter: bool) -> crate::directional_audio::pipeline::Tuning {
        use crate::directional_audio::cues::CueParams;
        crate::directional_audio::pipeline::Tuning {
            cue: CueParams {
                threshold_db: self.threshold_db,
                center_offset_db: self.center_offset_db,
                front_offset_db: self.front_offset_db,
                side_offset_db: self.side_offset_db,
                rear_offset_db: self.rear_offset_db,
                surround_offset_db: self.surround_offset_db,
                hold_ms: self.hold_ms,
                fade_ms: self.fade_ms,
                ..CueParams::default()
            },
            surround_only: self.surround_only,
            meter,
        }
    }
}

impl fmt::Debug for Settings {
    /// Hand-written so the API key can never reach a log through `{:?}`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("asr_provider", &self.asr_provider)
            .field("model_path", &self.model_path)
            .field("chunk_ms", &self.chunk_ms)
            .field("intra_threads", &self.intra_threads)
            .field("inter_threads", &self.inter_threads)
            .field("punctuation_reset", &self.punctuation_reset)
            .field("empty_reset_threshold", &self.empty_reset_threshold)
            .field("nemotron_language", &self.nemotron_language)
            .field("nemotron_diarization", &self.nemotron_diarization)
            .field("diarization_model_path", &self.diarization_model_path)
            .field("diarization_latency", &self.diarization_latency)
            .field("font_family", &self.font_family)
            .field("font_size_px", &self.font_size_px)
            .field("theme_mode", &self.theme_mode)
            .field("vad_threshold_start", &self.vad_threshold_start)
            .field("vad_threshold_end", &self.vad_threshold_end)
            .field("diagnostics_enabled", &self.diagnostics_enabled)
            .field("diagnostics_db_path", &self.diagnostics_db_path)
            .field("agc_enabled", &self.agc_enabled)
            .field("agc_target_rms_dbfs", &self.agc_target_rms_dbfs)
            .field("agc_max_gain_db", &self.agc_max_gain_db)
            .field("agc_attack_ms", &self.agc_attack_ms)
            .field("agc_release_ms", &self.agc_release_ms)
            .field(
                "soniox_api_key",
                &if self.soniox_api_key.is_empty() {
                    "<unset>"
                } else {
                    "<redacted>"
                },
            )
            .field("soniox_model", &self.soniox_model)
            .field("soniox_language_hints", &self.soniox_language_hints)
            .field("soniox_diarization", &self.soniox_diarization)
            .field("soniox_endpoint_detection", &self.soniox_endpoint_detection)
            .field("directional", &self.directional)
            .finish()
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            asr_provider: "nemotron".to_string(),
            model_path: "~/projects/prs-nemotron/".to_string(),
            chunk_ms: 560,
            intra_threads: 2,
            inter_threads: 1,
            punctuation_reset: true,
            empty_reset_threshold: 6,
            nemotron_language: NEMOTRON_LANGUAGE_AUTO.to_string(),
            nemotron_diarization: true,
            diarization_model_path: "~/models/nemotron3_diar_v3.onnx".to_string(),
            diarization_latency: "low".to_string(),
            font_family: String::new(),
            font_size_px: 0,
            theme_mode: "dark".to_string(),
            vad_threshold_start: 0.5,
            vad_threshold_end: 0.3,
            diagnostics_enabled: false,
            diagnostics_db_path: Self::default_diag_db_path().to_string_lossy().into_owned(),
            agc_enabled: false,
            agc_target_rms_dbfs: -20.0,
            agc_max_gain_db: 30.0,
            agc_attack_ms: 20.0,
            agc_release_ms: 400.0,
            soniox_api_key: String::new(),
            soniox_model: "stt-rt-v6".to_string(),
            soniox_language_hints: "en".to_string(),
            soniox_diarization: true,
            // Off by default. Measured on the two-speaker fixture: with it on,
            // diarization invented a third speaker and stopped tracking turns
            // at all (10/10 turns correct off, essentially random on), and
            // sentences over-split — 30 segments against 26. Soniox's own docs
            // say it finalizes earlier at the cost of WER and diarization
            // accuracy, and the known-working reference client also sets it
            // false and segments client-side on punctuation.
            soniox_endpoint_detection: false,
            directional: DirectionalSettings::default(),
        }
    }
}

impl Settings {
    /// Returns the config directory: ~/.config/larmindon/
    pub fn config_dir() -> PathBuf {
        if let Some(home) = home_dir() {
            home.join(".config").join("larmindon")
        } else {
            // Fallback for unusual environments with no discoverable home dir.
            PathBuf::from(".config").join("larmindon")
        }
    }

    fn settings_path() -> PathBuf {
        Self::config_dir().join("settings.json")
    }

    /// Default location for the diagnostics SQLite DB: alongside settings.json.
    pub fn default_diag_db_path() -> PathBuf {
        Self::config_dir().join("larmindon_diag.sqlite")
    }

    /// Load settings from disk, falling back to defaults on any error.
    pub fn load() -> Self {
        let path = Self::settings_path();
        match std::fs::read_to_string(&path) {
            Ok(contents) => match serde_json::from_str::<Settings>(&contents) {
                Ok(settings) => {
                    println!("Loaded settings from {}", path.display());
                    settings
                }
                Err(e) => {
                    eprintln!(
                        "Failed to parse settings from {}: {}. Using defaults.",
                        path.display(),
                        e
                    );
                    Self::default()
                }
            },
            Err(_) => {
                println!("No settings file at {}, using defaults.", path.display());
                Self::default()
            }
        }
    }

    /// Save settings to disk, creating the config directory if needed.
    pub fn save(&self) -> Result<(), String> {
        self.validate()?;

        let dir = Self::config_dir();
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create config dir {}: {}", dir.display(), e))?;

        let path = Self::settings_path();
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize settings: {}", e))?;
        std::fs::write(&path, json)
            .map_err(|e| format!("Failed to write settings to {}: {}", path.display(), e))?;

        println!("Settings saved to {}", path.display());
        Ok(())
    }

    /// Apply environment variable overrides on top of the current settings.
    /// Priority: env var > saved setting > default.
    pub fn with_env_overrides(mut self) -> Self {
        if let Ok(val) = std::env::var("CHUNK_MS") {
            if let Ok(ms) = val.parse::<usize>() {
                if VALID_CHUNK_MS.contains(&ms) {
                    println!("Using CHUNK_MS={ms}ms from environment");
                    self.chunk_ms = ms;
                } else {
                    eprintln!(
                        "Invalid CHUNK_MS={ms}; must be one of {:?}. Keeping saved value {}ms.",
                        VALID_CHUNK_MS, self.chunk_ms
                    );
                }
            } else {
                eprintln!("Could not parse CHUNK_MS={val:?}. Keeping saved value.");
            }
        }

        if let Ok(val) = std::env::var("INTRA_THREADS") {
            match val.parse::<usize>() {
                Ok(n) if n >= 1 => {
                    println!("Using INTRA_THREADS={n} from environment");
                    self.intra_threads = n;
                }
                _ => eprintln!("Invalid INTRA_THREADS={val:?}, keeping saved value."),
            }
        }

        if let Ok(val) = std::env::var("INTER_THREADS") {
            match val.parse::<usize>() {
                Ok(n) if n >= 1 => {
                    println!("Using INTER_THREADS={n} from environment");
                    self.inter_threads = n;
                }
                _ => eprintln!("Invalid INTER_THREADS={val:?}, keeping saved value."),
            }
        }

        if let Ok(val) = std::env::var("PUNCTUATION_RESET") {
            match val.to_lowercase().as_str() {
                "0" | "false" | "no" => {
                    println!(
                        "Punctuation-based decoder reset DISABLED via PUNCTUATION_RESET={val}"
                    );
                    self.punctuation_reset = false;
                }
                "1" | "true" | "yes" => {
                    println!("Punctuation-based decoder reset ENABLED via PUNCTUATION_RESET={val}");
                    self.punctuation_reset = true;
                }
                _ => eprintln!("Unknown PUNCTUATION_RESET={val:?}, keeping saved value."),
            }
        }

        if let Ok(val) = std::env::var("NEMOTRON_LANG") {
            if is_valid_nemotron_language(&val) {
                println!("Using NEMOTRON_LANG={val} from environment");
                self.nemotron_language = val;
            } else {
                eprintln!(
                    "Unknown NEMOTRON_LANG={val:?}; keeping saved value {:?}.",
                    self.nemotron_language
                );
            }
        }

        if let Ok(val) = std::env::var("NEMOTRON_DIARIZATION") {
            match val.to_lowercase().as_str() {
                "0" | "false" | "no" => {
                    println!("Nemotron diarization DISABLED via NEMOTRON_DIARIZATION={val}");
                    self.nemotron_diarization = false;
                }
                "1" | "true" | "yes" => {
                    println!("Nemotron diarization ENABLED via NEMOTRON_DIARIZATION={val}");
                    self.nemotron_diarization = true;
                }
                _ => eprintln!("Unknown NEMOTRON_DIARIZATION={val:?}, keeping saved value."),
            }
        }

        if let Ok(val) = std::env::var("SONIOX_API_KEY") {
            if val.trim().is_empty() {
                eprintln!("SONIOX_API_KEY is empty, keeping saved value.");
            } else {
                // Deliberately does not echo the value.
                println!("Soniox API key overridden via SONIOX_API_KEY");
                self.soniox_api_key = val;
            }
        }

        self
    }

    /// A copy with every secret blanked, safe to hand to a webview.
    ///
    /// The whole struct is broadcast to all windows and mirrored into
    /// `localStorage`, so redacting at the boundary keeps the key out of every
    /// one of those by construction rather than by remembering to filter at
    /// each site.
    pub fn redacted(&self) -> Self {
        Self {
            soniox_api_key: String::new(),
            ..self.clone()
        }
    }

    /// Whether a key is stored, so the UI can distinguish "saved, type to
    /// replace" from "not set" without ever seeing the value.
    pub fn has_soniox_api_key(&self) -> bool {
        !self.soniox_api_key.is_empty()
    }

    /// Validate that settings values are within acceptable ranges.
    pub fn validate(&self) -> Result<(), String> {
        if !VALID_ASR_PROVIDERS.contains(&self.asr_provider.as_str()) {
            return Err(format!(
                "Invalid asr_provider '{}'; must be one of {:?}",
                self.asr_provider, VALID_ASR_PROVIDERS
            ));
        }
        if self.asr_provider == "soniox" && self.soniox_api_key.trim().is_empty() {
            return Err(
                "A Soniox API key is required when the Soniox provider is selected".to_string(),
            );
        }
        if !VALID_CHUNK_MS.contains(&self.chunk_ms) {
            return Err(format!(
                "Invalid chunk_ms {}; must be one of {:?}",
                self.chunk_ms, VALID_CHUNK_MS
            ));
        }
        if self.intra_threads < 1 {
            return Err("intra_threads must be at least 1".to_string());
        }
        if self.inter_threads < 1 {
            return Err("inter_threads must be at least 1".to_string());
        }
        if self.empty_reset_threshold < 1 {
            return Err("empty_reset_threshold must be at least 1".to_string());
        }
        if self.model_path.trim().is_empty() {
            return Err("model_path cannot be empty".to_string());
        }
        if !is_valid_nemotron_language(&self.nemotron_language) {
            return Err(format!(
                "Invalid nemotron_language '{}'; must be \"auto\" or a supported locale such as \"en-US\"",
                self.nemotron_language
            ));
        }
        if !VALID_DIARIZATION_LATENCIES.contains(&self.diarization_latency.as_str()) {
            return Err(format!(
                "Invalid diarization_latency '{}'; must be one of {:?}",
                self.diarization_latency, VALID_DIARIZATION_LATENCIES
            ));
        }
        // Warn only, like model_path. Diarization is on by default, so a
        // machine without the diarizer must still be able to save and start;
        // Nemotron then runs without speakers.
        if self.nemotron_diarization && self.asr_provider == "nemotron" {
            if !cfg!(feature = "diarization") {
                eprintln!(
                    "Warning: nemotron_diarization is on, but this build lacks the \
                     `diarization` feature"
                );
            } else {
                let expanded = expand_tilde(&self.diarization_model_path);
                if !expanded.is_file() {
                    eprintln!(
                        "Warning: diarization model {} does not exist",
                        expanded.display()
                    );
                }
            }
        }
        if !VALID_THEMES.contains(&self.theme_mode.as_str()) {
            return Err(format!(
                "Invalid theme_mode '{}'; must be one of {:?}",
                self.theme_mode, VALID_THEMES
            ));
        }

        if !(0.0..=1.0).contains(&self.vad_threshold_start) {
            return Err(format!(
                "vad_threshold_start must be between 0.0 and 1.0, got {}",
                self.vad_threshold_start
            ));
        }
        if !(0.0..=1.0).contains(&self.vad_threshold_end) {
            return Err(format!(
                "vad_threshold_end must be between 0.0 and 1.0, got {}",
                self.vad_threshold_end
            ));
        }
        if self.vad_threshold_start < self.vad_threshold_end {
            return Err(format!(
                "vad_threshold_start ({}) must be >= vad_threshold_end ({})",
                self.vad_threshold_start, self.vad_threshold_end
            ));
        }

        if self.diagnostics_enabled {
            if self.diagnostics_db_path.trim().is_empty() {
                return Err(
                    "diagnostics_db_path cannot be empty when diagnostics_enabled".to_string(),
                );
            }
            let expanded = expand_tilde(&self.diagnostics_db_path);
            if let Some(parent) = expanded.parent() {
                if !parent.as_os_str().is_empty() && !parent.exists() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        return Err(format!(
                            "Cannot create parent directory {} for diagnostics DB: {}",
                            parent.display(),
                            e
                        ));
                    }
                }
            }
        }

        if !(-60.0..=0.0).contains(&self.agc_target_rms_dbfs) {
            return Err(format!(
                "agc_target_rms_dbfs must be between -60.0 and 0.0, got {}",
                self.agc_target_rms_dbfs
            ));
        }
        if !(0.0..=60.0).contains(&self.agc_max_gain_db) {
            return Err(format!(
                "agc_max_gain_db must be between 0.0 and 60.0, got {}",
                self.agc_max_gain_db
            ));
        }
        if !(1.0..=1000.0).contains(&self.agc_attack_ms) {
            return Err(format!(
                "agc_attack_ms must be between 1.0 and 1000.0, got {}",
                self.agc_attack_ms
            ));
        }
        if !(1.0..=5000.0).contains(&self.agc_release_ms) {
            return Err(format!(
                "agc_release_ms must be between 1.0 and 5000.0, got {}",
                self.agc_release_ms
            ));
        }

        self.directional.validate()?;

        // Warn (but don't error) if model path doesn't exist
        let expanded = expand_tilde(&self.model_path);
        if !expanded.exists() {
            eprintln!("Warning: model path {} does not exist", expanded.display());
        }

        Ok(())
    }
}

/// Expand tilde (~) to home directory in a path
pub fn expand_tilde(path: &str) -> PathBuf {
    if let Some(stripped) = path.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(stripped);
        }
    }
    PathBuf::from(path)
}

fn home_dir() -> Option<PathBuf> {
    if let Some(path) = env_path("HOME") {
        return Some(path);
    }
    if let Some(path) = env_path("USERPROFILE") {
        return Some(path);
    }

    let drive = std::env::var("HOMEDRIVE").ok().filter(|s| !s.is_empty());
    let path = std::env::var("HOMEPATH").ok().filter(|s| !s.is_empty());
    match (drive, path) {
        (Some(drive), Some(path)) => Some(PathBuf::from(format!("{}{}", drive, path))),
        _ => None,
    }
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Convert a chunk duration in milliseconds to samples at 16kHz.
pub fn chunk_ms_to_samples(ms: usize) -> usize {
    16000 * ms / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directional_defaults_off_and_valid() {
        let d = DirectionalSettings::default();
        assert!(!d.enabled);
        assert!(d.device_id.is_empty());
        assert!(d.validate().is_ok());
    }

    #[test]
    fn directional_out_of_range_is_rejected() {
        let mut s = Settings::default();
        s.directional.fade_ms = 10.0;
        assert!(s.validate().unwrap_err().contains("fade_ms"));
        let d = DirectionalSettings {
            threshold_db: 30.0,
            ..DirectionalSettings::default()
        };
        assert!(d.validate().unwrap_err().contains("threshold_db"));
    }

    #[test]
    fn settings_without_a_directional_block_load_with_it_off() {
        let s: Settings = serde_json::from_str(r#"{"chunk_ms": 160}"#).unwrap();
        assert_eq!(s.chunk_ms, 160);
        assert_eq!(s.directional, DirectionalSettings::default());
        // A partial block fills in the rest.
        let s: Settings = serde_json::from_str(r#"{"directional": {"enabled": true}}"#).unwrap();
        assert!(s.directional.enabled);
        assert_eq!(
            s.directional.fade_ms,
            DirectionalSettings::default().fade_ms
        );
    }

    #[test]
    fn directional_tuning_carries_the_saved_values() {
        let d = DirectionalSettings {
            threshold_db: 12.0,
            center_offset_db: 3.0,
            hold_ms: 50.0,
            fade_ms: 400.0,
            surround_only: true,
            ..DirectionalSettings::default()
        };
        let t = d.tuning(true);
        assert_eq!(t.cue.threshold_db, 12.0);
        assert_eq!(t.cue.center_offset_db, 3.0);
        assert_eq!(t.cue.hold_ms, 50.0);
        assert_eq!(t.cue.fade_ms, 400.0);
        assert!(t.surround_only && t.meter);
    }

    #[test]
    fn directional_zone_offsets_default_to_zero_and_reach_the_tuning() {
        let d = DirectionalSettings::default();
        assert_eq!(
            (
                d.front_offset_db,
                d.side_offset_db,
                d.rear_offset_db,
                d.surround_offset_db
            ),
            (0.0, 0.0, 0.0, 0.0)
        );
        let t = DirectionalSettings {
            front_offset_db: 3.0,
            side_offset_db: -2.0,
            rear_offset_db: -4.0,
            surround_offset_db: 1.5,
            ..d
        }
        .tuning(false);
        assert_eq!(t.cue.front_offset_db, 3.0);
        assert_eq!(t.cue.side_offset_db, -2.0);
        assert_eq!(t.cue.rear_offset_db, -4.0);
        assert_eq!(t.cue.surround_offset_db, 1.5);
    }

    #[test]
    fn directional_rejects_out_of_range_offsets_and_bad_colours() {
        let bad_offset = DirectionalSettings {
            rear_offset_db: -20.0,
            ..DirectionalSettings::default()
        };
        assert!(bad_offset
            .validate()
            .unwrap_err()
            .contains("rear_offset_db"));
        for color in ["ffb830", "#ffb83", "#ffb8300", "#gggggg", "", "amber"] {
            let d = DirectionalSettings {
                color: color.to_string(),
                ..DirectionalSettings::default()
            };
            assert!(d.validate().is_err(), "{color:?}");
        }
        for color in ["#ffb830", "#FFFFFF", "#3cdcff"] {
            let d = DirectionalSettings {
                color: color.to_string(),
                ..DirectionalSettings::default()
            };
            assert!(d.validate().is_ok(), "{color:?}");
        }
    }

    #[test]
    fn default_settings_are_valid() {
        let settings = Settings::default();
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn validate_rejects_invalid_chunk_ms() {
        let s = Settings {
            chunk_ms: 999,
            ..Default::default()
        };
        assert!(s.validate().is_err());
        assert!(s.validate().unwrap_err().contains("chunk_ms"));
    }

    #[test]
    fn validate_accepts_all_valid_chunk_ms() {
        for &ms in &[80, 160, 560, 1120] {
            let s = Settings {
                chunk_ms: ms,
                ..Default::default()
            };
            assert!(s.validate().is_ok(), "chunk_ms={} should be valid", ms);
        }
    }

    #[test]
    fn validate_rejects_zero_intra_threads() {
        let s = Settings {
            intra_threads: 0,
            ..Default::default()
        };
        assert!(s.validate().is_err());
        assert!(s.validate().unwrap_err().contains("intra_threads"));
    }

    #[test]
    fn validate_rejects_zero_inter_threads() {
        let s = Settings {
            inter_threads: 0,
            ..Default::default()
        };
        assert!(s.validate().is_err());
        assert!(s.validate().unwrap_err().contains("inter_threads"));
    }

    #[test]
    fn validate_rejects_zero_empty_reset_threshold() {
        let s = Settings {
            empty_reset_threshold: 0,
            ..Default::default()
        };
        assert!(s.validate().is_err());
        assert!(s.validate().unwrap_err().contains("empty_reset_threshold"));
    }

    #[test]
    fn validate_rejects_empty_model_path() {
        let s = Settings {
            model_path: "   ".to_string(),
            ..Default::default()
        };
        assert!(s.validate().is_err());
        assert!(s.validate().unwrap_err().contains("model_path"));
    }

    #[test]
    fn validate_rejects_invalid_theme_mode() {
        let s = Settings {
            theme_mode: "neon".to_string(),
            ..Default::default()
        };
        assert!(s.validate().is_err());
        assert!(s.validate().unwrap_err().contains("theme_mode"));
    }

    #[test]
    fn validate_accepts_all_valid_themes() {
        for theme in &["light", "dark", "system"] {
            let s = Settings {
                theme_mode: theme.to_string(),
                ..Default::default()
            };
            assert!(s.validate().is_ok(), "theme '{}' should be valid", theme);
        }
    }

    #[test]
    fn validate_rejects_vad_threshold_out_of_range() {
        let s = Settings {
            vad_threshold_start: 1.5,
            ..Default::default()
        };
        assert!(s.validate().is_err());

        let s = Settings {
            vad_threshold_end: -0.1,
            ..Default::default()
        };
        assert!(s.validate().is_err());
    }

    #[test]
    fn validate_rejects_start_below_end_threshold() {
        let s = Settings {
            vad_threshold_start: 0.2,
            vad_threshold_end: 0.5,
            ..Default::default()
        };
        assert!(s.validate().is_err());
        assert!(s.validate().unwrap_err().contains("vad_threshold_start"));
    }

    #[test]
    fn validate_accepts_equal_thresholds() {
        let s = Settings {
            vad_threshold_start: 0.5,
            vad_threshold_end: 0.5,
            ..Default::default()
        };
        assert!(s.validate().is_ok());
    }

    #[test]
    fn chunk_ms_to_samples_correct_values() {
        assert_eq!(chunk_ms_to_samples(80), 1280);
        assert_eq!(chunk_ms_to_samples(160), 2560);
        assert_eq!(chunk_ms_to_samples(560), 8960);
        assert_eq!(chunk_ms_to_samples(1120), 17920);
    }

    #[test]
    fn expand_tilde_with_home() {
        let result = expand_tilde("~/some/path");
        // Should expand using the platform's home directory environment.
        assert!(!result.to_string_lossy().starts_with("~/"));
    }

    #[test]
    fn expand_tilde_absolute_path_unchanged() {
        let result = expand_tilde("/absolute/path");
        assert_eq!(result, PathBuf::from("/absolute/path"));
    }

    #[test]
    fn expand_tilde_relative_path_unchanged() {
        let result = expand_tilde("relative/path");
        assert_eq!(result, PathBuf::from("relative/path"));
    }

    #[test]
    fn serde_roundtrip() {
        let settings = Settings::default();
        let json = serde_json::to_string(&settings).unwrap();
        let deserialized: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.chunk_ms, settings.chunk_ms);
        assert_eq!(deserialized.model_path, settings.model_path);
        assert_eq!(deserialized.theme_mode, settings.theme_mode);
    }

    #[test]
    fn serde_missing_fields_use_defaults() {
        // Simulate a settings file that only has some fields
        let json = r#"{"chunk_ms": 160}"#;
        let settings: Settings = serde_json::from_str(json).unwrap();
        assert_eq!(settings.chunk_ms, 160);
        // All other fields should be defaults
        assert_eq!(settings.intra_threads, 2);
        assert!(settings.punctuation_reset);
    }

    #[test]
    fn redacted_blanks_the_api_key_and_keeps_everything_else() {
        let s = Settings {
            soniox_api_key: "super-secret".to_string(),
            soniox_model: "stt-rt-v6".to_string(),
            font_family: "Victor Mono".to_string(),
            ..Default::default()
        };

        let r = s.redacted();

        assert_eq!(r.soniox_api_key, "");
        assert_eq!(r.soniox_model, "stt-rt-v6");
        assert_eq!(r.font_family, "Victor Mono");
        // The original is untouched.
        assert_eq!(s.soniox_api_key, "super-secret");
    }

    #[test]
    fn redacted_output_does_not_serialize_the_key() {
        let s = Settings {
            soniox_api_key: "super-secret".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_string(&s.redacted()).unwrap();
        assert!(!json.contains("super-secret"));
    }

    #[test]
    fn debug_never_prints_the_api_key() {
        let s = Settings {
            soniox_api_key: "super-secret".to_string(),
            ..Default::default()
        };
        let printed = format!("{s:?}");
        assert!(!printed.contains("super-secret"));
        assert!(printed.contains("<redacted>"));

        let empty = Settings::default();
        assert!(format!("{empty:?}").contains("<unset>"));
    }

    #[test]
    fn has_soniox_api_key_reports_presence_only() {
        let mut s = Settings::default();
        assert!(!s.has_soniox_api_key());
        s.soniox_api_key = "k".to_string();
        assert!(s.has_soniox_api_key());
    }

    #[cfg(feature = "asr-soniox")]
    #[test]
    fn soniox_is_selectable_once_a_key_is_stored() {
        let s = Settings {
            asr_provider: "soniox".to_string(),
            soniox_api_key: "k".to_string(),
            ..Default::default()
        };
        assert!(s.validate().is_ok());
    }

    #[cfg(feature = "asr-soniox")]
    #[test]
    fn soniox_without_a_key_is_rejected() {
        // Selecting the provider with no key would otherwise fail at Start,
        // well after the point where the user could tell why.
        let mut s = Settings {
            asr_provider: "soniox".to_string(),
            ..Default::default()
        };
        let err = s.validate().expect_err("a key is required");
        assert!(err.contains("API key"));

        s.soniox_api_key = "   ".to_string();
        assert!(s.validate().is_err(), "whitespace is not a key");
    }

    #[cfg(not(feature = "asr-soniox"))]
    #[test]
    fn soniox_is_not_selectable_without_its_feature() {
        let s = Settings {
            asr_provider: "soniox".to_string(),
            soniox_api_key: "k".to_string(),
            ..Default::default()
        };
        let err = s.validate().expect_err("soniox is not compiled in");
        assert!(err.contains("Invalid asr_provider"));
    }

    #[test]
    fn unknown_provider_is_rejected() {
        let s = Settings {
            asr_provider: "not-a-provider".to_string(),
            ..Default::default()
        };
        assert!(s.validate().is_err());
    }

    #[test]
    fn nemotron_language_defaults_to_auto() {
        assert_eq!(Settings::default().nemotron_language, "auto");
        let s: Settings = serde_json::from_str(r#"{"chunk_ms":560}"#).unwrap();
        assert_eq!(s.nemotron_language, "auto");
    }

    #[test]
    fn validate_accepts_every_listed_nemotron_language() {
        for l in NEMOTRON_LANGUAGES {
            let s = Settings {
                nemotron_language: l.code.to_string(),
                ..Default::default()
            };
            assert!(s.validate().is_ok(), "{} should be valid", l.code);
        }
    }

    #[test]
    fn validate_rejects_unknown_nemotron_language() {
        for bad in ["", "xx-XX", "en_us", "EN-US"] {
            let s = Settings {
                nemotron_language: bad.to_string(),
                ..Default::default()
            };
            let err = s.validate().expect_err(bad);
            assert!(err.contains("nemotron_language"));
        }
    }

    #[test]
    fn nemotron_language_list_matches_the_model_card() {
        let count = |tier| NEMOTRON_LANGUAGES.iter().filter(|l| l.tier == tier).count();
        assert_eq!(NEMOTRON_LANGUAGES.len(), 40);
        assert_eq!(count(LanguageTier::TranscriptionReady), 19);
        assert_eq!(count(LanguageTier::BroadCoverage), 13);
        assert_eq!(count(LanguageTier::AdaptationReady), 8);
        // Ordered by tier, so a UI can render it without sorting.
        assert!(NEMOTRON_LANGUAGES
            .windows(2)
            .all(|w| w[0].tier as u8 <= w[1].tier as u8));
        let mut codes: Vec<_> = NEMOTRON_LANGUAGES.iter().map(|l| l.code).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), 40, "duplicate code");
    }

    #[test]
    fn nemotron_diarization_defaults_on() {
        assert!(Settings::default().nemotron_diarization);
        // Existing settings files without the field turn it on too.
        let s: Settings = serde_json::from_str(r#"{"chunk_ms":560}"#).unwrap();
        assert!(s.nemotron_diarization);
        assert_eq!(s.diarization_latency, "low");
        assert_eq!(s.diarization_model_path, "~/models/nemotron3_diar_v3.onnx");
    }

    #[test]
    fn validate_rejects_unknown_diarization_latency() {
        let s = Settings {
            diarization_latency: "offline".to_string(),
            ..Default::default()
        };
        let err = s.validate().expect_err("offline is not a live preset");
        assert!(err.contains("diarization_latency"));
        for ok in VALID_DIARIZATION_LATENCIES {
            let s = Settings {
                diarization_latency: ok.to_string(),
                ..Default::default()
            };
            assert!(s.validate().is_ok(), "{ok} should be valid");
        }
    }

    #[test]
    fn missing_diarization_model_does_not_block_saving() {
        // On by default, so a machine without the diarizer must still validate.
        let s = Settings {
            nemotron_diarization: true,
            diarization_model_path: "/definitely/not/here.onnx".to_string(),
            ..Default::default()
        };
        assert!(s.validate().is_ok());
    }

    #[test]
    fn existing_config_files_load_without_the_new_fields() {
        // Files written before the Soniox fields existed must still parse.
        let json = r#"{"model_path":"/m","chunk_ms":560,"theme_mode":"dark"}"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert_eq!(s.asr_provider, "nemotron");
        assert_eq!(s.soniox_model, "stt-rt-v6");
        assert_eq!(s.soniox_api_key, "");
        assert!(s.soniox_diarization);
    }
}
