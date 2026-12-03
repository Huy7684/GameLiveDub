use crate::audio;
use crate::config::{AppConfig, OcrRegion};
use crate::ocr;
use crate::stt;
use crate::text_filter::{
    normalize_text, text_similarity, word_overlap_similarity, RecentTextDeduplicator,
};
use crate::translator::TranslatorEngine;
use crate::tts::TtsEngine;
use parking_lot::{Mutex, RwLock};
use reqwest::Client;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

const LOCK_STREAK_REQUIRED: u32 = 3;
const TRACKER_HISTORY_WINDOW: usize = 5;

struct WindowScanState {
    tracker: AutoSubtitleTracker,
    prev_luma: Option<Vec<u8>>,
    probe_luma: Option<Vec<u8>>,
    last_full_size: Option<(u32, u32)>,
}

impl WindowScanState {
    fn new() -> Self {
        Self {
            tracker: AutoSubtitleTracker::new(),
            prev_luma: None,
            probe_luma: None,
            last_full_size: None,
        }
    }
}

/// Learns the game's subtitle vertical band after 5-of-7 distinct dialogue hits in the same region,
/// then crops scans to that band for ~3x faster OCR while probing full screen when quiet.
struct AutoSubtitleTracker {
    locked_norm: Option<(f32, f32)>,
    recent_bands: Vec<(f32, f32)>,
    last_seen_text: String,
    last_sub_at: Instant,
    last_probe_at: Instant,
}

