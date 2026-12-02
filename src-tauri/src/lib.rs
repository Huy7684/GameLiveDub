mod ai_models;
mod audio;
mod config;
mod ocr;
mod ocr_paddle;
mod pipeline;
mod stt;
mod text_filter;
mod translator;
mod tts;
mod window_focus;

use audio::AudioDeviceInfo;
use config::{wipe_persisted_data, AppConfig, OcrRegion};
use pipeline::{PipelineManager, SubtitleEvent};
use serde::Serialize;
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

struct AppState {
    pipeline: Arc<PipelineManager>,
    pending_target_app: parking_lot::Mutex<Option<window_focus::ForegroundApp>>,
}

#[derive(Debug, Clone, Serialize)]
struct AutoDetectResult {
    hwnd: u64,
    exe_name: String,
    title: String,
    rect: OcrRegion,
    detected_live: bool,
    sample_text: String,
}

fn center_overlay_for_monitor(app: &AppHandle, cfg: &mut AppConfig) {
    if let Ok(Some(mon)) = app.primary_monitor() {
        let w = cfg.overlay.width.clamp(380, 2200) as i32;
        let mx = mon.position().x;
        let my = mon.position().y;
        let mw = mon.size().width as i32;
        let mh = mon.size().height as i32;
        cfg.overlay.x = mx + ((mw - w) / 2).max(0);
        cfg.overlay.y = my + (mh - 260 - 44).max(0);
    }
}

#[tauri::command]
fn hide_overlay_window(app: AppHandle, state: State<'_, AppState>) {
    state.pipeline.set_overlay_capsule_rect(None);
    if let Some(ov) = app.get_webview_window("overlay") {
        let _ = ov.hide();
    }
}

#[tauri::command]
fn set_overlay_capsule_rect(state: State<'_, AppState>, rect: Option<OcrRegion>) {
    state.pipeline.set_overlay_capsule_rect(rect);
}

fn sync_overlay_window(app: &AppHandle, cfg: &AppConfig, apply_position: bool) {
    if let Some(ov) = app.get_webview_window("overlay") {
        let _ = ov.set_content_protected(false);
        let _ = ov.set_ignore_cursor_events(cfg.overlay.locked);
        if apply_position {
            let _ = ov.set_position(PhysicalPosition::new(cfg.overlay.x, cfg.overlay.y));
        }
        let _ = ov.set_size(PhysicalSize::new(cfg.overlay.width.clamp(380, 2200), 260));
        if cfg.overlay.enabled && !cfg.overlay.locked {
            let _ = ov.show();
        } else if !cfg.overlay.enabled {
            let _ = ov.hide();
        }
        let _ = app.emit("overlay-config", &cfg.overlay);
    }
}

#[tauri::command]
fn get_config(state: State<'_, AppState>) -> AppConfig {
    state.pipeline.cfg.read().clone()
}

#[tauri::command]
fn save_config(app: AppHandle, state: State<'_, AppState>, mut cfg: AppConfig) -> Result<(), String> {
    {
        let existing = state.pipeline.cfg.read();
        if cfg.game_profiles.is_empty() {
            cfg.game_profiles = existing.game_profiles.clone();
        }
        // Preserve live dragged overlay coordinates and lock state instead of letting stale UI state snap it back
        cfg.overlay.x = existing.overlay.x;
        cfg.overlay.y = existing.overlay.y;
        cfg.overlay.locked = existing.overlay.locked;
    }
    cfg.save_active_profile();
    *state.pipeline.cfg.write() = cfg.clone();
    sync_overlay_window(&app, &cfg, false);
    Ok(())
}

#[tauri::command]
fn list_audio_devices() -> Vec<AudioDeviceInfo> {
    audio::list_output_devices()
}

#[tauri::command]
fn get_status(state: State<'_, AppState>) -> (bool, bool, bool) {
    let running = state.pipeline.is_running();
    let muted = state.pipeline.tts.is_muted();
    let locked = state.pipeline.cfg.read().overlay.locked;
    (running, muted, locked)
}

