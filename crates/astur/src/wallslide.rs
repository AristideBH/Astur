//! Per-workspace wallpapers that move with the workspace slide
//! (`wallpaper_slide`).
//!
//! Windows re-encodes the whole picture on every change and shows it late, so:
//! 1. each configured picture is scaled once, on a background thread, to the
//!    largest monitor (a JPEG copy Windows applies quickly, and a bitmap the
//!    slide draws from);
//! 2. a window at the very bottom of the z-order shows the incoming picture
//!    when the slide ends, until Windows has caught up underneath.

use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Condvar, Mutex};

use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromFile, GdipCreateBitmapFromHBITMAP, GdipCreateFromHDC, GdipDeleteGraphics,
    GdipDisposeImage, GdipDrawImageRectI, GdipGetImageHeight, GdipGetImageWidth,
    GdipSaveImageToFile, GdipSetInterpolationMode, GdiplusStartup, GdiplusStartupInput, GpBitmap,
    GpGraphics, InterpolationModeHighQualityBicubic, Status,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

const JPEG_ENCODER: GUID = GUID::from_u128(0x557cf401_1a04_11d3_9a73_0000f81ef32e);
/// How long the cover stays: past Windows' own wallpaper fade.
const COVER_MS: u32 = 2_500;
const WM_SHOW_COVER: u32 = WM_APP + 1;

/// One prepared picture: a monitor-sized bitmap and its JPEG copy. Bitmaps
/// are never freed: a few per configured picture, and two threads draw them.
#[derive(Clone)]
struct Ready {
    bmp: isize,
    copy: PathBuf,
}

type Key = (String, i32, i32);
static CACHE: Mutex<Option<HashMap<Key, Ready>>> = Mutex::new(None);
/// A bitmap can be selected into one DC at a time.
static DRAW: Mutex<()> = Mutex::new(());

static WANTED: Mutex<Option<Vec<Key>>> = Mutex::new(None);
static WANTED_CV: Condvar = Condvar::new();

struct Cover {
    seq: u64,
    shown: u64,
    rect: [i32; 4],
    bmp: isize,
}
static COVER: Mutex<Cover> = Mutex::new(Cover {
    seq: 0,
    shown: 0,
    rect: [0; 4],
    bmp: 0,
});
static COVER_CV: Condvar = Condvar::new();
static COVER_HWND: AtomicIsize = AtomicIsize::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Ask for `paths` to be prepared at each monitor size. Returns at once.
pub fn prepare(paths: &[String], sizes: &[(i32, i32)]) {
    let mut keys = Vec::new();
    for path in paths.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        for &(w, h) in sizes {
            if w > 0 && h > 0 {
                keys.push((path.to_string(), w, h));
            }
        }
    }
    *WANTED.lock().unwrap() = Some(keys);
    WANTED_CV.notify_one();
}

/// The prepared bitmap of `path` for a `w` x `h` monitor, when ready.
pub fn bitmap(path: &str, w: i32, h: i32) -> Option<isize> {
    let cache = CACHE.lock().unwrap();
    cache
        .as_ref()?
        .get(&(path.trim().to_string(), w, h))
        .map(|r| r.bmp)
}

