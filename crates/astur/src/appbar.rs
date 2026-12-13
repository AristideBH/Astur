//! Where Windows maximizes to, when a client bar asks for its strip.
//!
//! Windows puts a maximized window back when it is moved only a few pixels.
//! For a strip hardly wider than what a taskbar on that edge already keeps,
//! Astur asks Windows to keep the difference instead: an appbar on a window
//! nobody sees, so a maximize lands beside the client's bar by itself. Windows
//! drops it with the process.
//!
//! A taskbar hidden by another program (thide and the like) still keeps its
//! strip, on whatever edge it is: nothing is drawn there, yet maximized windows
//! stop before it. No appbar takes a strip back, so on such a screen Astur sets
//! the work area itself, and tells nobody (told, Explorer puts its own back).
//! Explorer overrides it at its next change and says so: Astur sets it again,
//! once Explorer has finished saying so (written sooner, the two chase each
//! other for good).

use super::*;
use windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONULL;
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE,
    ABM_SETPOS, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS;

/// Under this (at 100 %), Windows undoes the move of a maximized window.
const MAX_SNAP_DIP: i32 = 17;

/// One window per (monitor, edge) held; a few are enough.
const POOL: usize = 8;
static WINDOWS: [AtomicIsize; POOL] = [const { AtomicIsize::new(0) }; POOL];

#[derive(Debug, Clone, Copy, PartialEq)]
struct Hold {
    monitor: isize,
    /// yasb::EDGES: 0 top, 1 right, 2 bottom, 3 left.
    edge: usize,
    /// Windows' edge without this hold, and with it (screen coordinates).
    from: i32,
    to: i32,
    slot: usize,
}
static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

/// A screen whose work area Astur set itself.
#[derive(Debug, Clone, Copy)]
struct Own {
    monitor: isize,
    /// Windows' own, to give back.
    shell: RECT,
    set: RECT,
}
static OWNS: Mutex<Vec<Own>> = Mutex::new(Vec::new());

/// How long Windows must have been quiet before Astur writes over its area.
const SETTLE_MS: u64 = 700;
/// And it writes over it this many times at most in that long: whatever else
/// keeps putting it back, the two never spin.
const REWRITES: u32 = 4;
const REWRITE_SPAN_MS: u64 = 10_000;
/// Posted to a hidden window: look at the work areas again in `wparam` ms.
const AR_LATER: u32 = 0x8000 + 78;

/// When Windows last announced a work area.
static ANNOUNCED: AtomicU64 = AtomicU64::new(0);
/// Since when, and how many times, Astur wrote over Windows' own.
static REWRITTEN: Mutex<(u64, u32)> = Mutex::new((0, 0));

pub(super) fn announced() {
    ANNOUNCED.store(now_ms(), Ordering::Relaxed);
}

/// Windows put its own area back: None to write over it now, else how long to
/// wait before looking again.
fn rewrite_wait(now: u64, announced: u64, written: &mut (u64, u32)) -> Option<u64> {
    if now.saturating_sub(announced) < SETTLE_MS {
        return Some(SETTLE_MS);
    }
    if now.saturating_sub(written.0) >= REWRITE_SPAN_MS {
        *written = (now, 0);
    }
    if written.1 >= REWRITES {
        return Some(written.0 + REWRITE_SPAN_MS - now);
    }
    written.1 += 1;
    None
}

unsafe fn later(ms: u64) {
    let _ = PostMessageW(
        hwnd_from(WINDOWS[0].load(Ordering::Relaxed)),
        AR_LATER,
        WPARAM(ms as usize),
        LPARAM(0),
    );
}

/// The taskbar windows of the last look, so the WinEvent hook knows one.
static TASKBARS: [AtomicIsize; POOL] = [const { AtomicIsize::new(0) }; POOL];

pub(super) fn is_taskbar(h: isize) -> bool {
    h != 0 && TASKBARS.iter().any(|t| t.load(Ordering::Relaxed) == h)
}