#[tauri::command]
fn toggle_running(app: AppHandle, state: State<'_, AppState>) -> bool {
    do_toggle_running(&app, &state.pipeline)
}

fn do_toggle_running(app: &AppHandle, pipeline: &PipelineManager) -> bool {
    if pipeline.is_running() {
        pipeline.stop(app)
    } else {
        pipeline.start(app.clone())
    }
}

#[tauri::command]
fn toggle_mute(app: AppHandle, state: State<'_, AppState>) -> bool {
    do_toggle_mute(&app, &state.pipeline)
}

fn do_toggle_mute(app: &AppHandle, pipeline: &PipelineManager) -> bool {
    let next = !pipeline.tts.is_muted();
    pipeline.tts.set_muted(next);
    let _ = app.emit("mute-status", next);
    next
}

#[tauri::command]
fn toggle_overlay_lock(app: AppHandle, state: State<'_, AppState>) -> bool {
    do_toggle_overlay_lock(&app, &state.pipeline)
}

fn do_toggle_overlay_lock(app: &AppHandle, pipeline: &PipelineManager) -> bool {
    let mut cfg = pipeline.cfg.write().clone();
    cfg.overlay.locked = !cfg.overlay.locked;
    *pipeline.cfg.write() = cfg.clone();
    sync_overlay_window(app, &cfg, false);
    if cfg.overlay.locked {
        if let Some(ov) = app.get_webview_window("overlay") {
            let _ = ov.hide();
        }
    }
    let _ = app.emit("overlay-lock-status", cfg.overlay.locked);
    cfg.overlay.locked
}

#[tauri::command]
fn open_region_selector(app: AppHandle) {
    do_open_region_selector(&app);
}

fn do_open_region_selector(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        let preferred = state.pipeline.cfg.read().target_process.clone();
        let hwnd = state.pipeline.get_target_hwnd();
        *state.pending_target_app.lock() = window_focus::find_target_window(hwnd, &preferred);
    }
    if let Some(sel) = app.get_webview_window("selector") {
        let _ = sel.show();
        let _ = sel.set_focus();
    }
}

#[tauri::command]
fn set_ocr_region(app: AppHandle, state: State<'_, AppState>, region: OcrRegion) -> Result<(), String> {
    if let Some(sel) = app.get_webview_window("selector") {
        let _ = sel.hide();
    }
    let mut cfg = state.pipeline.cfg.write().clone();
    cfg.ocr_region = region.clone();
    cfg.auto_subtitle_mode = false;
    let bound_target = if cfg.target_process.trim().is_empty() {
        state.pending_target_app.lock().take()
    } else {
        let _ = state.pending_target_app.lock().take();
        None
    };
    if let Some(ref fg) = bound_target {
        cfg.save_active_profile();
        cfg.target_process = fg.exe_name.clone();
        state.pipeline.set_target_hwnd(fg.hwnd);
    }
    cfg.save_active_profile();
    *state.pipeline.cfg.write() = cfg;
    state.pipeline.reset_ocr_diff();
    let _ = app.emit("region-updated", region);
    if let Some(fg) = bound_target {
        let _ = app.emit("target-process-updated", fg.exe_name);
    }

    // Auto-start translation immediately after selecting OCR region so user doesn't have to press F8 again
    if !state.pipeline.is_running() {
        state.pipeline.start(app);
    }
    Ok(())
}

#[tauri::command]
fn list_game_windows() -> Vec<window_focus::ForegroundApp> {
    window_focus::list_open_windows()
}

