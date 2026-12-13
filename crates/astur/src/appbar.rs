//! Windows puts a maximized window back when it is moved only a few pixels.
//! For a client strip hardly wider than what Windows already keeps on that
//! edge (a taskbar there, hidden or not), Astur asks Windows to keep the
//! difference instead: an appbar on a window nobody sees, so a
//! maximize lands beside the client's bar by itself. Windows drops it with the
//! process, so a crash leaves nothing behind.

use super::*;
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE,
    ABM_SETPOS, APPBARDATA,
};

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

/// Windows' work area as if Astur held nothing: what every other computation
/// starts from (Monitor::base_work).
pub(super) fn foreign(monitor: isize, work: RECT) -> RECT {
    without(&HOLDS.lock().unwrap(), monitor, work)
}

/// Where Windows maximizes to: `base` with the holds back on.
pub(super) fn system(monitor: isize, base: RECT) -> RECT {
    HOLDS
        .lock()
        .unwrap()
        .iter()
        .filter(|h| h.monitor == monitor)
        .fold(base, |r, h| with_edge(r, h.edge, h.to))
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
/// Manager thread only.
pub(super) unsafe fn sync(monitors: &[Monitor], reserved: &[yasb::Reservation]) {
    let want: Vec<(isize, usize, i32, i32, RECT)> = monitors
        .iter()
        .flat_map(|m| {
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
}

/// Exit: give the screen back at once.
pub(super) unsafe fn release_all() {
    let holds = HOLDS
        .try_lock()
        .map(|mut h| std::mem::take(&mut *h))
        .unwrap_or_default();
    holds.iter().for_each(|h| remove(h));
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => LRESULT(0),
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
