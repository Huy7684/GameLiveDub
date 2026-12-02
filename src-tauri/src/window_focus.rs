use crate::config::OcrRegion;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct ForegroundApp {
    pub hwnd: u64,
    pub exe_name: String,
    pub title: String,
    pub rect: OcrRegion,
    pub minimized: bool,
}

/// Full-game auto-subtitle scan zone (x: 8%..92%, y: 5%..99%).
/// Covers bottom subtitles, mid-lower cutscene subs, AND top-center RPG dialogue boxes.
pub fn subtitle_scan_band(win: &OcrRegion) -> OcrRegion {
    let w = (win.width as f32 * 0.84).round().max(280.0) as u32;
    let h = (win.height as f32 * 0.94).round().max(200.0) as u32;
    let left = win.left + ((win.width as f32 * 0.08).round() as i32);
    let top = win.top + ((win.height as f32 * 0.05).round() as i32);
    OcrRegion {
        left,
        top,
        width: w,
        height: h,
    }
}

/// Fast smart lower dialogue band (x: 8%..92%, y: 66%..99%).
/// Captures bottom subtitles cleanly without burning AI CPU on upper 3D sky, cranes, buildings, or HUD bars.
pub fn default_dialogue_band(win: &OcrRegion) -> OcrRegion {
    let w = (win.width as f32 * 0.84).round().max(280.0) as u32;
    let h = (win.height as f32 * 0.33).round().max(200.0) as u32;
    let left = win.left + ((win.width as f32 * 0.08).round() as i32);
    let top = win.top + ((win.height as f32 * 0.66).round() as i32);
    OcrRegion {
        left,
        top,
        width: w,
        height: h,
    }
}

#[cfg(windows)]
fn query_exe_name_for_pid(pid: u32) -> String {
    use std::path::Path;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return String::new();
    }
    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    unsafe {
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let _guard = HandleGuard(proc_handle);
        let mut path_buf = [0u16; 1024];
        let mut size = path_buf.len() as u32;
        if QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(path_buf.as_mut_ptr()),
            &mut size,
        )
        .is_err()
        {
            return String::new();
        }
        let full_path = String::from_utf16_lossy(&path_buf[..size as usize]);
        Path::new(&full_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string()
    }
}

#[cfg(windows)]
fn inspect_hwnd(
    hwnd: windows::Win32::Foundation::HWND,
    allow_minimized: bool,
) -> Option<ForegroundApp> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
        IsIconic, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
    };

    unsafe {
        if hwnd.is_invalid() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }

        let minimized = IsIconic(hwnd).as_bool();
        if minimized && !allow_minimized {
            return None;
        }

        // Skip floating tool windows & invisible system surfaces
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if (ex_style & WS_EX_TOOLWINDOW.0 as i32) != 0 {
            return None;
        }

        // Skip cloaked UWP background windows or windows on other virtual desktops
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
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

        let mut title_buf = [0u16; 512];
        let title_len = GetWindowTextW(hwnd, &mut title_buf);
        let title = String::from_utf16_lossy(&title_buf[..title_len.max(0) as usize])
            .trim()
            .to_string();
        if title.is_empty() {
            return None;
        }

        let mut rect = RECT::default();
        let (left, top, width, height) = if !minimized && GetWindowRect(hwnd, &mut rect).is_ok() {
            let w = (rect.right - rect.left).max(0) as u32;
            let h = (rect.bottom - rect.top).max(0) as u32;
            if w < 220 || h < 140 {
                return None;
            }
            (rect.left, rect.top, w, h)
        } else {
            (0, 0, 1920, 1080)
        };

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        // Even if OpenProcess fails on Admin/anti-cheat games, keep the window listed!
        let exe_name = query_exe_name_for_pid(pid);

        Some(ForegroundApp {
            hwnd: hwnd.0 as usize as u64,
            exe_name,
            title,
            rect: OcrRegion {
                left,
                top,
                width,
                height,
            },
            minimized,
        })
    }
}

#[cfg(windows)]
pub fn get_foreground_app() -> Option<ForegroundApp> {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let hwnd = unsafe { GetForegroundWindow() };
    inspect_hwnd(hwnd, false)
}

#[cfg(not(windows))]
pub fn get_foreground_app() -> Option<ForegroundApp> {
    None
}

fn is_ignored_system_app(exe_lower: &str, title_lower: &str) -> bool {
    matches!(
        exe_lower,
        "gamelivedub.exe"
            | "explorer.exe"
            | "shellexperiencehost.exe"
            | "searchhost.exe"
            | "startmenuexperiencehost.exe"
            | "textinputhost.exe"
            | "nvidia overlay.exe"
            | "nvcontainer.exe"
            | "gamebar.exe"
            | "rtss.exe"
            | "msiafterburner.exe"
    ) || title_lower == "gamelivedub"
        || title_lower.starts_with("gamelivedub ")
        || title_lower == "program manager"
}

#[cfg(windows)]
pub fn list_open_windows() -> Vec<ForegroundApp> {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = &mut *(lparam.0 as *mut Vec<ForegroundApp>);
        if let Some(info) = inspect_hwnd(hwnd, true) {
            let exe_lower = info.exe_name.to_ascii_lowercase();
            let title_lower = info.title.to_ascii_lowercase();
            if !is_ignored_system_app(&exe_lower, &title_lower) {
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

#[cfg(not(windows))]
pub fn list_open_windows() -> Vec<ForegroundApp> {
    Vec::new()
}

pub fn find_target_window(target_hwnd: u64, preferred_exe: &str) -> Option<ForegroundApp> {
    let pref = preferred_exe.trim();
    if target_hwnd != 0 {
        let open = list_open_windows();
        if let Some(exact) = open.iter().find(|w| w.hwnd == target_hwnd && !w.minimized) {
            return Some(exact.clone());
        }
    }

    if let Some(fg) = get_foreground_app() {
        let exe_lower = fg.exe_name.to_ascii_lowercase();
        let title_lower = fg.title.to_ascii_lowercase();
        if !is_ignored_system_app(&exe_lower, &title_lower)
            && (pref.is_empty() || fg.exe_name.eq_ignore_ascii_case(pref))
        {
            return Some(fg);
        }
    }

    let open = list_open_windows();
    if !pref.is_empty() {
        if let Some(found) = open
            .iter()
            .find(|w| !w.minimized && w.exe_name.eq_ignore_ascii_case(pref))
            .cloned()
        {
            return Some(found);
        }
    }

    open.into_iter().find(|w| !w.minimized && w.rect.width >= 500 && w.rect.height >= 360)
}

pub fn is_target_focused(target_hwnd: u64, target_exe: &str) -> bool {
    let target = target_exe.trim();
    if target_hwnd == 0 && target.is_empty() {
        return true;
    }
    match get_foreground_app() {
        Some(fg) => {
            if target_hwnd != 0 && fg.hwnd == target_hwnd {
                return true;
            }
            if !target.is_empty() && fg.exe_name.eq_ignore_ascii_case(target) {
                return true;
            }
            false
        }
        None => false,
    }
}
