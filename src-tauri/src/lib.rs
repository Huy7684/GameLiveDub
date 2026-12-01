mod audio;
mod config;
mod ocr;
mod pipeline;
mod stt;
mod text_filter;
mod translator;
mod tts;
mod window_focus;

use audio::AudioDeviceInfo;
use config::{config_file_path, AppConfig, OcrRegion};
use pipeline::{PipelineManager, SubtitleEvent};
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

struct AppState {
    pipeline: Arc<PipelineManager>,
    pending_target_app: parking_lot::Mutex<Option<window_focus::ForegroundApp>>,
}

fn detect_likely_game_window() -> Option<window_focus::ForegroundApp> {
    if let Some(fg) = window_focus::get_foreground_app() {
        if !fg.exe_name.eq_ignore_ascii_case("gamelivedub.exe") {
            return Some(fg);
        }
    }
    window_focus::list_open_windows().into_iter().next()
}

fn sync_overlay_window(app: &AppHandle, cfg: &AppConfig) {
    if let Some(ov) = app.get_webview_window("overlay") {
        let _ = ov.set_content_protected(true);
        let _ = ov.set_ignore_cursor_events(cfg.overlay.locked);
        let _ = ov.set_position(PhysicalPosition::new(cfg.overlay.x, cfg.overlay.y));
        let _ = ov.set_size(PhysicalSize::new(cfg.overlay.width.clamp(380, 2200), 165));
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
fn save_config(app: AppHandle, state: State<'_, AppState>, cfg: AppConfig) -> Result<(), String> {
    cfg.save_to(&config_file_path())?;
    *state.pipeline.cfg.write() = cfg.clone();
    sync_overlay_window(&app, &cfg);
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
    let _ = cfg.save_to(&config_file_path());
    *pipeline.cfg.write() = cfg.clone();
    sync_overlay_window(app, &cfg);
    let _ = app.emit("overlay-lock-status", cfg.overlay.locked);
    cfg.overlay.locked
}

#[tauri::command]
fn open_region_selector(app: AppHandle) {
    do_open_region_selector(&app);
}

fn do_open_region_selector(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        *state.pending_target_app.lock() = detect_likely_game_window();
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
    let bound_target = if cfg.target_process.trim().is_empty() {
        state
            .pending_target_app
            .lock()
            .take()
            .map(|fg| fg.exe_name)
    } else {
        let _ = state.pending_target_app.lock().take();
        None
    };
    if let Some(ref exe) = bound_target {
        cfg.target_process = exe.clone();
    }
    cfg.save_to(&config_file_path())?;
    *state.pipeline.cfg.write() = cfg;
    state.pipeline.reset_ocr_diff();
    let _ = app.emit("region-updated", region);
    if let Some(exe) = bound_target {
        let _ = app.emit("target-process-updated", exe);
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

#[tauri::command]
fn auto_detect_subtitle_region(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<window_focus::ForegroundApp, String> {
    let mut cfg = state.pipeline.cfg.write().clone();
    let open = window_focus::list_open_windows();
    let target = if !cfg.target_process.trim().is_empty() {
        open.iter()
            .find(|w| w.exe_name.eq_ignore_ascii_case(cfg.target_process.trim()))
            .cloned()
            .or_else(detect_likely_game_window)
    } else {
        detect_likely_game_window()
    }
    .ok_or_else(|| "Không tìm thấy cửa sổ game đang mở. Hãy mở game trước rồi thử lại.".to_string())?;

    let band = window_focus::subtitle_band_for_window(&target.rect);
    cfg.ocr_region = band.clone();
    cfg.target_process = target.exe_name.clone();
    cfg.save_to(&config_file_path())?;
    *state.pipeline.cfg.write() = cfg;
    state.pipeline.reset_ocr_diff();

    let _ = app.emit("region-updated", &band);
    let _ = app.emit("target-process-updated", &target.exe_name);

    if !state.pipeline.is_running() {
        state.pipeline.start(app);
    }

    Ok(window_focus::ForegroundApp {
        exe_name: target.exe_name,
        title: target.title,
        rect: band,
    })
}

#[tauri::command]
fn cancel_region_selector(app: AppHandle) {
    if let Some(sel) = app.get_webview_window("selector") {
        let _ = sel.hide();
    }
}

#[tauri::command]
fn overlay_moved(state: State<'_, AppState>, x: i32, y: i32) {
    let mut cfg = state.pipeline.cfg.write().clone();
    cfg.overlay.x = x;
    cfg.overlay.y = y;
    let _ = cfg.save_to(&config_file_path());
    *state.pipeline.cfg.write() = cfg;
}

#[tauri::command]
async fn preview_overlay(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let cfg = state.pipeline.cfg.read().clone();
    if let Some(ov) = app.get_webview_window("overlay") {
        let _ = ov.set_content_protected(true);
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
fn list_tts_voices() -> Vec<tts::TtsVoiceInfo> {
    tts::list_installed_windows_voices()
}

#[tauri::command]
async fn test_voice_and_overlay(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let cfg = state.pipeline.cfg.read().clone();
    if cfg.overlay.enabled {
        if let Some(ov) = app.get_webview_window("overlay") {
            let _ = ov.set_content_protected(true);
            let _ = ov.show();
        }
    }
    let win_title = window_focus::current_target_title(&cfg.target_process);
    let auto_vibe = if cfg.tts_tone_preset == "auto" {
        tts::detect_auto_scene_preset(&win_title, "", "", &cfg)
    } else {
        cfg.tts_tone_preset.as_str()
    };
    let (orig, sample) = if cfg.target_lang == "en" {
        if auto_vibe == "horror" {
            (
                "Wait... did you hear footsteps in the dark hall?",
                "Wait... did you hear footsteps in the dark hall?",
            )
        } else {
            (
                "Watch out! They are coming!",
                "Hello! GameLiveDub is ready for dynamic live dubbing!",
            )
        }
    } else if auto_vibe == "horror" {
        (
            "Wait... did you hear something behind us?",
            "Chờ đã... có tiếng bước chân ở ngay phía sau chúng ta...",
        )
    } else {
        (
            "Watch out! GameLiveDub is ready!",
            "Chú ý! GameLiveDub đã sẵn sàng lồng tiếng theo đúng cảm xúc cảnh game!",
        )
    };
    let mood = state
        .pipeline
        .tts
        .speak_with_context(
            &state.pipeline.client,
            &win_title,
            orig,
            sample,
            0.02,
            &cfg,
        )
        .await?;
    let event = SubtitleEvent {
        source_tag: format!("TEST • {mood}"),
        original_text: orig.into(),
        translated_text: sample.into(),
        latency_ms: 0,
    };
    let _ = app.emit("subtitle", event);
    Ok(())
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
    let loaded_cfg = AppConfig::load_from(&config_file_path());
    let pipeline = Arc::new(PipelineManager::new(loaded_cfg.clone()));

    tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(AppState {
            pipeline: pipeline.clone(),
            pending_target_app: parking_lot::Mutex::new(None),
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            sync_overlay_window(&handle, &loaded_cfg);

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
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    let state = window.state::<AppState>();
                    if state.pipeline.is_running() {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_config,
            save_config,
            list_audio_devices,
            list_tts_voices,
            get_status,
            toggle_running,
            toggle_mute,
            toggle_overlay_lock,
            open_region_selector,
            set_ocr_region,
            cancel_region_selector,
            list_game_windows,
            auto_detect_subtitle_region,
            overlay_moved,
            preview_overlay,
            test_voice_and_overlay,
            check_latest_release,
            open_releases_page,
        ])
        .run(tauri::generate_context!())
        .expect("error while running AutoDich");
}