async fn apply_auto_detect_for_target(
    app: &AppHandle,
    state: &State<'_, AppState>,
    target_hwnd: u64,
    preferred_exe: &str,
    auto_start: bool,
) -> Result<AutoDetectResult, String> {
    let mut cfg = state.pipeline.cfg.write().clone();
    let target = window_focus::find_target_window(target_hwnd, preferred_exe).ok_or_else(|| {
        "Không tìm thấy cửa sổ đang mở. Hãy mở game hoặc trình duyệt rồi thử lại.".to_string()
    })?;

    if !target.exe_name.is_empty() && !target.exe_name.eq_ignore_ascii_case(&cfg.target_process) {
        cfg.save_active_profile();
        cfg.apply_profile_for_process(&target.exe_name);
    }

    let lower_band = window_focus::default_dialogue_band(&target.rect);
    let full_band = window_focus::subtitle_scan_band(&target.rect);
    let lang = cfg.source_lang.clone();
    let use_paddle =
        cfg.ocr_engine != "windows_ocr" && crate::ocr_paddle::is_available_for_lang(&lang);
    let exclude_ui = state.pipeline.self_ui_rects(app);

    let lower_probe = lower_band.clone();
    let full_probe = full_band.clone();
    let (sample_text, detected_rect) = tokio::task::spawn_blocking(move || -> (String, OcrRegion) {
        let recognize_band = |band: &OcrRegion, try_outline: bool| -> Option<(String, OcrRegion)> {
            let (w, h, mut rgba) = ocr::capture_region_rgba(band).ok()?;
            ocr::mask_excluded_rects(&mut rgba, w, h, band, &exclude_ui);
            let lines = if use_paddle {
                match crate::ocr_paddle::recognize_lines(&rgba, w, h, &lang) {
                    Ok(l) => l,
                    Err(_) => ocr::windows_ocr_lines(rgba.clone(), w, h, lang.clone())
                        .unwrap_or_default(),
                }
            } else {
                ocr::windows_ocr_lines(rgba.clone(), w, h, lang.clone()).unwrap_or_default()
            };
            let kept = ocr::select_subtitle_lines_multi(&lines, band, true, &exclude_ui);
            let text: String = kept
                .iter()
                .map(|l| l.text.trim())
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");

            if try_outline
                && (text.is_empty() || text.chars().next().is_some_and(|c| c.is_ascii_lowercase()))
            {
                let outlined = ocr::extract_outlined_subtitle_rgba(&rgba, w, h);
                let out_lines = if use_paddle {
                    crate::ocr_paddle::recognize_lines(&outlined, w, h, &lang).unwrap_or_default()
                } else {
                    ocr::windows_ocr_lines(outlined, w, h, lang.clone()).unwrap_or_default()
                };
                let out_kept = ocr::select_subtitle_lines_multi(&out_lines, band, true, &exclude_ui);
                let out_text: String = out_kept
                    .iter()
                    .map(|l| l.text.trim())
                    .collect::<Vec<_>>()
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !out_text.is_empty()
                    && (text.is_empty()
                        || ocr::ocr_readability_score(&out_text)
                            > ocr::ocr_readability_score(&text))
                {
                    let fitted = ocr::fit_region_around_kept_lines(band, &out_kept);
                    return Some((out_text, fitted));
                }
            }

            if !text.is_empty() {
                let fitted = ocr::fit_region_around_kept_lines(band, &kept);
                return Some((text, fitted));
            }
            None
        };

        if let Some(found) = recognize_band(&lower_probe, true) {
            return found;
        }
        if let Some(found) = recognize_band(&full_probe, false) {
            return found;
        }
        (String::new(), lower_probe)
    })
    .await
    .unwrap_or_else(|_| (String::new(), lower_band));

    let detected_live = !sample_text.trim().is_empty();
    cfg.ocr_region = detected_rect.clone();
    cfg.auto_subtitle_mode = true;
    cfg.smart_subtitle_filter = true;
    cfg.target_process = target.exe_name.clone();
    cfg.save_active_profile();
    state.pipeline.set_target_hwnd(target.hwnd);
    *state.pipeline.cfg.write() = cfg;
    state.pipeline.reset_ocr_diff();

    let _ = app.emit("region-updated", &detected_rect);
    let _ = app.emit("target-process-updated", &target.exe_name);

    if auto_start && !state.pipeline.is_running() {
        state.pipeline.start(app.clone());
    }

    Ok(AutoDetectResult {
        hwnd: target.hwnd,
        exe_name: target.exe_name,
        title: target.title,
        rect: detected_rect,
        detected_live,
        sample_text,
    })
}