/// Where the taskbar `monitor` has but does not show sits.
unsafe fn hidden_taskbar(monitor: isize) -> Option<RECT> {
    let mut found = None;
    let mut slots = TASKBARS.iter();
    for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
        let mut after = HWND::default();
        while let Ok(bar) = FindWindowExW(None, after, class, PCWSTR::null()) {
            if bar.0.is_null() {
                break;
            }
            after = bar;
            if let Some(slot) = slots.next() {
                slot.store(bar.0 as isize, Ordering::Relaxed);
            }
            let mut r = RECT::default();
            if !IsWindowVisible(bar).as_bool()
                && MonitorFromWindow(bar, MONITOR_DEFAULTTONULL).0 as isize == monitor
                && GetWindowRect(bar, &mut r).is_ok()
            {
                found = Some(r);
            }
        }
    }
    slots.for_each(|s| s.store(0, Ordering::Relaxed));
    found
}

/// `work` less the strip a hidden taskbar at `bar` keeps of it. An edge where
/// something else reserves past the taskbar is left alone.
fn freed(full: RECT, work: RECT, bar: RECT) -> RECT {
    let (edge, inner) = if bar.right - bar.left >= bar.bottom - bar.top {
        if bar.top <= full.top {
            (0, bar.bottom)
        } else {
            (2, bar.top)
        }
    } else if bar.left <= full.left {
        (3, bar.right)
    } else {
        (1, bar.left)
    };
    if edge_of(&work, edge) == inner {
        with_edge(work, edge, edge_of(&full, edge))
    } else {
        work
    }
}

fn edge_of(r: &RECT, edge: usize) -> i32 {
    match edge {
        0 => r.top,
        1 => r.right,
        2 => r.bottom,
        _ => r.left,
    }
}

fn with_edge(mut r: RECT, edge: usize, v: i32) -> RECT {
    match edge {
        0 => r.top = v,
        1 => r.right = v,
        2 => r.bottom = v,
        _ => r.left = v,
    }
    r
}

/// (from, to) when a strip of `size` on `edge` takes less than `slack` more
/// than `base` already leaves out.
fn wanted(full: RECT, base: RECT, edge: usize, size: i32, slack: i32) -> Option<(i32, i32)> {
    let to = match edge {
        0 => full.top + size,
        1 => full.right - size,
        2 => full.bottom - size,
        _ => full.left + size,
    };
    let from = edge_of(&base, edge);
    let extra = if edge == 0 || edge == 3 {
        to - from
    } else {
        from - to
    };
    (extra > 0 && extra < slack).then_some((from, to))
}

fn without(holds: &[Hold], monitor: isize, mut work: RECT) -> RECT {
    for h in holds.iter().filter(|h| h.monitor == monitor) {
        if edge_of(&work, h.edge) == h.to {
            work = with_edge(work, h.edge, h.from);
        }
    }
    work
}

/// Windows' work area as if Astur held and set nothing, less a hidden
/// taskbar's strip: what every other computation starts from
/// (Monitor::base_work).
pub(super) unsafe fn foreign(monitor: isize, full: RECT, work: RECT) -> RECT {
    let own = OWNS
        .lock()
        .unwrap()
        .iter()
        .find(|o| o.monitor == monitor && o.set == work)
        .map(|o| o.shell);
    let shell = own.unwrap_or_else(|| without(&HOLDS.lock().unwrap(), monitor, work));
    hidden_taskbar(monitor).map_or(shell, |bar| freed(full, shell, bar))
}

/// Where Windows maximizes to: the area Astur set, else `base` with the holds
/// back on.
pub(super) fn system(monitor: isize, base: RECT) -> RECT {
    if let Some(o) = OWNS.lock().unwrap().iter().find(|o| o.monitor == monitor) {
        return o.set;
    }
    HOLDS
        .lock()
        .unwrap()
        .iter()
        .filter(|h| h.monitor == monitor)
        .fold(base, |r, h| with_edge(r, h.edge, h.to))
}

