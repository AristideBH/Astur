//! What Windows says of a window or a screen: the app's name, a still picture,
//! the strips the bar takes.

use crate::model::Rect;
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::*;

fn rect(r: RECT) -> Rect {
    Rect::new(
        r.left as f32,
        r.top as f32,
        (r.right - r.left) as f32,
        (r.bottom - r.top) as f32,
    )
}

/// The screen around `area`: its work area, and the bar's own windows.
pub unsafe fn work_and_bars(area: Rect) -> (Rect, Vec<Rect>) {
    let at = POINT {
        x: (area.x + area.w / 2.0) as i32,
        y: (area.y + area.h / 2.0) as i32,
    };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut work = area;
    if GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
        && rect(info.rcMonitor) == area
    {
        work = rect(info.rcWork);
    }
    let mut bars = Vec::new();
    let mut bar = HWND::default();
    while let Ok(next) = FindWindowExW(None, bar, w!("YasbBackdrop"), PCWSTR::null()) {
        if next.0.is_null() {
            break;
        }
        bar = next;
        let mut r = RECT::default();
        if IsWindowVisible(bar).as_bool() && GetWindowRect(bar, &mut r).is_ok() {
            bars.push(rect(r));
        }
    }
    (work, bars)
}

/// The shape YASB gives its bar in the strip `area`, on the desktop.
pub unsafe fn bar_shape(area: Rect) -> Option<Rect> {
    let mut bar = HWND::default();
    while let Ok(next) = FindWindowExW(None, bar, w!("YasbBackdrop"), PCWSTR::null()) {
        if next.0.is_null() {
            break;
        }
        bar = next;
        let mut r = RECT::default();
        let mut shape = RECT::default();
        if !IsWindowVisible(bar).as_bool()
            || GetWindowRect(bar, &mut r).is_err()
            || GetWindowRgnBox(bar, &mut shape) == GDI_REGION_TYPE(0)
        {
            continue;
        }
        let at = rect(r).moved(shape.left as f32, shape.top as f32);
        let seen = Rect::new(
            at.x,
            at.y,
            (shape.right - shape.left) as f32,
            (shape.bottom - shape.top) as f32,
        );
        let both = seen.shared(&area);
        if both.w > 0.0 && both.h > 0.0 {
            return Some(seen);
        }
    }
    None
}

/// The window's picture as it is, and the part of it that is the window: its
/// borders that are not seen are round it.
pub unsafe fn still(window: HWND) -> Option<(HBITMAP, Rect)> {
    if IsHungAppWindow(window).as_bool() {
        return None;
    }
    let mut outer = RECT::default();
    GetWindowRect(window, &mut outer).ok()?;
    let mut seen = outer;
    let _ = DwmGetWindowAttribute(
        window,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut seen as *mut RECT as *mut core::ffi::c_void,
        std::mem::size_of::<RECT>() as u32,
    );
    let (width, height) = (outer.right - outer.left, outer.bottom - outer.top);
    if width <= 0 || height <= 0 {
        return None;
    }
    let screen = GetDC(None);
    let dc = CreateCompatibleDC(screen);
    let bitmap = CreateCompatibleBitmap(screen, width, height);
    let old = SelectObject(dc, bitmap);
    // 2: with what the app draws on the graphics card.
    let taken = PrintWindow(window, dc, PRINT_WINDOW_FLAGS(2)).as_bool()
        // Some apps say yes and give black: worse than the flash it covers.
        && (1..8).any(|i| (1..8).any(|j| GetPixel(dc, width * i / 8, height * j / 8).0 != 0));
    SelectObject(dc, old);
    let _ = DeleteDC(dc);
    ReleaseDC(None, screen);
    if !taken {
        let _ = DeleteObject(bitmap);
        return None;
    }
    let part = rect(seen).moved(-outer.left as f32, -outer.top as f32);
    Some((bitmap, part))
}

/// The app's name as its program says it, else its file's.
pub unsafe fn app_name(window: HWND, process: &str, title: &str) -> String {
    let path = path_of(window);
    let file = path
        .as_deref()
        .and_then(|p| p.rsplit('\\').next())
        .unwrap_or(process);
    // A store app's frame says nothing of the app in it.
    if file.eq_ignore_ascii_case("ApplicationFrameHost.exe") {
        return title.to_string();
    }
    path.as_deref()
        .and_then(|p| description(p))
        .unwrap_or_else(|| plain_name(file, title))
}

fn plain_name(file: &str, title: &str) -> String {
    let stem = match file.len().checked_sub(4) {
        Some(at) if file.is_char_boundary(at) && file[at..].eq_ignore_ascii_case(".exe") => {
            &file[..at]
        }
        _ => file,
    };
    let mut letters = stem.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => title.to_string(),
    }
}

unsafe fn path_of(window: HWND) -> Option<String> {
    let mut id = 0;
    GetWindowThreadProcessId(window, Some(&mut id));
    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
    let mut name = [0u16; 1024];
    let mut length = name.len() as u32;
    let asked = QueryFullProcessImageNameW(
        process,
        PROCESS_NAME_WIN32,
        PWSTR(name.as_mut_ptr()),
        &mut length,
    );
    let _ = CloseHandle(process);
    asked.ok()?;
    Some(String::from_utf16_lossy(&name[..length as usize]))
}

unsafe fn description(path: &str) -> Option<String> {
    let path = HSTRING::from(path);
    let size = GetFileVersionInfoSizeW(&path, None);
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    GetFileVersionInfoW(&path, 0, size, data.as_mut_ptr().cast()).ok()?;
    let mut at = std::ptr::null_mut();
    let mut length = 0;
    let block = data.as_ptr().cast();
    if !VerQueryValueW(
        block,
        w!("\\VarFileInfo\\Translation"),
        &mut at,
        &mut length,
    )
    .as_bool()
        || length < 4
    {
        return None;
    }
    let (language, page) = (*(at as *const u16), *(at as *const u16).add(1));
    let key = HSTRING::from(format!(
        "\\StringFileInfo\\{language:04x}{page:04x}\\FileDescription"
    ));
    if !VerQueryValueW(block, &key, &mut at, &mut length).as_bool() || length == 0 {
        return None;
    }
    let text = std::slice::from_raw_parts(at as *const u16, length as usize);
    let text = String::from_utf16_lossy(text);
    let text = text.trim_end_matches('\0').trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_without_a_name_goes_by_its_file() {
        assert_eq!(plain_name("notepad.exe", "a"), "Notepad");
        assert_eq!(plain_name("min", "a"), "Min");
        assert_eq!(plain_name("", "a title"), "a title");
    }
}