#[tauri::command]
async fn auto_detect_subtitle_region(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AutoDetectResult, String> {
    let preferred = state.pipeline.cfg.read().target_process.clone();
    let hwnd = state.pipeline.get_target_hwnd();
    apply_auto_detect_for_target(&app, &state, hwnd, &preferred, true).await
}

#[tauri::command]
async fn select_target_app(
    app: AppHandle,
    state: State<'_, AppState>,
    hwnd: u64,
    exe_name: String,
) -> Result<Option<AutoDetectResult>, String> {
    let trimmed = exe_name.trim().to_string();
    if hwnd == 0 && trimmed.is_empty() {
        let mut cfg = state.pipeline.cfg.write().clone();
        cfg.save_active_profile();
        cfg.target_process.clear();
        state.pipeline.set_target_hwnd(0);
        *state.pipeline.cfg.write() = cfg;
        state.pipeline.reset_ocr_diff();
        let _ = app.emit("target-process-updated", "");
        let _ = app.emit("focus-paused", false);
        return Ok(None);
    }

    state.pipeline.set_target_hwnd(hwnd);
    let auto_mode = {
        let mut cfg = state.pipeline.cfg.write().clone();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(&cfg.target_process) {
            cfg.save_active_profile();
            cfg.apply_profile_for_process(&trimmed);
            cfg.target_process = trimmed.clone();
            *state.pipeline.cfg.write() = cfg.clone();
        }
        cfg.auto_subtitle_mode
    };
    if auto_mode {
        match apply_auto_detect_for_target(&app, &state, hwnd, &trimmed, false).await {
            Ok(res) => Ok(Some(res)),
            Err(_) => {
                // Selected window is minimized right now: remember target cleanly without failing
                let mut cfg = state.pipeline.cfg.write().clone();
                cfg.target_process = trimmed.clone();
                *state.pipeline.cfg.write() = cfg;
                state.pipeline.reset_ocr_diff();
                let _ = app.emit("target-process-updated", &trimmed);
                Ok(None)
            }
        }
    } else {
        let mut cfg = state.pipeline.cfg.write().clone();
        cfg.target_process = trimmed.clone();
        cfg.save_active_profile();
        let region_copy = cfg.ocr_region.clone();
        *state.pipeline.cfg.write() = cfg;
        state.pipeline.reset_ocr_diff();
        let _ = app.emit("region-updated", region_copy);
        let _ = app.emit("target-process-updated", &trimmed);
        Ok(None)
    }
}

#[tauri::command]
fn reset_overlay_position(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let mut cfg = state.pipeline.cfg.write().clone();
    let (x, y) = if let Some(mon) = app
        .get_webview_window("main")
        .and_then(|w| w.current_monitor().ok().flatten())
    {
        let size = mon.size();
        let pos = mon.position();
        let ov_w = cfg.overlay.width.clamp(380, 2200) as i32;
        (
            pos.x + (size.width as i32 - ov_w) / 2,
            pos.y + size.height as i32 - 220,
        )
    } else {
        (260, 760)
    };
    cfg.overlay.x = x;
    cfg.overlay.y = y;
    *state.pipeline.cfg.write() = cfg.clone();
    sync_overlay_window(&app, &cfg, true);
    Ok(())
}

#[tauri::command]
fn reset_subtitle_tracker(state: State<'_, AppState>) {
    state.pipeline.reset_ocr_diff();
}

#[tauri::command]
fn reset_all_settings(app: AppHandle, state: State<'_, AppState>) -> AppConfig {
    let was_running = state.pipeline.is_running();
    if was_running {
        state.pipeline.stop(&app);
    }
    wipe_persisted_data();
    state.pipeline.set_target_hwnd(0);
    state.pipeline.reset_ocr_diff();
    let mut fresh = AppConfig::default();
    center_overlay_for_monitor(&app, &mut fresh);
    *state.pipeline.cfg.write() = fresh.clone();
    sync_overlay_window(&app, &fresh, true);
    let _ = app.emit("target-process-updated", "");
    let _ = app.emit("focus-paused", false);
    fresh
}

#[tauri::command]
fn cancel_region_selector(app: AppHandle) {
    if let Some(sel) = app.get_webview_window("selector") {
        let _ = sel.hide();
    }
}

#[tauri::command]
fn overlay_moved(app: AppHandle, state: State<'_, AppState>, x: i32, y: i32) {
    if let Some(ov) = app.get_webview_window("overlay") {
        let _ = ov.set_position(PhysicalPosition::new(x, y));
    }
    let mut cfg = state.pipeline.cfg.write();
    cfg.overlay.x = x;
    cfg.overlay.y = y;
}

#[tauri::command]
async fn preview_overlay(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let cfg = state.pipeline.cfg.read().clone();
    if let Some(ov) = app.get_webview_window("overlay") {
        let _ = ov.set_content_protected(false);
        let _ = ov.show();
    }
    let event = SubtitleEvent {
        source_tag: "PREVIEW".into(),
        original_text: "Press E to awaken the ancient guardian.".into(),
        translated_text: if cfg.target_lang == "en" {
            "GameLiveDub overlay is active!".into()
        } else {
            "Nhấn E để đánh thức vị thần hộ mệnh cổ đại.".into()
        },
        latency_ms: 0,
        ocr_ms: 0,
        trans_ms: 0,
    };
    let _ = app.emit("subtitle", event);
    Ok(())
}

#[tauri::command]
async fn check_latest_release(state: State<'_, AppState>) -> Result<Option<String>, String> {
    let current = env!("CARGO_PKG_VERSION");
    let resp = state
        .pipeline
        .client
        .get("https://api.github.com/repos/Huy7684/GameLiveDub/releases/latest")
        .header("User-Agent", "GameLiveDub-App")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let val: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let tag = val["tag_name"].as_str().unwrap_or("").trim();
    let latest = tag.trim_start_matches('v');
    if !latest.is_empty() && parse_semver(latest) > parse_semver(current) {
        Ok(Some(tag.to_string()))
    } else {
        Ok(None)
    }
}

fn parse_semver(s: &str) -> (u32, u32, u32) {
    let mut parts = s.trim_start_matches('v').split('.');
    let a = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let b = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let c = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    (a, b, c)
}

#[tauri::command]
fn open_releases_page() {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        unsafe {
            let _ = ShellExecuteW(
                None,
                None,
                w!("https://github.com/Huy7684/GameLiveDub/releases"),
                None,
                None,
                SW_SHOWNORMAL,
            );
        }
    }
}