unsafe fn work_of(monitor: isize) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: core::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    GetMonitorInfoW(HMONITOR(monitor as *mut c_void), &mut info)
        .as_bool()
        .then_some(info.rcWork)
}

/// The screen is the one `area` lies on.
unsafe fn set_work_area(mut area: RECT, tell: bool) {
    let flags = if tell {
        SPIF_SENDCHANGE
    } else {
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)
    };
    let _ = SystemParametersInfoW(
        SPI_SETWORKAREA,
        0,
        Some(&mut area as *mut _ as *mut c_void),
        flags,
    );
}

/// Windows moves no maximized window for a work area set quietly: put those of
/// `monitor` on `area`.
unsafe fn refit(monitor: isize, area: RECT) {
    unsafe extern "system" fn each(h: HWND, list: LPARAM) -> BOOL {
        (*(list.0 as *mut Vec<isize>)).push(h.0 as isize);
        BOOL(1)
    }
    let mut all: Vec<isize> = Vec::new();
    let _ = EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize));
    for h in all {
        let hwnd = hwnd_from(h);
        if !IsZoomed(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
            || GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION.0 != WS_CAPTION.0
            || !(IsWindowVisible(hwnd).as_bool() || is_managed(h))
            || MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST).0 as isize != monitor
        {
            continue;
        }
        let mut rect = RECT::default();
        let Some(frame) = frame_bounds(hwnd) else {
            continue;
        };
        if GetWindowRect(hwnd, &mut rect).is_ok() {
            if let Some(to) = maximized_fit(rect, frame, area, false) {
                set_pos_raw(h, to);
            }
        }
    }
}

/// Make `target` the work area of `monitor`; None gives Windows' own back.
unsafe fn claim(monitor: isize, target: Option<RECT>) {
    let Some(now) = work_of(monitor) else {
        return;
    };
    let old = OWNS
        .lock()
        .unwrap()
        .iter()
        .find(|o| o.monitor == monitor)
        .copied();
    let forget = || OWNS.lock().unwrap().retain(|o| o.monitor != monitor);
    let Some(target) = target else {
        if let Some(o) = old {
            forget();
            if now == o.set {
                set_work_area(o.shell, true);
                refit(monitor, o.shell);
            }
        }
        return;
    };
    if now == target {
        // Windows got there by itself.
        if old.is_some_and(|o| o.set != now) {
            forget();
        }
        return;
    }
    // Something else put an area back over ours.
    if old.is_some_and(|o| o.set != now) {
        let wait = rewrite_wait(
            now_ms(),
            ANNOUNCED.load(Ordering::Relaxed),
            &mut REWRITTEN.lock().unwrap(),
        );
        if let Some(ms) = wait {
            later(ms);
            return;
        }
    }
    let shell = match old {
        Some(o) if o.set == now => o.shell,
        _ => without(&HOLDS.lock().unwrap(), monitor, now),
    };
    // Known before Windows applies it, so no reading takes it for a taskbar.
    forget();
    OWNS.lock().unwrap().push(Own {
        monitor,
        shell,
        set: target,
    });
    set_work_area(target, false);
    refit(monitor, target);
}

unsafe fn data(slot: usize) -> APPBARDATA {
    APPBARDATA {
        cbSize: core::mem::size_of::<APPBARDATA>() as u32,
        hWnd: hwnd_from(WINDOWS[slot].load(Ordering::Relaxed)),
        uCallbackMessage: 0x8000 + 77, // WM_APP range; never read
        ..Default::default()
    }
}

/// Register (a second ABM_NEW only fails) and place it.
unsafe fn put(h: &Hold, full: RECT) {
    let mut d = data(h.slot);
    SHAppBarMessage(ABM_NEW, &mut d);
    d.uEdge = match h.edge {
        0 => ABE_TOP,
        1 => ABE_RIGHT,
        2 => ABE_BOTTOM,
        _ => ABE_LEFT,
    };
    d.rc = full;
    SHAppBarMessage(ABM_QUERYPOS, &mut d);
    // The shell slid it past the taskbar; its far side is ours to say.
    match h.edge {
        0 => d.rc.bottom = h.to,
        1 => d.rc.left = h.to,
        2 => d.rc.top = h.to,
        _ => d.rc.right = h.to,
    }
    SHAppBarMessage(ABM_SETPOS, &mut d);
}