/// The file to hand to Windows for `path`: the largest prepared copy, or the
/// picture itself while none is ready.
pub fn apply_path(path: &str) -> String {
    let cache = CACHE.lock().unwrap();
    cache
        .as_ref()
        .and_then(|c| {
            c.iter()
                .filter(|((p, _, _), _)| p == path)
                .max_by_key(|((_, w, h), _)| i64::from(*w) * i64::from(*h))
        })
        .map(|(_, r)| r.copy.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

#[allow(clippy::too_many_arguments)] // BitBlt's own list
/// Blit the `w` x `h` part of a prepared bitmap starting at (`sx`, `sy`).
pub unsafe fn blit(dst: HDC, x: i32, y: i32, w: i32, h: i32, bmp: isize, sx: i32, sy: i32) {
    let _draw = DRAW.lock().unwrap();
    let mem = CreateCompatibleDC(dst);
    let old = SelectObject(mem, HGDIOBJ(bmp as *mut c_void));
    let _ = BitBlt(dst, x, y, w, h, mem, sx, sy, SRCCOPY);
    SelectObject(mem, old);
    let _ = DeleteDC(mem);
}

/// Where a `iw` x `ih` picture goes to fill `w` x `h`, centred (Windows'
/// "Fill"): x, y, width, height.
fn fill_rect(iw: i32, ih: i32, w: i32, h: i32) -> [i32; 4] {
    let scale = (f64::from(w) / f64::from(iw)).max(f64::from(h) / f64::from(ih));
    let dw = (f64::from(iw) * scale).ceil() as i32;
    let dh = (f64::from(ih) * scale).ceil() as i32;
    [(w - dw) / 2, (h - dh) / 2, dw, dh]
}

fn copy_path(dir: &Path, key: &Key) -> PathBuf {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hash);
    if let Ok(meta) = std::fs::metadata(&key.0) {
        meta.len().hash(&mut hash);
        meta.modified().ok().hash(&mut hash);
    }
    dir.join(format!("{:016x}.jpg", hash.finish()))
}

unsafe fn load(dir: &Path, key: &Key) -> Option<Ready> {
    let (path, w, h) = (&key.0, key.1, key.2);
    let copy = copy_path(dir, key);
    let cached = copy.exists();
    let source = if cached {
        copy.to_string_lossy().into_owned()
    } else {
        path.clone()
    };
    let name = wide(&source);
    let mut image: *mut GpBitmap = std::ptr::null_mut();
    if GdipCreateBitmapFromFile(PCWSTR(name.as_ptr()), &mut image) != Status(0) {
        return None;
    }
    let (mut iw, mut ih) = (0u32, 0u32);
    let _ = GdipGetImageWidth(image.cast(), &mut iw);
    let _ = GdipGetImageHeight(image.cast(), &mut ih);
    let screen = GetDC(None);
    let dc = CreateCompatibleDC(screen);
    let bmp = CreateCompatibleBitmap(screen, w, h);
    let old = SelectObject(dc, HGDIOBJ(bmp.0));
    let mut graphics: *mut GpGraphics = std::ptr::null_mut();
    let mut drawn = false;
    if iw > 0 && ih > 0 && !bmp.is_invalid() && GdipCreateFromHDC(dc, &mut graphics) == Status(0) {
        let _ = GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
        let [x, y, dw, dh] = fill_rect(iw as i32, ih as i32, w, h);
        drawn = GdipDrawImageRectI(graphics, image.cast(), x, y, dw, dh) == Status(0);
        let _ = GdipDeleteGraphics(graphics);
    }
    SelectObject(dc, old);
    let _ = DeleteDC(dc);
    let _ = ReleaseDC(None, screen);
    let _ = GdipDisposeImage(image.cast());
    if !drawn {
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        return None;
    }
    if !cached {
        let mut scaled: *mut GpBitmap = std::ptr::null_mut();
        if GdipCreateBitmapFromHBITMAP(bmp, HPALETTE::default(), &mut scaled) == Status(0) {
            let out = wide(&copy.to_string_lossy());
            let _ = GdipSaveImageToFile(
                scaled.cast(),
                PCWSTR(out.as_ptr()),
                &JPEG_ENCODER,
                std::ptr::null(),
            );
            let _ = GdipDisposeImage(scaled.cast());
        }
    }
    let _ = GdiFlush();
    Some(Ready {
        bmp: bmp.0 as isize,
        copy: if copy.exists() {
            copy
        } else {
            PathBuf::from(path)
        },
    })
}

/// Background loader: decoding a large picture takes a while.
pub fn loader_worker(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    unsafe {
        let mut token = 0usize;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        if GdiplusStartup(&mut token, &input, std::ptr::null_mut()) != Status(0) {
            return;
        }
    }
    loop {
        let keys = {
            let mut wanted = WANTED.lock().unwrap();
            loop {
                if let Some(keys) = wanted.take() {
                    break keys;
                }
                wanted = WANTED_CV.wait(wanted).unwrap();
            }
        };
        for key in keys {
            let have = CACHE
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|c| c.contains_key(&key));
            if have {
                continue;
            }
            if let Some(ready) = unsafe { load(&dir, &key) } {
                CACHE
                    .lock()
                    .unwrap()
                    .get_or_insert_with(HashMap::new)
                    .insert(key, ready);
            }
        }
    }
}

/// Put `bmp` on the desktop, under every window, over `monitor`. Waits until
/// it is painted, at most 120 ms.
pub fn show_cover(monitor: RECT, bmp: isize) {
    let hwnd = COVER_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    let seq = {
        let mut c = COVER.lock().unwrap();
        c.seq += 1;
        // One pixel short, so a bar does not take it for a fullscreen app.
        c.rect = [monitor.left, monitor.top, monitor.right, monitor.bottom - 1];
        c.bmp = bmp;
        c.seq
    };
    unsafe {
        let _ = PostMessageW(
            HWND(hwnd as *mut c_void),
            WM_SHOW_COVER,
            WPARAM(0),
            LPARAM(0),
        );
    }
    let guard = COVER.lock().unwrap();
    let _ = COVER_CV.wait_timeout_while(guard, std::time::Duration::from_millis(120), |c| {
        c.shown < seq
    });
}

unsafe extern "system" fn cover_wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SHOW_COVER => {
            let (rect, seq) = {
                let c = COVER.lock().unwrap();
                (c.rect, c.seq)
            };
            let _ = SetWindowPos(
                h,
                HWND_BOTTOM,
                rect[0],
                rect[1],
                rect[2] - rect[0],
                rect[3] - rect[1],
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(h, None, false);
            let _ = UpdateWindow(h);
            SetTimer(h, 1, COVER_MS, None);
            COVER.lock().unwrap().shown = seq;
            COVER_CV.notify_all();
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let (rect, bmp) = {
                let c = COVER.lock().unwrap();
                (c.rect, c.bmp)
            };
            if bmp != 0 {
                blit(dc, 0, 0, rect[2] - rect[0], rect[3] - rect[1], bmp, 0, 0);
            }
            let _ = EndPaint(h, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = KillTimer(h, 1);
            let _ = ShowWindow(h, SW_HIDE);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // Alt+F4 or a script must not destroy it.
        WM_CLOSE => LRESULT(0),
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// Owns the cover window and pumps its messages: Windows broadcasts to it
/// while the wallpaper changes, so it must never sit on a condvar.
pub fn cover_thread() {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let class = w!("astur_wallcover");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(cover_wndproc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            windows::Win32::Foundation::HINSTANCE::from(module),
            None,
        ) else {
            return;
        };
        COVER_HWND.store(hwnd.0 as isize, Ordering::Release);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_fills_the_monitor_and_is_centred() {
        // Wider than the screen: the sides are cut.
        assert_eq!(fill_rect(4000, 1000, 1000, 1000), [-1500, 0, 4000, 1000]);
        // Taller: top and bottom are cut.
        assert_eq!(fill_rect(500, 1000, 1000, 1000), [0, -500, 1000, 2000]);
    }
}
