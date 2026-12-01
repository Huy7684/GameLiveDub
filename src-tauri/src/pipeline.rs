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
use std::sync::atomic::{AtomicBool, Ordering};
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
            dedup: Arc::new(Mutex::new(RecentTextDeduplicator::new(0.85, 12.0, 14))),
        }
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
        let cfg_lock = self.cfg.clone();
        let client = self.client.clone();
        let dedup = self.dedup.clone();
        let translator = self.translator.clone();
        let tts = self.tts.clone();

        tauri::async_runtime::spawn(async move {
            let mut prev_luma: Option<Vec<u8>> = None;
            let mut auto_refined = false;
            let mut was_focus_paused = false;

            while !stop_flag.load(Ordering::Relaxed) {
                let mut cfg = cfg_lock.read().clone();
                let interval = Duration::from_millis(cfg.ocr_interval_ms.clamp(150, 3000));

                if ocr_reset.swap(false, Ordering::Relaxed) {
                    prev_luma = None;
                    auto_refined = false;
                }

                let target_locked = !cfg.target_process.trim().is_empty();
                if cfg.only_when_game_focused
                    && target_locked
                    && !crate::window_focus::is_target_focused(&cfg.target_process)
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

                // In Auto Subtitle Mode, always keep a valid broad subtitle scan band even without manual selection
                let active_region = if cfg.ocr_region.is_valid() {
                    Some(cfg.ocr_region.clone())
                } else if cfg.auto_subtitle_mode {
                    crate::window_focus::detect_target_window(&cfg.target_process).map(|win| {
                        let band = crate::window_focus::broad_subtitle_scan_band(&win.rect);
                        if cfg.target_process.trim().is_empty() {
                            let mut wcfg = cfg_lock.write();
                            wcfg.target_process = win.exe_name.clone();
                            wcfg.ocr_region = band.clone();
                            let _ = wcfg.save_to(&crate::config::config_file_path());
                            cfg = wcfg.clone();
                            let _ = app.emit("target-process-updated", &win.exe_name);
                        } else {
                            let mut wcfg = cfg_lock.write();
                            wcfg.ocr_region = band.clone();
                            let _ = wcfg.save_to(&crate::config::config_file_path());
                            cfg = wcfg.clone();
                        }
                        let _ = app.emit("region-updated", &band);
                        band
                    })
                } else {
                    None
                };

                if let Some(region) = active_region {
                    let cap_region = region.clone();
                    let cap_res = tokio::task::spawn_blocking(move || ocr::capture_region_rgba(&cap_region)).await;

                    match cap_res {
                        Ok(Ok((w, h, rgba))) => {
                            let luma = ocr::downsample_luma(&rgba, w, h);
                            let changed = match &prev_luma {
                                Some(prev) => ocr::mean_luma_diff(prev, &luma) >= cfg.ocr_diff_threshold,
                                None => true,
                            };

                            if changed {
                                // Brief settle delay so fade-in subtitles finish appearing before OCR
                                tokio::time::sleep(Duration::from_millis(160)).await;
                                if stop_flag.load(Ordering::Relaxed) {
                                    break;
                                }
                                let settle_region = region.clone();
                                let (w, h, rgba, luma) = match tokio::task::spawn_blocking(move || {
                                    ocr::capture_region_rgba(&settle_region)
                                })
                                .await
                                {
                                    Ok(Ok((sw, sh, srgba))) => {
                                        let sluma = ocr::downsample_luma(&srgba, sw, sh);
                                        (sw, sh, srgba, sluma)
                                    }
                                    _ => (w, h, rgba, luma),
                                };
                                prev_luma = Some(luma);
                                let t0 = Instant::now();

                                // Compute visible main window bounds so OCR ignores GameLiveDub's own UI text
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

                                // If auto_subtitle_mode hasn't tightened onto the actual subtitle Y-band yet,
                                // recognize lines with bounding rects and auto-calibrate cleanly in one pass.
                                let ocr_res = if cfg.auto_subtitle_mode
                                    && !auto_refined
                                    && cfg.ocr_engine == "windows_ocr"
                                {
                                    let lang = cfg.source_lang.clone();
                                    let spatial = cfg.smart_subtitle_filter;
                                    let reg_clone = region.clone();
                                    let ex_clone = exclude_self.clone();
                                    match tokio::task::spawn_blocking(move || {
                                        ocr::windows_ocr_lines(rgba, w, h, lang)
                                    })
                                    .await
                                    {
                                        Ok(Ok(lines)) => {
                                            let kept = ocr::select_subtitle_lines(
                                                &lines,
                                                &reg_clone,
                                                spatial,
                                                ex_clone.as_ref(),
                                            );
                                            let text = kept
                                                .iter()
                                                .map(|l| l.text.trim())
                                                .collect::<Vec<_>>()
                                                .join(" ")
                                                .split_whitespace()
                                                .collect::<Vec<_>>()
                                                .join(" ");
                                            if !text.is_empty() {
                                                if let Some((fitted, _)) =
                                                    ocr::auto_fit_subtitle_region(
                                                        &reg_clone,
                                                        &lines,
                                                        ex_clone.as_ref(),
                                                    )
                                                {
                                                    auto_refined = true;
                                                    let mut wcfg = cfg_lock.write();
                                                    wcfg.ocr_region = fitted.clone();
                                                    let _ = wcfg.save_to(&crate::config::config_file_path());
                                                    prev_luma = None;
                                                    let _ = app.emit("region-updated", &fitted);
                                                }
                                            }
                                            Ok(text)
                                        }
                                        Ok(Err(e)) => Err(e),
                                        Err(e) => Err(format!("OCR join error: {e}")),
                                    }
                                } else {
                                    ocr::run_ocr(&client, rgba, w, h, &cfg, region.clone(), exclude_self).await
                                };

                                match ocr_res {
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
    let cleaned = normalize_text(&raw_text);
    if !dedup.lock().should_process(&cleaned) {
        return;
    }

    match translator.translate(client, &cleaned, cfg).await {
        Ok(translated) if !translated.trim().is_empty() => {
            let event = SubtitleEvent {
                source_tag: tag.to_string(),
                original_text: cleaned,
                translated_text: translated.clone(),
                latency_ms: started.elapsed().as_millis() as u64,
            };
            let _ = app.emit("subtitle", event);

            if cfg.overlay.enabled {
                if let Some(ov) = app.get_webview_window("overlay") {
                    let _ = ov.show();
                }
            }

            if let Err(err) = tts.speak(client, &translated, cfg).await {
                let _ = app.emit("pipeline-error", format!("TTS error: {err}"));
            }
        }
        Ok(_) => {}
        Err(err) => {
            let _ = app.emit("pipeline-error", format!("Translate error: {err}"));
        }
    }
}

use tauri::Manager;