unsafe fn remove(h: &Hold) {
    let mut d = data(h.slot);
    SHAppBarMessage(ABM_REMOVE, &mut d);
}

/// Hold what the clients' `--maximized on` strips need, let go of the rest.
/// Where the taskbar is hidden, set the whole work area instead. Manager
/// thread only.
pub(super) unsafe fn sync(monitors: &[Monitor], reserved: &[yasb::Reservation]) {
    let hidden: Vec<bool> = monitors
        .iter()
        .map(|m| hidden_taskbar(m.hmon).is_some())
        .collect();
    let want: Vec<(isize, usize, i32, i32, RECT)> = monitors
        .iter()
        .zip(&hidden)
        .filter(|(_, hidden)| !**hidden)
        .flat_map(|(m, _)| {
            let slack = dpi_px(MAX_SNAP_DIP, monitor_dpi(m.hmon));
            reserved
                .iter()
                .filter(move |r| r.monitor == m.hmon && r.maximized)
                .filter_map(move |r| {
                    wanted(m.full, m.base_work, r.edge, r.size, slack)
                        .map(|(from, to)| (m.hmon, r.edge, from, to, m.full))
                })
        })
        .collect();
    let old = HOLDS.lock().unwrap().clone();
    let mut kept: Vec<Hold> = Vec::new();
    for h in &old {
        match want
            .iter()
            .find(|w| (w.0, w.1, w.3) == (h.monitor, h.edge, h.to))
        {
            Some(w) => kept.push(Hold { from: w.2, ..*h }),
            None => remove(h),
        }
    }
    let mut holds = kept.clone();
    let mut put_now = Vec::new();
    for &(monitor, edge, from, to, full) in &want {
        if let Some(h) = kept.iter().find(|h| h.monitor == monitor && h.edge == edge) {
            // Gone with an Explorer restart: Windows is back where it was.
            let mut info = MONITORINFO {
                cbSize: core::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let hmon = HMONITOR(monitor as *mut c_void);
            if GetMonitorInfoW(hmon, &mut info).as_bool() && edge_of(&info.rcWork, edge) == h.from {
                put_now.push((*h, full));
            }
            continue;
        }
        let Some(slot) = (0..POOL)
            .find(|&s| !holds.iter().any(|h| h.slot == s))
            .filter(|&s| WINDOWS[s].load(Ordering::Relaxed) != 0)
        else {
            continue;
        };
        let h = Hold {
            monitor,
            edge,
            from,
            to,
            slot,
        };
        holds.push(h);
        put_now.push((h, full));
    }
    // Known before Windows applies them, so no reading takes one for a taskbar.
    *HOLDS.lock().unwrap() = holds;
    put_now.iter().for_each(|(h, full)| put(h, *full));
    // A screen that is gone has no work area to give back.
    OWNS.lock()
        .unwrap()
        .retain(|o| monitors.iter().any(|m| m.hmon == o.monitor));
    for (m, &hidden) in monitors.iter().zip(&hidden) {
        let mut target = m.base_work;
        for r in reserved
            .iter()
            .filter(|r| r.monitor == m.hmon && r.maximized)
        {
            apply_strip(&mut target, m.full, r);
        }
        claim(m.hmon, hidden.then_some(target));
    }
}

/// Exit: give the screen back at once.
pub(super) unsafe fn release_all() {
    let owns = OWNS
        .try_lock()
        .map(|mut o| std::mem::take(&mut *o))
        .unwrap_or_default();
    for o in owns {
        if work_of(o.monitor) == Some(o.set) {
            set_work_area(o.shell, true);
        }
    }
    let holds = HOLDS
        .try_lock()
        .map(|mut h| std::mem::take(&mut *h))
        .unwrap_or_default();
    holds.iter().for_each(|h| remove(h));
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => LRESULT(0),
        AR_LATER => {
            // The same id: a newer request replaces the wait.
            SetTimer(h, 1, w.0 as u32, None);
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = KillTimer(h, 1);
            push_cmd(Cmd::RefreshWorkAreas);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, w, l),
    }
}