impl AutoSubtitleTracker {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            locked_norm: None,
            recent_bands: Vec::with_capacity(TRACKER_HISTORY_WINDOW),
            last_seen_text: String::new(),
            last_sub_at: now,
            last_probe_at: now,
        }
    }

    fn reset(&mut self) {
        self.locked_norm = None;
        self.recent_bands.clear();
        self.last_seen_text.clear();
        let now = Instant::now();
        self.last_sub_at = now;
        self.last_probe_at = now;
    }

    fn current_scan_region(&self, full_band: &OcrRegion) -> (OcrRegion, bool) {
        let Some((y0, y1)) = self.locked_norm else {
            return (full_band.clone(), false);
        };
        let fh = full_band.height as f32;
        let top_rel = (y0 * fh).round().max(0.0) as i32;
        let bot_rel = (y1 * fh).round().min(fh) as i32;
        let h = (bot_rel - top_rel).max(120).min(full_band.height as i32) as u32;
        (
            OcrRegion {
                left: full_band.left,
                top: full_band.top + top_rel,
                width: full_band.width,
                height: h,
            },
            true,
        )
    }

    fn should_probe_full_band(&self) -> bool {
        let (wait_ms, gap_ms) = if self.locked_norm.is_some() {
            (5500, 5000)
        } else if self.last_seen_text.is_empty() {
            // Fast 1.4s discovery for top/middle RPG dialogue boxes when no bottom sub exists yet
            (1400, 2500)
        } else {
            (4500, 5000)
        };
        self.last_sub_at.elapsed() >= Duration::from_millis(wait_ms)
            && self.last_probe_at.elapsed() >= Duration::from_millis(gap_ms)
    }

    fn wants_full_band_while_unlocked(&self) -> bool {
        self.locked_norm.is_none()
            && self
                .recent_bands
                .last()
                .is_some_and(|(y0, y1)| (*y0 + *y1) * 0.5 < 0.62)
    }

    fn mark_probe_run(&mut self) {
        self.last_probe_at = Instant::now();
    }

    /// Updates band state with a detected subtitle. Returns `true` if lock state changed.
    fn record_observation(
        &mut self,
        text: &str,
        active_region: &OcrRegion,
        full_band: &OcrRegion,
        local_y: Option<(f32, f32)>,
        was_probe: bool,
    ) -> bool {
        let alpha_cnt = text.chars().filter(|c| c.is_alphanumeric()).count();
        if alpha_cnt < 6 || full_band.height == 0 {
            return false;
        }
        let Some((ly0, ly1)) = local_y else {
            return false;
        };

        let abs_y0 = active_region.top as f32 + ly0 * (active_region.height as f32);
        let abs_y1 = active_region.top as f32 + ly1 * (active_region.height as f32);
        let fh = full_band.height as f32;
        let full_y0 = ((abs_y0 - full_band.top as f32) / fh).clamp(0.0, 1.0);
        let full_y1 = ((abs_y1 - full_band.top as f32) / fh).clamp(full_y0, 1.0);
        let full_center = (full_y0 + full_y1) * 0.5;

        self.last_sub_at = Instant::now();

        if was_probe {
            if let Some((lock0, lock1)) = self.locked_norm {
                if alpha_cnt >= 10 && (full_center < lock0 - 0.04 || full_center > lock1 + 0.04) {
                    // Dialogue shifted to another area on screen -> unlock & track new band
                    self.locked_norm = None;
                    self.recent_bands.clear();
                    self.recent_bands.push((full_y0, full_y1));
                    self.last_seen_text = text.to_string();
                    return true;
                }
            }
            return false;
        }

        if self.locked_norm.is_some() {
            return false;
        }

        // Only advance voting window when reading genuinely distinct dialogue lines
        if !self.last_seen_text.is_empty() && text_similarity(text, &self.last_seen_text) >= 0.78 {
            return false;
        }
        self.last_seen_text = text.to_string();

        self.recent_bands.push((full_y0, full_y1));
        if self.recent_bands.len() > TRACKER_HISTORY_WINDOW {
            self.recent_bands.remove(0);
        }

        let matching: Vec<(f32, f32)> = self
            .recent_bands
            .iter()
            .copied()
            .filter(|(y0, y1)| (((y0 + y1) * 0.5) - full_center).abs() <= 0.14)
            .collect();

        if matching.len() >= LOCK_STREAK_REQUIRED as usize {
            let min_y0 = matching.iter().map(|b| b.0).fold(f32::INFINITY, f32::min);
            let max_y1 = matching.iter().map(|b| b.1).fold(0.0f32, f32::max);
            let center_y = (min_y0 + max_y1) * 0.5;
            let (mut lo, mut hi) = if center_y >= 0.55 {
                // Bottom-half subtitles shift vertically between cutscenes (~0.80) and gameplay (~0.97).
                // Keep the bottom anchor all the way at 1.0 so gameplay lines are never clipped.
                ((min_y0 - 0.14).clamp(0.56, 0.68), 1.0f32)
            } else {
                (
                    (min_y0 - 0.08).clamp(0.0, 1.0),
                    (max_y1 + 0.06).clamp(0.0, 1.0),
                )
            };
            if hi - lo < 0.25 {
                let extra = (0.25 - (hi - lo)) * 0.5;
                lo = (lo - extra).clamp(0.0, 1.0);
                hi = (hi + extra).clamp(0.0, 1.0);
                if hi - lo < 0.25 {
                    if lo == 0.0 {
                        hi = 0.25f32.min(1.0);
                    } else {
                        lo = (hi - 0.25).max(0.0);
                    }
                }
            }
            self.locked_norm = Some((lo, hi));
            self.recent_bands.clear();
            return true;
        }
        false
    }
}

struct RealtimeEmitGuard {
    latest_ocr_seq: AtomicU64,
    latest_emitted_seq: AtomicU64,
    last_spoken: Mutex<Option<(String, Instant)>>,
}

