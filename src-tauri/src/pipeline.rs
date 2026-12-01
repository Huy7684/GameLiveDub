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
    recent_game_rms: Arc<Mutex<f32>>,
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
            recent_game_rms: Arc::new(Mutex::new(0.0)),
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
        let recent_rms = self.recent_game_rms.clone();

        tauri::async_runtime::spawn(async move {
            let mut prev_luma: Option<Vec<u8>> = None;

            while !stop_flag.load(Ordering::Relaxed) {
                let cfg = cfg_lock.read().clone();
                let interval = Duration::from_millis(cfg.ocr_interval_ms.clamp(150, 3000));

                if ocr_reset.swap(false, Ordering::Relaxed) {
                    prev_luma = None;
                }

                if cfg.only_when_game_focused && !crate::window_focus::is_target_focused(&cfg.target_process) {
                    tokio::time::sleep(interval).await;
                    continue;
                }

                if cfg.ocr_region.is_valid() {
                    let region = cfg.ocr_region.clone();
                    let cap_res = tokio::task::spawn_blocking(move || ocr::capture_region_rgba(&region)).await;

                    match cap_res {
                        Ok(Ok((w, h, rgba))) => {
                            let luma = ocr::downsample_luma(&rgba, w, h);
                            let changed = match &prev_luma {
                                Some(prev) => ocr::mean_luma_diff(prev, &luma) >= cfg.ocr_diff_threshold,
                                None => true,
                            };

                            if changed {
                                // Wait briefly for fade-in subtitles to reach full opacity before OCR
                                tokio::time::sleep(Duration::from_millis(180)).await;
                                if stop_flag.load(Ordering::Relaxed) {
                                    break;
                                }
                                let settle_region = cfg.ocr_region.clone();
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
                                match ocr::run_ocr(&client, rgba, w, h, &cfg).await {
                                    Ok(raw_text) if !raw_text.trim().is_empty() => {
                                        let game_rms = *recent_rms.lock();
                                        process_extracted_text(
                                            &app,
                                            &client,
                                            &dedup,
                                            &translator,
                                            &tts,
                                            &cfg,
                                            raw_text,
                                            "OCR",
                                            game_rms,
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
        let tts_lvl_gate = self.tts.clone();
        let rms_lvl = self.recent_game_rms.clone();
        let recent_rms = self.recent_game_rms.clone();
        let app_lvl = app.clone();
        let app_err = app.clone();

        audio::spawn_loopback_capture(
            stop_flag.clone(),
            cfg_lock.clone(),
            chunk_tx,
            move || tts_echo.is_speaking_or_cooldown(),
            move |rms| {
                if !tts_lvl_gate.is_speaking_or_cooldown() {
                    let mut guard = rms_lvl.lock();
                    *guard = *guard * 0.70 + rms * 0.30;
                }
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
                        let game_rms = *recent_rms.lock();
                        process_extracted_text(
                            &app,
                            &client,
                            &dedup,
                            &translator,
                            &tts,
                            &cfg,
                            raw_text,
                            "AUDIO",
                            game_rms,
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
    game_rms: f32,
    started: Instant,
) {
    let cleaned = normalize_text(&raw_text);
    if !dedup.lock().should_process(&cleaned) {
        return;
    }

    match translator.translate(client, &cleaned, cfg).await {
        Ok(translated) if !translated.trim().is_empty() => {
            let win_title = crate::window_focus::current_target_title(&cfg.target_process);
            let plan = crate::tts::analyze_scene_prosody(
                &win_title,
                &cleaned,
                &translated,
                game_rms,
                cfg,
            );
            let source_tag = if cfg.dubbing_enabled && cfg.tts_tone_preset != "neutral" {
                format!("{tag} • {}", plan.mood_label)
            } else {
                tag.to_string()
            };
            let event = SubtitleEvent {
                source_tag,
                original_text: cleaned.clone(),
                translated_text: translated.clone(),
                latency_ms: started.elapsed().as_millis() as u64,
            };
            let _ = app.emit("subtitle", event);

            if cfg.overlay.enabled {
                if let Some(ov) = app.get_webview_window("overlay") {
                    let _ = ov.show();
                }
            }

            if let Err(err) = tts
                .speak_with_context(client, &win_title, &cleaned, &translated, game_rms, cfg)
                .await
            {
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
