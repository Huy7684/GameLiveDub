use crate::config::OcrRegion;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct ForegroundApp {
    pub exe_name: String,
    pub title: String,
    pub rect: OcrRegion,
}

/// Broad bottom-center scan band (x: 8%..92%, y: 56%..96%) used when auto-detecting
/// game subtitles without manual alignment. Spatial OCR filtering cleans HUD margins inside it.
pub fn broad_subtitle_scan_band(win: &OcrRegion) -> OcrRegion {
    let w = (win.width as f32 * 0.84).round().max(240.0) as u32;
    let h = (win.height as f32 * 0.40).round().max(120.0) as u32;
    let left = win.left + ((win.width as f32 * 0.08).round() as i32);
    let top = win.top + ((win.height as f32 * 0.56).round() as i32);
    OcrRegion {
        left,
        top,
        width: w,
        height: h,
    }
}

/// Standard subtitle zone fallback when no subtitle is currently visible on screen.
pub fn standard_subtitle_band(win: &OcrRegion) -> OcrRegion {
    let w = (win.width as f32 * 0.78).round().max(220.0) as u32;
    let h = (win.height as f32 * 0.25).round().max(80.0) as u32;
    let left = win.left + ((win.width as f32 * 0.11).round() as i32);
    let top = win.top + ((win.height as f32 * 0.71).round() as i32);
    OcrRegion {
        left,
        top,
        width: w,
        height: h,
    }
}

#[cfg(windows)]
fn inspect_hwnd(hwnd: windows::Win32::Foundation::HWND) -> Option<ForegroundApp> {
    use std::path::Path;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible,
    };

    unsafe {
        if hwnd.is_invalid() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }

        let mut cls_buf = [0u16; 128];
        let cls_len = GetClassNameW(hwnd, &mut cls_buf);
        let cls = String::from_utf16_lossy(&cls_buf[..cls_len.max(0) as usize]);
        if matches!(
            cls.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Windows.UI.Core.CoreWindow"
        ) {
            return None;
        }

        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }
        let width = (rect.right - rect.left).max(0) as u32;
        let height = (rect.bottom - rect.top).max(0) as u32;
        if width < 400 || height < 280 {
            return None;
        }

        let mut title_buf = [0u16; 512];
        let title_len = GetWindowTextW(hwnd, &mut title_buf);
        let title = String::from_utf16_lossy(&title_buf[..title_len.max(0) as usize])
            .trim()
            .to_string();
        if title.is_empty() {
            return None;
        }

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }

        struct HandleGuard(HANDLE);
        impl Drop for HandleGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }

        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let _guard = HandleGuard(proc_handle);

        let mut path_buf = [0u16; 1024];
        let mut size = path_buf.len() as u32;
        QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(path_buf.as_mut_ptr()),
            &mut size,
        )
        .ok()?;

        let full_path = String::from_utf16_lossy(&path_buf[..size as usize]);
        let exe_name = Path::new(&full_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if exe_name.is_empty() {
            return None;
        }

        Some(ForegroundApp {
            exe_name,
            title,
            rect: OcrRegion {
                left: rect.left,
                top: rect.top,
                width,
                height,
            },
        })
    }
}

#[cfg(windows)]
pub fn get_foreground_app() -> Option<ForegroundApp> {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let hwnd = unsafe { GetForegroundWindow() };
    inspect_hwnd(hwnd)
}

#[cfg(not(windows))]
pub fn get_foreground_app() -> Option<ForegroundApp> {
    None
}

#[cfg(windows)]
pub fn list_open_windows() -> Vec<ForegroundApp> {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = &mut *(lparam.0 as *mut Vec<ForegroundApp>);
        if let Some(info) = inspect_hwnd(hwnd) {
            let lower = info.exe_name.to_ascii_lowercase();
            if !is_ignored_exe(&lower) {
                out.push(info);
            }
        }
        BOOL(1)
    }

    let mut list: Vec<ForegroundApp> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

fn is_ignored_exe(lower: &str) -> bool {
    matches!(
        lower,
        "gamelivedub.exe"
            | "explorer.exe"
            | "applicationframehost.exe"
            | "shellexperiencehost.exe"
            | "searchhost.exe"
            | "startmenuexperiencehost.exe"
            | "textinputhost.exe"
            | "systemsettings.exe"
            | "taskmgr.exe"
            | "nvidia overlay.exe"
            | "nvcontainer.exe"
            | "gamebar.exe"
            | "rtss.exe"
            | "msiafterburner.exe"
    )
}

#[cfg(not(windows))]
pub fn list_open_windows() -> Vec<ForegroundApp> {
    Vec::new()
}

pub fn detect_target_window(preferred_exe: &str) -> Option<ForegroundApp> {
    let pref = preferred_exe.trim();
    if let Some(fg) = get_foreground_app() {
        let lower = fg.exe_name.to_ascii_lowercase();
        if !is_ignored_exe(&lower) && (pref.is_empty() || fg.exe_name.eq_ignore_ascii_case(pref)) {
            return Some(fg);
        }
    }

    let open = list_open_windows();
    if !pref.is_empty() {
        if let Some(found) = open
            .iter()
            .find(|w| w.exe_name.eq_ignore_ascii_case(pref))
            .cloned()
        {
            return Some(found);
        }
    }

    // EnumWindows yields top-to-bottom Z-order: pick the topmost large app/game behind GameLiveDub
    open.iter()
        .find(|w| w.rect.width >= 600 && w.rect.height >= 400)
        .cloned()
        .or_else(|| {
            open.into_iter()
                .max_by_key(|w| (w.rect.width as u64) * (w.rect.height as u64))
        })
}

pub fn is_target_focused(target_exe: &str) -> bool {
    let target = target_exe.trim();
    if target.is_empty() {
        return true;
    }
    match get_foreground_app() {
        Some(fg) => fg.exe_name.eq_ignore_ascii_case(target),
        None => false,
    }
}