impl RealtimeEmitGuard {
    fn new() -> Self {
        Self {
            latest_ocr_seq: AtomicU64::new(0),
            latest_emitted_seq: AtomicU64::new(0),
            last_spoken: Mutex::new(None),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SubtitleEvent {
    pub source_tag: String,
    pub original_text: String,
    pub translated_text: String,
    pub latency_ms: u64,
    pub ocr_ms: u64,
    pub trans_ms: u64,
}

pub struct PipelineManager {
    pub cfg: Arc<RwLock<AppConfig>>,
    pub translator: Arc<TranslatorEngine>,
    pub tts: Arc<TtsEngine>,
    pub client: Client,
    running: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    ocr_reset: Arc<AtomicBool>,
    target_hwnd: Arc<AtomicU64>,
    dedup: Arc<Mutex<RecentTextDeduplicator>>,
    overlay_capsule_rect: Arc<Mutex<Option<OcrRegion>>>,
}

impl PipelineManager {
    pub fn new(cfg: AppConfig) -> Self {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(6))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(4)
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            cfg: Arc::new(RwLock::new(cfg)),
            translator: Arc::new(TranslatorEngine::new()),
            tts: Arc::new(TtsEngine::new()),
            client,
            running: Arc::new(AtomicBool::new(false)),
            stop_flag: Arc::new(AtomicBool::new(true)),
            ocr_reset: Arc::new(AtomicBool::new(false)),
            target_hwnd: Arc::new(AtomicU64::new(0)),
            dedup: Arc::new(Mutex::new(RecentTextDeduplicator::new(0.85, 6.0, 14))),
            overlay_capsule_rect: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_overlay_capsule_rect(&self, rect: Option<OcrRegion>) {
        *self.overlay_capsule_rect.lock() = rect.filter(|r| r.width >= 10 && r.height >= 10);
    }

    pub fn self_ui_rects(&self, app: &AppHandle) -> Vec<OcrRegion> {
        collect_self_ui_rects(app, &self.overlay_capsule_rect)
    }

    pub fn set_target_hwnd(&self, hwnd: u64) {
        self.target_hwnd.store(hwnd, Ordering::Relaxed);
    }

    pub fn get_target_hwnd(&self) -> u64 {
        self.target_hwnd.load(Ordering::Relaxed)
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn reset_ocr_diff(&self) {
        self.ocr_reset.store(true, Ordering::Relaxed);
        self.dedup.lock().clear();
        self.translator.clear_history();
    }

    pub fn start(&self, app: AppHandle) -> bool {
        if self.running.swap(true, Ordering::SeqCst) {
            return true;
        }
        self.stop_flag.store(false, Ordering::SeqCst);
        self.ocr_reset.store(true, Ordering::Relaxed);
        self.dedup.lock().clear();
        self.translator.clear_history();

        let mode = self.cfg.read().capture_mode.clone();
        self.prewarm_ai_models();

        if mode == "screen_ocr" || mode == "both" {
            self.spawn_ocr_loop(app.clone());
        }
        if mode == "audio_loopback" || mode == "both" {
            self.spawn_audio_loop(app.clone());
        }

        let _ = app.emit("pipeline-status", true);
        true
    }

    pub fn prewarm_ai_models(&self) {
        let cfg = self.cfg.read().clone();
        let client = self.client.clone();
        if cfg.ocr_engine == "paddle_ocr" && crate::ocr_paddle::is_available_for_lang(&cfg.source_lang) {
            let lang = cfg.source_lang.clone();
            tauri::async_runtime::spawn_blocking(move || {
                crate::ocr_paddle::prewarm_for_lang(&lang);
            });
        }
        // Prewarm Google Translate & Google TTS TLS sockets on startup so the very first line has zero handshake delay
        let warm_client = client.clone();
        let warm_tts = cfg.dubbing_enabled;
        let warm_lang = if cfg.target_lang.trim().is_empty() {
            "vi".to_string()
        } else {
            cfg.target_lang.clone()
        };
        let warm_trans = cfg.translator_engine == "google_free";
        tauri::async_runtime::spawn(async move {
            if warm_trans {
                let _ = warm_client
                    .get("https://clients5.google.com/translate_a/t")
                    .timeout(Duration::from_millis(1200))
                    .query(&[("client", "dict-chrome-ex"), ("sl", "en"), ("tl", warm_lang.as_str()), ("q", "ok")])
                    .header("User-Agent", "Mozilla/5.0")
                    .send()
                    .await;
            }
            if warm_tts {
                let _ = warm_client
                    .get("https://translate.google.com/translate_tts")
                    .timeout(Duration::from_millis(1200))
                    .query(&[("ie", "UTF-8"), ("tl", warm_lang.as_str()), ("client", "tw-ob"), ("ttsspeed", "1"), ("q", "a")])
                    .header("User-Agent", "Mozilla/5.0")
                    .send()
                    .await;
            }
        });
        let key = cfg.ai_api_key.trim().to_string();
        if key.is_empty() {
            return;
        }
        tauri::async_runtime::spawn(async move {
            let base_url = cfg.ai_base_url.trim().trim_end_matches('/').to_string();
            match cfg.translator_engine.as_str() {
                "gemini" => {
                    let _ = crate::ai_models::get_candidate_models(
                        &client,
                        crate::ai_models::ProviderKind::Gemini,
                        crate::ai_models::ModelCapability::Text,
                        "https://generativelanguage.googleapis.com/v1beta",
                        &key,
                        &cfg.ai_model,
                    )
                    .await;
                }
                "groq" => {
                    let url = if base_url.is_empty() {
                        "https://api.groq.com/openai/v1"
                    } else {
                        base_url.as_str()
                    };
                    let _ = crate::ai_models::get_candidate_models(
                        &client,
                        crate::ai_models::ProviderKind::Groq,
                        crate::ai_models::ModelCapability::Text,
                        url,
                        &key,
                        &cfg.ai_model,
                    )
                    .await;
                }
                "openai" => {
                    let url = if base_url.is_empty() {
                        "https://api.openai.com/v1"
                    } else {
                        base_url.as_str()
                    };
                    let _ = crate::ai_models::get_candidate_models(
                        &client,
                        crate::ai_models::ProviderKind::OpenAi,
                        crate::ai_models::ModelCapability::Text,
                        url,
                        &key,
                        &cfg.ai_model,
                    )
                    .await;
                }
                _ => {}
            }
        });
    }

    pub fn stop(&self, app: &AppHandle) -> bool {
        if !self.running.swap(false, Ordering::SeqCst) {
            return false;
        }
        self.stop_flag.store(true, Ordering::SeqCst);
        self.tts.stop_current();
        let _ = app.emit("audio-level", 0.0f32);
        let _ = app.emit("pipeline-status", false);
        false
    }

    fn spawn_ocr_loop(&self, app: AppHandle) {
        let stop_flag = self.stop_flag.clone();
        let ocr_reset = self.ocr_reset.clone();
        let target_hwnd_arc = self.target_hwnd.clone();
        let cfg_lock = self.cfg.clone();
        let client = self.client.clone();
        let dedup = self.dedup.clone();
        let translator = self.translator.clone();
        let tts = self.tts.clone();
        let overlay_capsule_rect = self.overlay_capsule_rect.clone();

        tauri::async_runtime::spawn(async move {
            let mut win_states: HashMap<u64, WindowScanState> = HashMap::new();
            let mut was_focus_paused = false;
            let mut empty_recheck_at: Option<Instant> = None;
            let mut empty_retry_left: u8 = 0;
            let mut last_full_ocr_at: Option<Instant> = None;
            let mut last_paddle_done_at: Option<Instant> = None;
            let emit_guard = Arc::new(RealtimeEmitGuard::new());

            while !stop_flag.load(Ordering::Relaxed) {
                let cfg = cfg_lock.read().clone();
                let interval = Duration::from_millis(cfg.ocr_interval_ms.clamp(35, 3000));
                let cur_hwnd = target_hwnd_arc.load(Ordering::Relaxed);

                if ocr_reset.swap(false, Ordering::Relaxed) {
                    win_states.clear();
                    empty_recheck_at = None;
                    empty_retry_left = 0;
                    last_full_ocr_at = None;
                    last_paddle_done_at = None;
                }

                let target_locked = cur_hwnd != 0 || !cfg.target_process.trim().is_empty();
                if cfg.only_when_game_focused
                    && target_locked
                    && !crate::window_focus::is_target_focused(cur_hwnd, &cfg.target_process)
                {
                    if !was_focus_paused {
                        was_focus_paused = true;
                        let _ = app.emit("focus-paused", true);
                    }
                    tokio::time::sleep(interval).await;
                    continue;
                } else if was_focus_paused {
                    was_focus_paused = false;
                    let _ = app.emit("focus-paused", false);
                }

                // In Auto Subtitle Mode, each window (`win.hwnd`) keeps its own learned band in RAM
                // so Alt+Tabbing out to reply to a message never wipes your game's learned lock.
                let (state_key, active_region, full_band_opt, is_probe, is_locked) = if cfg.auto_subtitle_mode {
                    if let Some(win) =
                        crate::window_focus::find_target_window(cur_hwnd, &cfg.target_process)
                    {
                        let key = win.hwnd;
                        let full_band = crate::window_focus::subtitle_scan_band(&win.rect);
                        let ws = win_states.entry(key).or_insert_with(WindowScanState::new);
                        if !cfg.auto_lock_subtitle_band {
                            ws.tracker.reset();
                        }
                        if ws.last_full_size.is_some_and(|(pw, ph)| {
                            pw.abs_diff(full_band.width) > 40 || ph.abs_diff(full_band.height) > 40
                        }) {
                            ws.tracker.reset();
                            ws.prev_luma = None;
                            ws.probe_luma = None;
                        }
                        ws.last_full_size = Some((full_band.width, full_band.height));

                        if cfg.auto_lock_subtitle_band && ws.tracker.should_probe_full_band() {
                            ws.tracker.mark_probe_run();
                            (key, Some(full_band.clone()), Some(full_band), true, false)
                        } else if cfg.auto_lock_subtitle_band {
                            let (scan, locked) = ws.tracker.current_scan_region(&full_band);
                            let region = if locked || ws.tracker.wants_full_band_while_unlocked() {
                                scan
                            } else {
                                crate::window_focus::default_dialogue_band(&win.rect)
                            };
                            (key, Some(region), Some(full_band), false, locked)
                        } else {
                            // If auto-locking is disabled, scan the full game window so RPG/top dialogue works
                            (key, Some(full_band.clone()), Some(full_band), false, false)
                        }
                    } else if cfg.ocr_region.is_valid() {
                        (0u64, Some(cfg.ocr_region.clone()), None, false, true)
                    } else {
                        (0u64, None, None, false, false)
                    }
                } else if cfg.ocr_region.is_valid() {
                    if let Some(ws) = win_states.get_mut(&0) {
                        ws.tracker.reset();
                    }
                    (0u64, Some(cfg.ocr_region.clone()), None, false, true)
                } else {
                    (0u64, None, None, false, false)
                };

                if let Some(region) = active_region {
                    let is_paddle_mode = cfg.ocr_engine == "paddle_ocr";
                    let is_strip_region = region.height <= 560
                        || (region.width >= 1000 && region.height * 100 <= region.width * 46);
                    let full_scan_cooldown_ok = is_locked
                        || is_strip_region
                        || last_full_ocr_at
                            .map_or(true, |t| t.elapsed() >= Duration::from_millis(180));
                    if full_scan_cooldown_ok {
                        let exclude_rects = collect_self_ui_rects(&app, &overlay_capsule_rect);
                        let cap_region = region.clone();
                        let cap_res = tokio::task::spawn_blocking(move || ocr::capture_region_rgba(&cap_region)).await;

                        match cap_res {
                            Ok(Ok((w, h, mut rgba))) => {
                                ocr::mask_excluded_rects(&mut rgba, w, h, &region, &exclude_rects);
                                let luma = ocr::downsample_luma(&rgba, w, h);
                                let (diff, row_diff) = {
                                    let ws = win_states.entry(state_key).or_insert_with(WindowScanState::new);
                                    let ref_luma = if is_probe { &ws.probe_luma } else { &ws.prev_luma };
                                    match ref_luma {
                                        Some(prev) => (
                                            ocr::mean_luma_diff(prev, &luma),
                                            ocr::peak_row_luma_diff(prev, &luma),
                                        ),
                                        None => (255.0, 255.0),
                                    }
                                };

                                let recheck_due = empty_recheck_at.is_some_and(|at| Instant::now() >= at);
                                let paddle_gap_ok = !is_paddle_mode
                                    || recheck_due
                                    || row_diff >= 4.5
                                    || last_paddle_done_at
                                        .map_or(true, |t| t.elapsed() >= Duration::from_millis(60));
                                let changed = paddle_gap_ok
                                    && if is_probe {
                                        diff >= cfg.ocr_diff_threshold.max(4.5) || row_diff >= 8.5
                                    } else {
                                        recheck_due || diff >= cfg.ocr_diff_threshold || row_diff >= 3.8
                                    };

                                if changed {
                                    empty_recheck_at = None;
                                    {
                                        let ws = win_states.entry(state_key).or_insert_with(WindowScanState::new);
                                        if is_probe {
                                            ws.probe_luma = Some(luma);
                                        } else {
                                            ws.prev_luma = Some(luma);
                                        }
                                    }
                                    if !is_locked && region.height > 480 {
                                        last_full_ocr_at = Some(Instant::now());
                                    }
                                    let t0 = Instant::now();
                                    let ocr_res = ocr::run_ocr(&client, rgba, w, h, &cfg, region.clone(), exclude_rects).await;
                                    if is_paddle_mode {
                                        last_paddle_done_at = Some(Instant::now());
                                    }

                                    match ocr_res {
                                        Ok(outcome) if !outcome.text.trim().is_empty() => {
                                            let ocr_ms = t0.elapsed().as_millis() as u64;
                                            if cfg.auto_lock_subtitle_band {
                                                if let Some(full_band) = &full_band_opt {
                                                    let ws = win_states.entry(state_key).or_insert_with(WindowScanState::new);
                                                    let effective_probe = is_probe && ws.tracker.current_scan_region(full_band).1;
                                                    if ws.tracker.record_observation(
                                                        &outcome.text,
                                                        &region,
                                                        full_band,
                                                        outcome.norm_y_range,
                                                        effective_probe,
                                                    ) {
                                                        ws.prev_luma = None;
                                                        ws.probe_luma = None;
                                                    }
                                                }
                                            }
                                            // Immediate dispatch: never hold lines in pending_stable where static
                                            // frames could miss flushing; RecentTextDeduplicator handles extensions/fixes.
                                            let ready_text = normalize_text(&outcome.text);
                                            if !recheck_due
                                                && !is_probe
                                                && ready_text
                                                    .chars()
                                                    .next()
                                                    .is_some_and(|c| c.is_ascii_lowercase())
                                            {
                                                empty_retry_left = 0;
                                                empty_recheck_at =
                                                    Some(Instant::now() + Duration::from_millis(140));
                                            } else {
                                                empty_retry_left = 0;
                                            }
                                            if let Some(delta_text) =
                                                extract_dedup_delta(&dedup, &cfg, &ready_text)
                                            {
                                                let my_seq = emit_guard
                                                    .latest_ocr_seq
                                                    .fetch_add(1, Ordering::SeqCst)
                                                    + 1;
                                                let app_c = app.clone();
                                                let client_c = client.clone();
                                                let translator_c = translator.clone();
                                                let tts_c = tts.clone();
                                                let cfg_c = cfg.clone();
                                                let guard_c = emit_guard.clone();
                                                tauri::async_runtime::spawn(async move {
                                                    translate_and_emit(
                                                        &app_c,
                                                        &client_c,
                                                        &translator_c,
                                                        &tts_c,
                                                        &cfg_c,
                                                        delta_text,
                                                        "OCR",
                                                        t0,
                                                        ocr_ms,
                                                        Some((&guard_c, my_seq)),
                                                    )
                                                    .await;
                                                });
                                            }
                                        }
                                        Ok(_) => {
                                            dedup.lock().note_empty_frame();
                                            // If a subtitle just began fading in or glared on frame 1 and OCR returned empty,
                                            // run up to 2 follow-up confirmation checks (+90ms, +200ms) before settling.
                                            if !is_probe {
                                                if !recheck_due && (diff >= 1.8 || row_diff >= 3.2) {
                                                    empty_retry_left = 2;
                                                    empty_recheck_at = Some(Instant::now() + Duration::from_millis(90));
                                                } else if recheck_due && empty_retry_left > 0 {
                                                    empty_retry_left -= 1;
                                                    empty_recheck_at = Some(Instant::now() + Duration::from_millis(200));
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            let _ = app.emit("pipeline-error", format!("OCR error: {err}"));
                                        }
                                    }
                                }
                            }
                            Ok(Err(err)) => {
                                let _ = app.emit("pipeline-error", format!("Screen capture: {err}"));
                            }
                            Err(err) => {
                                let _ = app.emit("pipeline-error", format!("Capture task error: {err}"));
                            }
                        }
                    }
                }

                tokio::time::sleep(interval).await;
            }
        });
    }

    fn spawn_audio_loop(&self, app: AppHandle) {
        let (chunk_tx, mut chunk_rx) = mpsc::unbounded_channel::<Vec<i16>>();

        let stop_flag = self.stop_flag.clone();
        let cfg_lock = self.cfg.clone();
        let tts_echo = self.tts.clone();
        let app_lvl = app.clone();
        let app_err = app.clone();

        audio::spawn_loopback_capture(
            stop_flag.clone(),
            cfg_lock.clone(),
            chunk_tx,
            move || tts_echo.is_speaking_or_cooldown(),
            move |rms| {
                let _ = app_lvl.emit("audio-level", rms);
            },
            move |err| {
                let _ = app_err.emit("pipeline-error", err);
            },
        );

        let client = self.client.clone();
        let dedup = self.dedup.clone();
        let translator = self.translator.clone();
        let tts = self.tts.clone();

        tauri::async_runtime::spawn(async move {
            while let Some(samples) = chunk_rx.recv().await {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                let t0 = Instant::now();
                let cfg = cfg_lock.read().clone();
                match stt::transcribe(&client, &samples, &cfg).await {
                    Ok(raw_text) if !raw_text.trim().is_empty() => {
                        process_extracted_text(
                            &app,
                            &client,
                            &dedup,
                            &translator,
                            &tts,
                            &cfg,
                            raw_text,
                            "AUDIO",
                            t0,
                        )
                        .await;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        let _ = app.emit("pipeline-error", format!("STT error: {err}"));
                    }
                }
            }
        });
    }
}

fn collect_self_ui_rects(
    app: &AppHandle,
    overlay_capsule_rect: &Arc<Mutex<Option<OcrRegion>>>,
) -> Vec<crate::config::OcrRegion> {
    let mut rects = Vec::new();
    if let Some(w) = app.get_webview_window("main") {
        if w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false) {
            if let (Ok(pos), Ok(size)) = (w.outer_position(), w.outer_size()) {
                rects.push(crate::config::OcrRegion {
                    left: pos.x,
                    top: pos.y,
                    width: size.width,
                    height: size.height,
                });
            }
        }
    }
    if let Some(ov) = app.get_webview_window("overlay") {
        if ov.is_visible().unwrap_or(false) && !ov.is_minimized().unwrap_or(false) {
            if let Some(cap) = overlay_capsule_rect.lock().clone() {
                rects.push(cap);
            }
        }
    }
    rects
}

fn extract_dedup_delta(
    dedup: &Arc<Mutex<RecentTextDeduplicator>>,
    cfg: &AppConfig,
    raw_text: &str,
) -> Option<String> {
    let normalized = normalize_text(raw_text);
    let cleaned = if (cfg.source_lang == "en" || cfg.source_lang == "auto") && normalized.is_ascii() {
        crate::text_filter::fix_ocr_english_glitches(&normalized)
    } else {
        normalized
    };
    let quality = crate::ocr::ocr_readability_score(&cleaned);
    dedup
        .lock()
        .accept_or_extract_delta_with_quality(&cleaned, quality)
}

#[allow(clippy::too_many_arguments)]
async fn translate_and_emit(
    app: &AppHandle,
    client: &Client,
    translator: &Arc<TranslatorEngine>,
    tts: &Arc<TtsEngine>,
    cfg: &AppConfig,
    delta_text: String,
    tag: &str,
    started: Instant,
    ocr_ms: u64,
    guard_ctx: Option<(&Arc<RealtimeEmitGuard>, u64)>,
) {
    if let Some((guard, my_seq)) = guard_ctx {
        if guard.latest_ocr_seq.load(Ordering::Relaxed) != my_seq {
            return;
        }
    }
    let trans_t0 = Instant::now();
    match translator.translate(client, &delta_text, cfg).await {
        Ok(translated) if !translated.trim().is_empty() => {
            if let Some((guard, my_seq)) = guard_ctx {
                let prev = guard.latest_emitted_seq.fetch_max(my_seq, Ordering::SeqCst);
                if prev > my_seq {
                    return;
                }
            }
            let trans_ms = trans_t0.elapsed().as_millis() as u64;
            let event = SubtitleEvent {
                source_tag: tag.to_string(),
                original_text: delta_text.clone(),
                translated_text: translated.clone(),
                latency_ms: started.elapsed().as_millis() as u64,
                ocr_ms,
                trans_ms,
            };
            let _ = app.emit("subtitle", event);

            if cfg.overlay.enabled {
                if let Some(ov) = app.get_webview_window("overlay") {
                    let _ = ov.show();
                }
            }

            let should_speak = if let Some((guard, my_seq)) = guard_ctx {
                if guard.latest_ocr_seq.load(Ordering::Relaxed) != my_seq {
                    false
                } else {
                    let mut last = guard.last_spoken.lock();
                    let is_repeat = last.as_ref().is_some_and(|(prev_src, prev_at)| {
                        prev_at.elapsed() < Duration::from_secs(6)
                            && (text_similarity(&delta_text, prev_src) >= 0.72
                                || word_overlap_similarity(&delta_text, prev_src) >= 0.75)
                    });
                    if is_repeat {
                        false
                    } else {
                        *last = Some((delta_text, Instant::now()));
                        true
                    }
                }
            } else {
                true
            };

            if should_speak {
                // Fire TTS in the background so OCR resumes watching immediately with zero stall
                tts.speak_detached(app.clone(), client.clone(), translated, cfg.clone());
            }
        }
        Ok(_) => {}
        Err(err) => {
            let _ = app.emit("pipeline-error", format!("Translate error: {err}"));
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn process_extracted_text(
    app: &AppHandle,
    client: &Client,
    dedup: &Arc<Mutex<RecentTextDeduplicator>>,
    translator: &Arc<TranslatorEngine>,
    tts: &Arc<TtsEngine>,
    cfg: &AppConfig,
    raw_text: String,
    tag: &str,
    started: Instant,
) {
    let Some(delta_text) = extract_dedup_delta(dedup, cfg, &raw_text) else {
        return;
    };
    translate_and_emit(app, client, translator, tts, cfg, delta_text, tag, started, 0, None).await;
}

use tauri::Manager;

#[cfg(test)]
mod tests {
    use super::*;

    fn full_band_1080p() -> OcrRegion {
        OcrRegion {
            left: 192,
            top: 54,
            width: 1536,
            height: 1015,
        }
    }

    #[test]
    fn tracker_requires_3_distinct_lines_before_locking_and_unlocks_on_shift() {
        let full = full_band_1080p();
        let mut t = AutoSubtitleTracker::new();

        // Repeating the same line 5 times must NOT inflate streak to lock
        for _ in 0..5 {
            assert!(!t.record_observation("Wait for me right here.", &full, &full, Some((0.82, 0.87)), false));
        }
        assert!(t.locked_norm.is_none());

        // Hit 2 still stays unlocked
        assert!(!t.record_observation(
            "Look, we need to move fast now.",
            &full,
            &full,
            Some((0.81, 0.88)),
            false
        ));
        assert!(t.locked_norm.is_none());

        // 3rd distinct line at the same band triggers clean tight lock
        assert!(t.record_observation(
            "Get inside before anyone spots us!",
            &full,
            &full,
            Some((0.82, 0.89)),
            false
        ));
        let (locked_scan, is_locked) = t.current_scan_region(&full);
        assert!(is_locked);
        assert!(locked_scan.height < full.height / 2);
        assert!(locked_scan.top > full.top + 400);

        // Full-band probe detecting dialogue moved to top RPG box unlocks immediately
        assert!(t.record_observation(
            "Welcome traveler, please choose your path.",
            &full,
            &full,
            Some((0.08, 0.16)),
            true
        ));
        assert!(t.locked_norm.is_none());
    }

    #[test]
    fn tracker_locks_with_3_of_5_despite_transient_outlier() {
        let full = full_band_1080p();
        let mut t = AutoSubtitleTracker::new();

        assert!(!t.record_observation("First line here.", &full, &full, Some((0.82, 0.87)), false));
        assert!(!t.record_observation("Second line comes next.", &full, &full, Some((0.83, 0.88)), false));
        // Transient mission banner / sign near top should not wipe bottom progress
        assert!(!t.record_observation("MISSION PASSED RESIDENTS", &full, &full, Some((0.18, 0.24)), false));
        assert!(t.locked_norm.is_none());

        assert!(t.record_observation("Third dialogue line locks it.", &full, &full, Some((0.82, 0.89)), false));
        let (locked_scan, is_locked) = t.current_scan_region(&full);
        assert!(is_locked);
        assert!(locked_scan.top > full.top + 400);
    }
}