#[tauri::command]
async fn test_voice_and_overlay(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let cfg = state.pipeline.cfg.read().clone();
    if cfg.overlay.enabled {
        if let Some(ov) = app.get_webview_window("overlay") {
            let _ = ov.set_content_protected(false);
            let _ = ov.show();
        }
    }
    let sample = if cfg.target_lang == "en" {
        "Hello! GameLiveDub is ready for live game translation and dubbing."
    } else {
        "Xin chào! GameLiveDub đã sẵn sàng dịch và lồng tiếng trực tiếp cho game của bạn."
    };
    let event = SubtitleEvent {
        source_tag: "TEST".into(),
        original_text: "GameLiveDub voice & overlay check.".into(),
        translated_text: sample.into(),
        latency_ms: 0,
        ocr_ms: 0,
        trans_ms: 0,
    };
    let _ = app.emit("subtitle", event);
    state.pipeline.tts.speak(&state.pipeline.client, sample, &cfg).await
}

fn register_shortcut(app: &AppHandle, key_str: &str, action: impl Fn(&AppHandle) + Send + Sync + 'static) {
    if let Ok(shortcut) = key_str.parse::<Shortcut>() {
        let _ = app.global_shortcut().on_shortcut(shortcut, move |app, _sc, ev| {
            if ev.state() == ShortcutState::Pressed {
                action(app);
            }
        });
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Ephemeral fresh-start mode: always wipe any previous persisted config/data on startup
    wipe_persisted_data();
    let loaded_cfg = AppConfig::default();
    let pipeline = Arc::new(PipelineManager::new(loaded_cfg.clone()));

    tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(AppState {
            pipeline: pipeline.clone(),
            pending_target_app: parking_lot::Mutex::new(None),
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            let mut init_cfg = loaded_cfg.clone();
            center_overlay_for_monitor(&handle, &mut init_cfg);
            *pipeline.cfg.write() = init_cfg.clone();
            sync_overlay_window(&handle, &init_cfg, true);

            // System Tray
            let show_item = MenuItem::with_id(app, "show", "Mở GameLiveDub", true, None::<&str>)?;
            let toggle_item = MenuItem::with_id(app, "toggle", "Bật / Tắt Dịch (F8)", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Thoát hoàn toàn", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &toggle_item, &quit_item])?;

            if let Ok(icon) = tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png")) {
                let p_menu = pipeline.clone();
                let _tray = TrayIconBuilder::new()
                    .icon(icon)
                    .tooltip("GameLiveDub — Live Game Translator & Dubbing")
                    .menu(&menu)
                    .on_menu_event(move |app, event| match event.id.as_ref() {
                        "show" => {
                            if let Some(w) = app.get_webview_window("main") {
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        }
                        "toggle" => {
                            do_toggle_running(app, &p_menu);
                        }
                        "quit" => {
                            p_menu.stop(app);
                            wipe_persisted_data();
                            app.exit(0);
                        }
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            if let Some(w) = tray.app_handle().get_webview_window("main") {
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        }
                    })
                    .build(app)?;
            }

            // Global Hotkeys (F8..F11)
            let p8 = pipeline.clone();
            register_shortcut(&handle, "F8", move |a| {
                do_toggle_running(a, &p8);
            });
            let p9 = pipeline.clone();
            register_shortcut(&handle, "F9", move |a| {
                do_toggle_mute(a, &p9);
            });
            register_shortcut(&handle, "F10", move |a| {
                do_open_region_selector(a);
            });
            let p11 = pipeline.clone();
            register_shortcut(&handle, "F11", move |a| {
                do_toggle_overlay_lock(a, &p11);
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "overlay" {
                if let tauri::WindowEvent::Moved(pos) = event {
                    let state = window.state::<AppState>();
                    let mut cfg = state.pipeline.cfg.write();
                    cfg.overlay.x = pos.x;
                    cfg.overlay.y = pos.y;
                }
            }
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let app_handle = window.app_handle().clone();
                    let state = window.state::<AppState>();
                    state.pipeline.stop(&app_handle);
                    wipe_persisted_data();
                    app_handle.exit(0);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_config,
            save_config,
            list_audio_devices,
            get_status,
            toggle_running,
            toggle_mute,
            toggle_overlay_lock,
            open_region_selector,
            set_ocr_region,
            cancel_region_selector,
            list_game_windows,
            select_target_app,
            auto_detect_subtitle_region,
            overlay_moved,
            reset_overlay_position,
            reset_subtitle_tracker,
            reset_all_settings,
            preview_overlay,
            hide_overlay_window,
            set_overlay_capsule_rect,
            test_voice_and_overlay,
            check_latest_release,
            open_releases_page,
        ])
        .run(tauri::generate_context!())
        .expect("error while running AutoDich");
}
