use crate::config::OcrRegion;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct ForegroundApp {
    pub exe_name: String,
    pub title: String,
    pub rect: OcrRegion,
}

pub fn subtitle_band_for_window(win: &OcrRegion) -> OcrRegion {
    let w = (win.width as f32 * 0.76).round().max(120.0) as u32;
    let h = (win.height as f32 * 0.23).round().max(60.0) as u32;
    let left = win.left + ((win.width as f32 * 0.12).round() as i32);
    let top = win.top + ((win.height as f32 * 0.73).round() as i32);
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
        GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    };

    unsafe {
        if hwnd.is_invalid() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }

        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }
        let width = (rect.right - rect.left).max(0) as u32;
        let height = (rect.bottom - rect.top).max(0) as u32;
        if width < 320 || height < 240 {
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
            if !matches!(
                lower.as_str(),
                "gamelivedub.exe"
                    | "applicationframehost.exe"
                    | "shellexperiencehost.exe"
                    | "searchhost.exe"
                    | "startmenuexperiencehost.exe"
                    | "textinputhost.exe"
            ) {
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

pub fn current_target_title(target_exe: &str) -> String {
    let target = target_exe.trim();
    if let Some(fg) = get_foreground_app() {
        if !fg.exe_name.eq_ignore_ascii_case("gamelivedub.exe")
            && (target.is_empty() || fg.exe_name.eq_ignore_ascii_case(target))
        {
            return fg.title;
        }
    }
    if !target.is_empty() {
        if let Some(w) = list_open_windows()
            .into_iter()
            .find(|w| w.exe_name.eq_ignore_ascii_case(target))
        {
            return w.title;
        }
    } else if let Some(w) = list_open_windows().into_iter().next() {
        return w.title;
    }
    String::new()
}
