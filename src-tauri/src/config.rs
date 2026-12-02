use serde::{Deserialize, Serialize};
use std::collections::HashMap;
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
            x: 530,
            y: 740,
            width: 860,
            font_size: 18,
            bg_opacity: 175,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct GameProfile {
    pub source_lang: String,
    pub target_lang: String,
    pub capture_mode: String,
    pub ocr_region: OcrRegion,
    pub auto_subtitle_mode: bool,
    pub smart_subtitle_filter: bool,
    pub game_context: String,
    pub glossary: String,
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
    pub auto_subtitle_mode: bool,      // auto-locate & track game sub area without manual cropping
    pub auto_lock_subtitle_band: bool, // narrow scan band after 5 distinct lines in same Y region
    pub smart_subtitle_filter: bool,   // filter out corner HUD / watermarks via OCR word geometry
    pub target_process: String,      // empty = any window
    pub only_when_game_focused: bool,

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
    pub tts_engine: String, // "auto" | "offline_vi" | "google_tts"
    pub tts_volume: u8,     // 0..100
    pub tts_speed: f32,     // 0.8..2.2
    pub interrupt_previous_tts: bool,

    // Overlay
    pub overlay: OverlayConfig,

    // Per-game remembered settings keyed by lowercase exe_name
    pub game_profiles: HashMap<String, GameProfile>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            source_lang: "en".into(),
            target_lang: "vi".into(),
            capture_mode: "screen_ocr".into(),
            ocr_engine: "paddle_ocr".into(),
            ocr_interval_ms: 45,
            ocr_diff_threshold: 3.2,
            ocr_region: OcrRegion::default(),
            auto_subtitle_mode: true,
            auto_lock_subtitle_band: true,
            smart_subtitle_filter: true,
            target_process: String::new(),
            only_when_game_focused: true,
            audio_device_name: String::new(),
            stt_engine: "groq_whisper".into(),
            vad_energy_threshold: 0.015,
            vad_silence_ms: 350,
            vad_max_phrase_ms: 7500,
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
            tts_engine: "auto".into(),
            tts_volume: 90,
            tts_speed: 1.70,
            interrupt_previous_tts: false,
            overlay: OverlayConfig::default(),
            game_profiles: HashMap::new(),
        }
    }
}

#[allow(dead_code)]
pub fn config_file_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("GameLiveDub").join("config.json")
}

/// Removes any leftover persisted app directory (`%APPDATA%\GameLiveDub`) so every launch
/// behaves like a fresh installation and leaves zero saved settings/history after exit.
pub fn wipe_persisted_data() {
    let path = config_file_path();
    if let Some(dir) = path.parent() {
        let _ = fs::remove_dir_all(dir);
    } else {
        let _ = fs::remove_file(path);
    }
}

impl AppConfig {
    #[allow(dead_code)]
    pub fn load_from(path: &Path) -> Self {
        let mut cfg: Self = match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        };
        // Clean up stale explorer.exe desktop lock if saved by an earlier build
        if cfg.target_process.trim().eq_ignore_ascii_case("explorer.exe") {
            cfg.target_process.clear();
            cfg.ocr_region = OcrRegion::default();
        }
        cfg
    }

    #[allow(dead_code)]
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(path, json).map_err(|e| e.to_string())
    }

    pub fn save_active_profile(&mut self) {
        let exe = self.target_process.trim().to_ascii_lowercase();
        if exe.is_empty() {
            return;
        }
        self.game_profiles.insert(
            exe,
            GameProfile {
                source_lang: self.source_lang.clone(),
                target_lang: self.target_lang.clone(),
                capture_mode: self.capture_mode.clone(),
                ocr_region: self.ocr_region.clone(),
                auto_subtitle_mode: self.auto_subtitle_mode,
                smart_subtitle_filter: self.smart_subtitle_filter,
                game_context: self.game_context.clone(),
                glossary: self.glossary.clone(),
            },
        );
    }

    pub fn apply_profile_for_process(&mut self, exe_name: &str) -> bool {
        let key = exe_name.trim().to_ascii_lowercase();
        if key.is_empty() {
            return false;
        }
        let Some(p) = self.game_profiles.get(&key).cloned() else {
            return false;
        };
        if !p.source_lang.is_empty() {
            self.source_lang = p.source_lang;
        }
        if !p.target_lang.is_empty() {
            self.target_lang = p.target_lang;
        }
        if !p.capture_mode.is_empty() {
            self.capture_mode = p.capture_mode;
        }
        if p.ocr_region.is_valid() {
            self.ocr_region = p.ocr_region;
        }
        self.auto_subtitle_mode = p.auto_subtitle_mode;
        self.smart_subtitle_filter = p.smart_subtitle_filter;
        self.game_context = p.game_context;
        self.glossary = p.glossary;
        true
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

    #[test]
    fn per_game_profile_saves_and_restores() {
        let mut cfg = AppConfig::default();
        cfg.target_process = "FatalFrame2.exe".into();
        cfg.source_lang = "ja".into();
        cfg.game_context = "Kinh di Nhat".into();
        cfg.save_active_profile();

        cfg.target_process = "GTA5.exe".into();
        cfg.source_lang = "en".into();
        cfg.game_context = "Hanh dong".into();
        cfg.save_active_profile();

        assert!(cfg.apply_profile_for_process("fatalframe2.exe"));
        assert_eq!(cfg.source_lang, "ja");
        assert_eq!(cfg.game_context, "Kinh di Nhat");
    }
}
