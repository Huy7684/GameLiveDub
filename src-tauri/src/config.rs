use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct OcrRegion {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

impl Default for OcrRegion {
    fn default() -> Self {
        Self {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
        }
    }
}

impl OcrRegion {
    pub fn is_valid(&self) -> bool {
        self.width >= 20 && self.height >= 20
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    pub enabled: bool,
    pub locked: bool,
    pub show_original: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub font_size: u32,
    pub bg_opacity: u8,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            locked: false,
            show_original: true,
            x: 260,
            y: 760,
            width: 860,
            font_size: 18,
            bg_opacity: 175,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub source_lang: String,
    pub target_lang: String,
    pub capture_mode: String, // "both" | "screen_ocr" | "audio_loopback"

    // Screen OCR
    pub ocr_engine: String, // "windows_ocr" | "gemini_vision" | "openai_vision"
    pub ocr_interval_ms: u64,
    pub ocr_diff_threshold: f32,
    pub ocr_region: OcrRegion,
    pub target_process: String,        // empty = any window
    pub only_when_game_focused: bool,  // pause OCR when user Alt+Tabs away
    pub subtitle_contrast_boost: bool, // brighten light subtitles on dark backgrounds

    // Audio Loopback & STT
    pub audio_device_name: String, // empty = default output loopback
    pub stt_engine: String,        // "google_free" | "groq_whisper" | "openai_whisper" | "gemini_audio"
    pub vad_energy_threshold: f32,
    pub vad_silence_ms: u64,
    pub vad_max_phrase_ms: u64,
    pub vad_min_speech_ms: u64,
    pub echo_gate_enabled: bool,

    // Translation
    pub translator_engine: String, // "google_free" | "gemini" | "groq" | "openai" | "ollama"
    pub ai_api_key: String,
    pub stt_api_key: String,
    pub ai_base_url: String,
    pub ai_model: String,
    pub game_context: String,
    pub glossary: String,

    // Live Dubbing (TTS)
    pub dubbing_enabled: bool,
    pub tts_engine: String,       // "google_tts" | "windows_offline"
    pub tts_voice: String,        // optional Windows voice display/id
    pub tts_tone_preset: String,  // "auto" | "horror" | "action" | "calm" | "neutral"
    pub tts_pitch_semitones: f32, // -5.0..+5.0 base pitch shift
    pub tts_auto_emotion: bool,   // adapt rate/pitch/vol to punctuation & game RMS
    pub tts_volume: u8,           // 0..100
    pub tts_speed: f32,           // 0.8..1.6
    pub interrupt_previous_tts: bool,

    // Overlay
    pub overlay: OverlayConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            source_lang: "en".into(),
            target_lang: "vi".into(),
            capture_mode: "both".into(),
            ocr_engine: "windows_ocr".into(),
            ocr_interval_ms: 400,
            ocr_diff_threshold: 2.8,
            ocr_region: OcrRegion::default(),
            target_process: String::new(),
            only_when_game_focused: true,
            subtitle_contrast_boost: true,
            audio_device_name: String::new(),
            stt_engine: "groq_whisper".into(),
            vad_energy_threshold: 0.015,
            vad_silence_ms: 450,
            vad_max_phrase_ms: 3800,
            vad_min_speech_ms: 300,
            echo_gate_enabled: true,
            translator_engine: "google_free".into(),
            ai_api_key: String::new(),
            stt_api_key: String::new(),
            ai_base_url: String::new(),
            ai_model: String::new(),
            game_context: String::new(),
            glossary: String::new(),
            dubbing_enabled: true,
            tts_engine: "google_tts".into(),
            tts_voice: String::new(),
            tts_tone_preset: "auto".into(),
            tts_pitch_semitones: 0.0,
            tts_auto_emotion: true,
            tts_volume: 90,
            tts_speed: 1.15,
            interrupt_previous_tts: true,
            overlay: OverlayConfig::default(),
        }
    }
}

pub fn config_file_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("GameLiveDub").join("config.json")
}

impl AppConfig {
    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(path, json).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip() {
        let mut cfg = AppConfig::default();
        cfg.source_lang = "ja".into();
        cfg.ocr_region = OcrRegion {
            left: 100,
            top: 800,
            width: 900,
            height: 150,
        };
        let dir = std::env::temp_dir().join("autodich_rust_test_cfg");
        let path = dir.join("cfg.json");
        cfg.save_to(&path).unwrap();
        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.source_lang, "ja");
        assert_eq!(loaded.ocr_region, cfg.ocr_region);
        let _ = fs::remove_dir_all(dir);
    }
}
