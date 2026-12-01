use crate::audio;
use crate::config::AppConfig;
use crate::ocr;
use crate::stt;
use crate::text_filter::{normalize_text, RecentTextDeduplicator};
use crate::translator::TranslatorEngine;
use crate::tts::TtsEngine;
use parking_lot::{Mutex, RwLock};
use reqwest::Client;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Serialize)]
pub struct SubtitleEvent {
    pub source_tag: String,
    pub original_text: String,
    pub translated_text: String,
    pub latency_ms: u64,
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
}

impl PipelineManager {
    pub fn new(cfg: AppConfig) -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(15))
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
            dedup: Arc::new(Mutex::new(RecentTextDeduplicator::new(0.85, 12.0, 14))),
        }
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

        if mode == "screen_ocr" || mode == "both" {
            self.spawn_ocr_loop(app.clone());
        }
        if mode == "audio_loopback" || mode == "both" {
            self.spawn_audio_loop(app.clone());
        }

        let _ = app.emit("pipeline-status", true);
        true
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

        tauri::async_runtime::spawn(async move {
            let mut prev_luma: Option<Vec<u8>> = None;
            let mut was_focus_paused = false;

            while !stop_flag.load(Ordering::Relaxed) {
                let cfg = cfg_lock.read().clone();
                let interval = Duration::from_millis(cfg.ocr_interval_ms.clamp(100, 3000));
                let cur_hwnd = target_hwnd_arc.load(Ordering::Relaxed);

                if ocr_reset.swap(false, Ordering::Relaxed) {
                    prev_luma = None;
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

                // In Auto Subtitle Mode, dynamically scan the clean lower-center band of the target window
                // (never locking irreversibly onto one narrow Y position so both cutscene and HUD subs work!)
                let active_region = if cfg.auto_subtitle_mode {
                    if let Some(win) =
                        crate::window_focus::find_target_window(cur_hwnd, &cfg.target_process)
                    {
                        Some(crate::window_focus::subtitle_scan_band(&win.rect))
                    } else if cfg.ocr_region.is_valid() {
                        Some(cfg.ocr_region.clone())
                    } else {
                        None
                    }
                } else if cfg.ocr_region.is_valid() {
                    Some(cfg.ocr_region.clone())
                } else {
                    None
                };

                if let Some(region) = active_region {
                    let cap_region = region.clone();
                    let cap_res = tokio::task::spawn_blocking(move || ocr::capture_region_rgba(&cap_region)).await;

                    match cap_res {
                        Ok(Ok((w, h, rgba))) => {
                            let luma = ocr::downsample_luma(&rgba, w, h);
                            let (diff, row_diff) = match &prev_luma {
                                Some(prev) => (
                                    ocr::mean_luma_diff(prev, &luma),
                                    ocr::peak_row_luma_diff(prev, &luma),
                                ),
                                None => (255.0, 255.0),
                            };

                            if diff >= cfg.ocr_diff_threshold || row_diff >= 6.5 {
                                // Wait ~140ms when subtle diff suggests a fade-in so text becomes opaque;
                                // crisp dialogue switches (diff >= 7.5) run with 0ms settle lag.
                                let (w, h, rgba, luma) = if diff < 7.5 && row_diff < 18.0 {
                                    tokio::time::sleep(Duration::from_millis(140)).await;
                                    if stop_flag.load(Ordering::Relaxed) {
                                        break;
                                    }
                                    let settle_region = region.clone();
                                    match tokio::task::spawn_blocking(move || {
                                        ocr::capture_region_rgba(&settle_region)
                                    })
                                    .await
                                    {
                                        Ok(Ok((sw, sh, srgba))) => {
                                            let sluma = ocr::downsample_luma(&srgba, sw, sh);
                                            (sw, sh, srgba, sluma)
                                        }
                                        _ => (w, h, rgba, luma),
                                    }
                                } else {
                                    (w, h, rgba, luma)
                                };
                                prev_luma = Some(luma);
                                let t0 = Instant::now();

                                // Exclude GameLiveDub's own visible main window so it never OCRs its own UI
                                let exclude_self = app.get_webview_window("main").and_then(|w| {
                                    if !w.is_visible().unwrap_or(false) || w.is_minimized().unwrap_or(false) {
                                        return None;
                                    }
                                    let pos = w.outer_position().ok()?;
                                    let size = w.outer_size().ok()?;
                                    Some(crate::config::OcrRegion {
                                        left: pos.x,
                                        top: pos.y,
                                        width: size.width,
                                        height: size.height,
                                    })
                                });

                                match ocr::run_ocr(&client, rgba, w, h, &cfg, region, exclude_self).await {
                                    Ok(raw_text) if !raw_text.trim().is_empty() => {
                                        process_extracted_text(
                                            &app,
                                            &client,
                                            &dedup,
                                            &translator,
                                            &tts,
                                            &cfg,
                                            raw_text,
                                            "OCR",
                                            t0,
                                        )
                                        .await;
                                    }
                                    Ok(_) => {}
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
    let normalized = normalize_text(&raw_text);
    let cleaned = if (cfg.source_lang == "en" || cfg.source_lang == "auto") && normalized.is_ascii() {
        crate::text_filter::fix_ocr_english_glitches(&normalized)
    } else {
        normalized
    };
    let Some(delta_text) = dedup.lock().accept_or_extract_delta(&cleaned) else {
        return;
    };

    match translator.translate(client, &delta_text, cfg).await {
        Ok(translated) if !translated.trim().is_empty() => {
            let event = SubtitleEvent {
                source_tag: tag.to_string(),
                original_text: delta_text,
                translated_text: translated.clone(),
                latency_ms: started.elapsed().as_millis() as u64,
            };
            let _ = app.emit("subtitle", event);

            if cfg.overlay.enabled {
                if let Some(ov) = app.get_webview_window("overlay") {
                    let _ = ov.show();
                }
            }

            // Fire TTS in the background so OCR resumes watching immediately with zero stall
            tts.speak_detached(app.clone(), client.clone(), translated, cfg.clone());
        }
        Ok(_) => {}
        Err(err) => {
            let _ = app.emit("pipeline-error", format!("Translate error: {err}"));
        }
    }
}

use tauri::Manager;