/// Owns the hidden windows the holds hang on, and answers for them.
pub(super) fn thread() {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let class = w!("astur_appbar");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        for slot in &WINDOWS {
            if let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                HINSTANCE(module.0),
                None,
            ) {
                slot.store(hwnd.0 as isize, Ordering::Relaxed);
            }
        }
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

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn only_a_strip_just_past_the_taskbar_is_held() {
        let (full, base) = (r(0, 0, 3120, 2080), r(84, 0, 3120, 2080));
        assert_eq!(wanted(full, base, 3, 93, 30), Some((84, 93)));
        // Already covered, or far enough for a move to hold.
        assert_eq!(wanted(full, base, 3, 84, 30), None);
        assert_eq!(wanted(full, base, 3, 200, 30), None);
        assert_eq!(wanted(full, base, 1, 93, 30), None);
        assert_eq!(
            wanted(full, r(0, 84, 3120, 2080), 0, 93, 30),
            Some((84, 93))
        );
        assert_eq!(
            wanted(full, r(0, 0, 3120, 1996), 2, 93, 30),
            Some((1996, 1987))
        );
    }

    #[test]
    fn a_hidden_taskbar_gives_its_strip_back_on_every_edge() {
        let full = r(0, 0, 3120, 2080);
        for (bar, work) in [
            (r(0, 0, 3120, 84), r(0, 84, 3120, 2080)),
            (r(3036, 0, 3120, 2080), r(0, 0, 3036, 2080)),
            (r(0, 1996, 3120, 2080), r(0, 0, 3120, 1996)),
            (r(0, 0, 84, 2080), r(84, 0, 3120, 2080)),
        ] {
            assert_eq!(freed(full, work, bar), full);
        }
        // Another reservation past it, or one on another edge, stays.
        let top = r(0, 0, 3120, 84);
        assert_eq!(
            freed(full, r(0, 177, 3120, 2080), top),
            r(0, 177, 3120, 2080)
        );
        assert_eq!(
            freed(full, r(93, 84, 3120, 2080), top),
            r(93, 0, 3120, 2080)
        );
    }

    #[test]
    fn astur_waits_for_windows_and_never_spins_against_it() {
        let mut written = (0, 0);
        // Still announcing.
        assert_eq!(rewrite_wait(20_000, 19_900, &mut written), Some(SETTLE_MS));
        for i in 0..u64::from(REWRITES) {
            assert_eq!(rewrite_wait(21_000 + i, 19_900, &mut written), None);
        }
        // Enough for now; again once the span is over.
        assert_eq!(rewrite_wait(22_000, 19_900, &mut written), Some(9_000));
        assert_eq!(rewrite_wait(31_000, 19_900, &mut written), None);
    }

    #[test]
    fn a_hold_is_taken_out_of_the_work_area_only_where_it_shows() {
        let holds = [Hold {
            monitor: 1,
            edge: 3,
            from: 84,
            to: 93,
            slot: 0,
        }];
        let held = r(93, 0, 3120, 2080);
        assert_eq!(without(&holds, 1, held), r(84, 0, 3120, 2080));
        // Not applied yet, another monitor, or a taskbar that grew.
        assert_eq!(
            without(&holds, 1, r(84, 0, 3120, 2080)),
            r(84, 0, 3120, 2080)
        );
        assert_eq!(without(&holds, 2, held), held);
        assert_eq!(
            without(&holds, 1, r(150, 0, 3120, 2080)),
            r(150, 0, 3120, 2080)
        );
    }
}
