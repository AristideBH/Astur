//! The drawer (`drawer_enabled`): a few windows kept aside, shown together over
//! the active workspace in a centred panel, the rest dimmed.
//!
//! A drawer window is an ordinary floating window of some workspace. Put away,
//! it is hidden like the old scratchpad (`hidden`), so focus picks, the bar,
//! exit restore and crash rescue already treat it right.

use super::*;
use std::sync::atomic::{AtomicU8, Ordering};
use windows::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH, HBRUSH};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_NOTOPMOST, MA_NOACTIVATE, SW_SHOWNOACTIVATE, WM_MOUSEACTIVATE,
};

/// Gesture and click settings, read off the hook and window threads.
static ENABLED: AtomicBool = AtomicBool::new(false);
static BLOCK_SWIPE: AtomicBool = AtomicBool::new(true);
static CLOSE_OUTSIDE: AtomicBool = AtomicBool::new(false);
/// The vertical swipe that opens: +1 down, -1 up, 0 none, AUTO.
static SWIPE_DIR: AtomicI32 = AtomicI32::new(0);
/// The way a client's workspace view opens (`command overview_swipe`), 0 = not
/// told.
static VIEW_DIR: AtomicI32 = AtomicI32::new(0);
/// The other way than the view; down until a client says.
const AUTO: i32 = 2;
pub(super) static OPEN: AtomicBool = AtomicBool::new(false);

/// Whose the vertical swipe in progress is.
const UNDECIDED: u8 = 0;
const OPENING: u8 = 1;
const CLOSING: u8 = 2;
const IGNORED: u8 = 3;
const NOT_OURS: u8 = 4;
static VERTICAL: AtomicU8 = AtomicU8::new(UNDECIDED);
static HORIZONTAL: AtomicBool = AtomicBool::new(false);

static DIM: AtomicIsize = AtomicIsize::new(0);
static MEMBERS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// The drawer on screen. Manager thread only.
struct Shown {
    monitor: isize,
    rects: Vec<(isize, RECT)>,
    /// From its place to just off the screen; negative comes from the top.
    travel: i32,
    dim: u8,
    /// How far out it is drawn, 0 = away, 1 = in place.
    at: f64,
    /// Focused before it opened.
    previous: isize,
}
static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

const SLIDE_MS: f64 = 260.0;
const BOUNCE_PX: f64 = 10.0;

pub(super) fn configure(cfg: &Config) {
    ENABLED.store(cfg.drawer_enabled, Ordering::Relaxed);
    BLOCK_SWIPE.store(cfg.drawer_block_swipe, Ordering::Relaxed);
    CLOSE_OUTSIDE.store(cfg.drawer_close_outside, Ordering::Relaxed);
    let dir = match cfg.drawer_swipe.as_str() {
        "down" => 1,
        "up" => -1,
        "auto" => AUTO,
        _ => 0,
    };
    SWIPE_DIR.store(dir, Ordering::Relaxed);
}

pub(super) fn set_view_swipe(dir: i32) {
    VIEW_DIR.store(dir, Ordering::Relaxed);
}

fn swipe_dir() -> i32 {
    opening_dir(
        SWIPE_DIR.load(Ordering::Relaxed),
        VIEW_DIR.load(Ordering::Relaxed),
    )
}

fn opening_dir(set: i32, view: i32) -> i32 {
    match set {
        AUTO if view == 1 => -1,
        AUTO => 1,
        other => other,
    }
}

pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub(super) fn is_member(h: isize) -> bool {
    h != 0 && MEMBERS.lock().unwrap().contains(&h)
}

/// Put away: in the drawer and not on screen.
pub(super) fn hidden(h: isize) -> bool {
    is_member(h) && !unsafe { IsWindowVisible(hwnd_from(h)) }.as_bool()
}

fn members() -> Vec<isize> {
    MEMBERS.lock().unwrap().clone()
}

/// Gone, or moved to a workspace by hand: an ordinary window again.
pub(super) fn forget(h: isize) {
    MEMBERS.lock().unwrap().retain(|&w| w != h);
}

/// One `drawer_apps` entry: `match|command|mode`.
#[derive(Debug, PartialEq)]
pub(super) struct App {
    /// An executable name (`*.exe`) or else a window class.
    pub(super) pattern: String,
    pub(super) command: String,
    pub(super) mode: Mode,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub(super) enum Mode {
    /// Caught when it opens, started when the drawer opens without it.
    Demand,
    /// Caught when it opens, never started.
    Capture,
    /// Also started with Astur.
    Startup,
}

pub(super) fn apps(text: &str) -> Vec<App> {
    text.split(";;")
        .filter_map(|entry| {
            let mut parts = entry.split('|').map(str::trim);
            let pattern = parts.next().filter(|p| !p.is_empty())?.to_string();
            let command = parts.next().unwrap_or("").to_string();
            let mode = match parts.next().unwrap_or("") {
                "capture" => Mode::Capture,
                "startup" => Mode::Startup,
                _ => Mode::Demand,
            };
            Some(App {
                pattern,
                command,
                mode,
            })
        })
        .collect()
}

impl App {
    fn takes(&self, exe: &str, class: &str) -> bool {
        if self.pattern.to_ascii_lowercase().ends_with(".exe") {
            rule_field(&self.pattern, exe, false)
        } else {
            rule_field(&self.pattern, class, false)
        }
    }
}

fn exe_and_class(h: isize) -> (String, String) {
    let hwnd = hwnd_from(h);
    let path = unsafe { window_exe(hwnd) }.unwrap_or_default();
    let exe = std::path::Path::new(&path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    (exe, unsafe { window_class(hwnd) })
}

/// Does `h` belong in the drawer: an app of `drawer_apps`, or a window owned
/// by one already there (its dialogs).
pub(super) fn wants(cfg: &Config, h: isize) -> bool {
    if !cfg.drawer_enabled {
        return false;
    }
    let owner = unsafe { GetWindow(hwnd_from(h), GW_OWNER) }.map_or(0, |w| w.0 as isize);
    if is_member(owner) {
        return true;
    }
    let (exe, class) = exe_and_class(h);
    apps(&cfg.drawer_apps).iter().any(|a| a.takes(&exe, &class))
}

/// The panel: `percent` of `area`, centred.
pub(super) fn panel(area: RECT, percent: i32) -> RECT {
    let percent = percent.clamp(30, 100);
    let (w, h) = (area.right - area.left, area.bottom - area.top);
    let (pw, ph) = (w * percent / 100, h * percent / 100);
    let (left, top) = (area.left + (w - pw) / 2, area.top + (h - ph) / 2);
    RECT {
        left,
        top,
        right: left + pw,
        bottom: top + ph,
    }
}

/// `n` windows laid out inside the panel with one of Astur's layouts, `sizes`
/// being their natural ones (mosaic). Scrolling and floating fall back to
/// columns.
pub(super) fn arrange(
    layout: &str,
    area: RECT,
    n: usize,
    inner: i32,
    sizes: &[(i32, i32)],
) -> Vec<RECT> {
    let out = match layout {
        "mosaic" => layout::mosaic_layout(area, sizes, 0, inner),
        "rows" => layout::rows_layout(area, n, 0, inner),
        "grid" => layout::grid_layout(area, n, 0, inner),
        "monocle" => layout::monocle_layout(area, n, 0),
        "dwindle" => layout::dwindle_layout(area, n, 0, inner, &[]),
        "master" | "master_stack" => layout::master_stack(area, n, 0.5, 0, inner),
        _ => layout::columns_layout(area, n, 0, inner),
    };
    if out.len() == n {
        out
    } else {
        layout::columns_layout(area, n, 0, inner)
    }
}

/// Make `h` a drawer window of the workspace it is on.
unsafe fn enrol(mgr: &mut Manager, h: isize) {
    if is_member(h) {
        return;
    }
    MEMBERS.lock().unwrap().push(h);
    unmaximize(h);
    if let Some((mi, wi)) = mgr.locate(h) {
        let ws = &mut mgr.monitors[mi].workspaces[wi];
        if !ws.floating.contains(&h) {
            ws.floating.push(h);
        }
    }
}

/// A maximized window ignores its cell and covers the others.
unsafe fn unmaximize(h: isize) {
    let hwnd = hwnd_from(h);
    if IsWindowVisible(hwnd).as_bool() && IsZoomed(hwnd).as_bool() {
        SUPPRESS.store(true, Ordering::Relaxed);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SUPPRESS.store(false, Ordering::Relaxed);
    }
}

/// Take it off the screen, still tracked.
unsafe fn put_away(h: isize) {
    let hwnd = hwnd_from(h);
    mark_hidden_by_us(h);
    SUPPRESS.store(true, Ordering::Relaxed);
    let _ = ShowWindow(hwnd, SW_HIDE);
    SUPPRESS.store(false, Ordering::Relaxed);
    untop(h);
}

unsafe fn untop(h: isize) {
    let _ = SetWindowPos(
        hwnd_from(h),
        HWND_NOTOPMOST,
        0,
        0,
        0,
        0,
        foreign_swp_flags(SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE, true),
    );
}

/// Exit: nothing Astur raised stays on top.
pub(super) unsafe fn untop_all() {
    if OPEN.load(Ordering::Relaxed) {
        if let Ok(list) = MEMBERS.try_lock().map(|m| m.clone()) {
            list.into_iter().for_each(|h| untop(h));
        }
    }
}

/// Every auto app already open goes in (no second instance), then, with the
/// drawer closed, out of sight.
pub(super) unsafe fn collect(mgr: &mut Manager) {
    if !mgr.cfg.drawer_enabled {
        return;
    }
    let found: Vec<isize> = mgr
        .monitors
        .iter()
        .flat_map(|m| &m.workspaces)
        .flat_map(|ws| ws.windows.iter().copied())
        .filter(|&h| !is_member(h) && wants(&mgr.cfg, h))
        .collect();
    if found.is_empty() {
        return;
    }
    for &h in &found {
        enrol(mgr, h);
        if OPEN.load(Ordering::Relaxed) {
            continue;
        }
        put_away(h);
        refocus(mgr, h);
    }
    for mi in 0..mgr.monitors.len() {
        retile_monitor(mgr, mi);
    }
}

/// No workspace keeps a hidden window focused.
fn refocus(mgr: &mut Manager, gone: isize) {
    for m in &mut mgr.monitors {
        for ws in &mut m.workspaces {
            if ws.focused == gone {
                ws.focused = 0;
                ws.focused = focus_target(ws);
            }
        }
    }
}

/// Start the apps the drawer lacks: all but `capture` ones when it opens, the
/// `startup` ones with Astur.
pub(super) unsafe fn launch_missing(cfg: &Config, startup_only: bool) {
    if !cfg.drawer_enabled {
        return;
    }
    let here: Vec<(String, String)> = members().into_iter().map(exe_and_class).collect();
    for app in apps(&cfg.drawer_apps) {
        let wanted = match app.mode {
            Mode::Capture => false,
            Mode::Startup => true,
            Mode::Demand => !startup_only,
        };
        if wanted && !app.command.is_empty() && !here.iter().any(|(e, c)| app.takes(e, c)) {
            launch(&app.command);
        }
    }
}

fn rects_for(mgr: &Manager, mi: usize, list: &[isize]) -> Vec<(isize, RECT)> {
    let m = &mgr.monitors[mi];
    let area = panel(m.work_area, mgr.cfg.drawer_size);
    // `astur`: the layout of the workspace underneath.
    let layout = match mgr.cfg.drawer_layout.as_str() {
        "astur" => mgr.layout(mi, m.active),
        own => own,
    };
    let sizes = if layout == "mosaic" {
        unsafe { mosaic_sizes(mgr, mi, list) }
    } else {
        Vec::new()
    };
    let cells = arrange(layout, area, list.len(), mgr.cfg.inner_gap, &sizes);
    list.iter().copied().zip(cells).collect()
}

/// Draw it `at` of the way out (1 = in place, a little over = the bounce).
unsafe fn place(shown: &Shown, at: f64) {
    let off = ((1.0 - at) * f64::from(shown.travel)).round() as i32;
    SUPPRESS.store(true, Ordering::Relaxed);
    for &(h, r) in &shown.rects {
        let to = adjust_for_border(hwnd_from(h), rect_offset(r, 0, off));
        let _ = SetWindowPos(
            hwnd_from(h),
            None,
            to.left,
            to.top,
            to.right - to.left,
            to.bottom - to.top,
            foreign_swp_flags(SWP_NOACTIVATE | SWP_NOZORDER, true),
        );
    }
    SUPPRESS.store(false, Ordering::Relaxed);
    let dim = hwnd_from(DIM.load(Ordering::Relaxed));
    let alpha = (f64::from(shown.dim) * at.clamp(0.0, 1.0)).round() as u8;
    let _ = SetLayeredWindowAttributes(dim, COLORREF(0), alpha, LWA_ALPHA);
}

/// What the dim covers with no bar to go under: the workspace, never the whole
/// monitor (a bar takes that for a fullscreen app and drops behind).
fn backdrop(work: RECT, full: RECT) -> RECT {
    let mut r = work;
    if r == full {
        r.bottom -= 1;
    }
    r
}

/// Members on top (under the bar when there is one), the dim just under them.
unsafe fn raise(mgr: &Manager, mi: usize, shown: &Shown) {
    let m = &mgr.monitors[mi];
    let topmost = |h: HWND| GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
    // Under a topmost bar the dim reaches the screen's edges behind it, one
    // pixel short of the monitor (glide_box). A bar that is not topmost would
    // take what goes under it down: then the dim stops at its strip.
    let bar = bar_box(mgr, m).1;
    let (under_bar, a) = if bar != 0 && topmost(hwnd_from(bar)) {
        (hwnd_from(bar), glide_box(m.full, m.work_area))
    } else {
        (HWND_TOPMOST, backdrop(m.work_area, m.full))
    };
    SUPPRESS.store(true, Ordering::Relaxed);
    let dim = hwnd_from(DIM.load(Ordering::Relaxed));
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    // Windows ignores "topmost" for this window unless it is told "not
    // topmost" just before.
    if !topmost(dim) {
        let _ = SetWindowPos(dim, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
        let _ = SetWindowPos(dim, HWND_TOPMOST, 0, 0, 0, 0, flags);
    }
    // Shown and placed in one call, so no frame of it lands over the bar.
    let _ = SetWindowPos(
        dim,
        under_bar,
        a.left,
        a.top,
        a.right - a.left,
        a.bottom - a.top,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
    // Each goes right under the bar, so the first of the list ends on top.
    for &(h, _) in shown.rects.iter().rev() {
        let _ = SetWindowPos(hwnd_from(h), under_bar, 0, 0, 0, 0, flags);
    }
    SUPPRESS.store(false, Ordering::Relaxed);
}

/// Bring the windows onto the focused monitor's workspace and show them, still
/// off screen.
unsafe fn prepare(mgr: &mut Manager) -> bool {
    // Never over a client's workspace view.
    if !mgr.cfg.drawer_enabled
        || OPEN.load(Ordering::Relaxed)
        || mgr.monitors.is_empty()
        || yasb::swipe_captured()
    {
        return false;
    }
    collect(mgr);
    let previous = mgr.focused().2;
    let mi = mgr.focused_mon.min(mgr.monitors.len() - 1);
    let wi = mgr.monitors[mi].active;
    let list: Vec<isize> = members()
        .into_iter()
        .filter(|&h| IsWindow(hwnd_from(h)).as_bool() && !IsIconic(hwnd_from(h)).as_bool())
        .collect();
    for &h in &list {
        match mgr.locate(h) {
            Some(at) if at != (mi, wi) => {
                let old = &mut mgr.monitors[at.0].workspaces[at.1];
                old.windows.retain(|&w| w != h);
                old.floating.retain(|&w| w != h);
                let ws = &mut mgr.monitors[mi].workspaces[wi];
                ws.windows.push(h);
                ws.floating.push(h);
            }
            _ => {}
        }
    }
    let m = &mgr.monitors[mi];
    let rects = rects_for(mgr, mi, &list);
    let area = panel(m.work_area, mgr.cfg.drawer_size);
    let from_top = swipe_dir() > 0;
    let shown = Shown {
        monitor: m.hmon,
        travel: if from_top {
            m.full.top - area.bottom
        } else {
            m.full.bottom - area.top
        },
        dim: (mgr.cfg.drawer_dim.clamp(0, 90) * 255 / 100) as u8,
        rects,
        at: 0.0,
        previous,
    };
    OPEN.store(true, Ordering::Relaxed);
    place(&shown, 0.0);
    SUPPRESS.store(true, Ordering::Relaxed);
    for &(h, _) in &shown.rects {
        unmark_hidden_by_us(h);
        let _ = ShowWindow(hwnd_from(h), SW_SHOWNA);
    }
    SUPPRESS.store(false, Ordering::Relaxed);
    for &(h, _) in &shown.rects {
        unmaximize(h);
    }
    place(&shown, 0.0);
    raise(mgr, mi, &shown);
    *SHOWN.lock().unwrap() = Some(shown);
    true
}

/// Slide from where it is drawn to in place (`open`) or away, with the
/// bounce of a released swipe.
unsafe fn settle(open: bool) {
    let Some(mut shown) = SHOWN.lock().unwrap().take() else {
        return;
    };
    let from = shown.at;
    let over = BOUNCE_PX / f64::from(shown.travel.unsigned_abs().max(1));
    let start = Instant::now();
    loop {
        let t = (start.elapsed().as_secs_f64() * 1000.0 / SLIDE_MS).min(1.0);
        let at = swipe_settle(from, open, over, t);
        place(&shown, at);
        if t >= 1.0 {
            break;
        }
        if DwmFlush().is_err() {
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
    }
    shown.at = if open { 1.0 } else { 0.0 };
    *SHOWN.lock().unwrap() = Some(shown);
}

/// The slide is over: focus the first window.
unsafe fn arrived(mgr: &mut Manager) {
    let first = SHOWN
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|s| s.rects.first().map(|&(h, _)| h));
    if let Some(h) = first {
        if let Some((mi, wi)) = mgr.locate(h) {
            mgr.monitors[mi].workspaces[wi].focused = h;
            focus_window(h);
        }
    }
    launch_missing(&mgr.cfg, false);
}

/// The windows leave the screen and the dim with them.
unsafe fn gone(mgr: &mut Manager, restore_focus: bool) {
    let Some(shown) = SHOWN.lock().unwrap().take() else {
        return;
    };
    OPEN.store(false, Ordering::Relaxed);
    for &(h, _) in &shown.rects {
        if is_member(h) {
            put_away(h);
        }
    }
    let _ = ShowWindow(hwnd_from(DIM.load(Ordering::Relaxed)), SW_HIDE);
    for &(h, _) in &shown.rects {
        if is_member(h) {
            refocus(mgr, h);
        }
    }
    let back = shown.previous;
    if restore_focus && back != 0 && !is_member(back) && IsWindowVisible(hwnd_from(back)).as_bool()
    {
        if let Some((mi, wi)) = mgr.locate(back) {
            mgr.monitors[mi].workspaces[wi].focused = back;
            focus_window(back);
        }
    }
}

pub(super) unsafe fn open(mgr: &mut Manager) {
    if prepare(mgr) {
        settle(true);
        arrived(mgr);
    }
}

/// `animate` off: before a switch or a change of screens, at once.
pub(super) unsafe fn close(mgr: &mut Manager, animate: bool) {
    if !OPEN.load(Ordering::Relaxed) {
        return;
    }
    if animate {
        settle(false);
    }
    gone(mgr, animate);
}

pub(super) unsafe fn toggle(mgr: &mut Manager) {
    if OPEN.load(Ordering::Relaxed) {
        close(mgr, true);
    } else {
        open(mgr);
    }
}

/// The fingers moved `percent` of the way of an opening or closing swipe.
pub(super) unsafe fn drag(mgr: &mut Manager, opening: bool, percent: u8) {
    if opening && !OPEN.load(Ordering::Relaxed) && !prepare(mgr) {
        return;
    }
    if let Some(shown) = SHOWN.lock().unwrap().as_mut() {
        let p = f64::from(percent.min(100)) / 100.0;
        shown.at = if opening { p } else { 1.0 - p };
        place(shown, shown.at);
    }
}

pub(super) unsafe fn release(mgr: &mut Manager, opening: bool, commit: bool) {
    if !OPEN.load(Ordering::Relaxed) {
        // A flick shorter than one step.
        if opening && commit {
            open(mgr);
        }
        return;
    }
    let stays = opening == commit;
    settle(stays);
    if stays {
        if opening {
            arrived(mgr);
        }
    } else {
        gone(mgr, true);
    }
}

/// Lay the open drawer out again after its windows changed.
unsafe fn relayout(mgr: &mut Manager) {
    if !OPEN.load(Ordering::Relaxed) {
        return;
    }
    let Some(mut shown) = SHOWN.lock().unwrap().take() else {
        return;
    };
    let Some(mi) = mgr.mon_by_hmon(shown.monitor) else {
        *SHOWN.lock().unwrap() = Some(shown);
        return;
    };
    let list: Vec<isize> = members()
        .into_iter()
        .filter(|&h| IsWindow(hwnd_from(h)).as_bool() && !IsIconic(hwnd_from(h)).as_bool())
        .collect();
    for &h in &list {
        unmaximize(h);
    }
    let to = rects_for(mgr, mi, &list);
    // Each glides from where it was, like a retile.
    let from: Vec<RECT> = to
        .iter()
        .map(|&(h, r)| {
            let old = shown.rects.iter().find(|&&(w, _)| w == h).map(|&(_, r)| r);
            old.or_else(|| frame_bounds(hwnd_from(h))).unwrap_or(r)
        })
        .collect();
    shown.at = 1.0;
    shown.rects = to.clone();
    raise(mgr, mi, &shown);
    let ms = f64::from(mgr.cfg.animation_ms);
    let start = Instant::now();
    let animate = mgr.cfg.animations && ms > 0.0;
    loop {
        let t = start.elapsed().as_secs_f64() * 1000.0 / ms;
        if !animate || t >= 1.0 {
            break;
        }
        let k = ease_in_out_cubic(t);
        for ((now, &(_, end)), begin) in shown.rects.iter_mut().zip(&to).zip(&from) {
            let mix = |a: i32, b: i32| a + (f64::from(b - a) * k).round() as i32;
            now.1 = RECT {
                left: mix(begin.left, end.left),
                top: mix(begin.top, end.top),
                right: mix(begin.right, end.right),
                bottom: mix(begin.bottom, end.bottom),
            };
        }
        place(&shown, 1.0);
        if DwmFlush().is_err() {
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
    }
    shown.rects = to;
    place(&shown, 1.0);
    *SHOWN.lock().unwrap() = Some(shown);
}

/// A new window of a drawer app, already tracked on a workspace.
pub(super) unsafe fn adopt(mgr: &mut Manager, h: isize) {
    enrol(mgr, h);
    if OPEN.load(Ordering::Relaxed) {
        unmark_hidden_by_us(h);
        let _ = ShowWindow(hwnd_from(h), SW_SHOWNA);
        relayout(mgr);
        focus_window(h);
    } else {
        put_away(h);
        refocus(mgr, h);
    }
}

/// Tracked and hidden because Astur put it away: its own HIDE event is no
/// sign the app closed it.
pub(super) fn hidden_by_drawer(h: isize) -> bool {
    is_member(h) && was_hidden_by_us(h)
}

/// A drawer window closed or hid itself.
pub(super) unsafe fn left(mgr: &mut Manager, h: isize) {
    if !is_member(h) {
        return;
    }
    forget(h);
    relayout(mgr);
}

/// The single shortcut: the focused window into the drawer, or out of it onto
/// the workspace.
pub(super) unsafe fn send(mgr: &mut Manager, h: isize) {
    if !mgr.cfg.drawer_enabled || mgr.locate(h).is_none() {
        return;
    }
    if is_member(h) {
        take_out(mgr, h);
    } else {
        put_in(mgr, h);
    }
}

pub(super) unsafe fn put_in(mgr: &mut Manager, h: isize) {
    if !mgr.cfg.drawer_enabled || is_member(h) || mgr.locate(h).is_none() {
        return;
    }
    enrol(mgr, h);
    if OPEN.load(Ordering::Relaxed) {
        relayout(mgr);
    } else {
        put_away(h);
        refocus(mgr, h);
        for mi in 0..mgr.monitors.len() {
            retile_monitor(mgr, mi);
        }
        let next = mgr.focused().2;
        if next != 0 {
            focus_window(next);
        }
    }
}

pub(super) unsafe fn take_out(mgr: &mut Manager, h: isize) {
    if !is_member(h) {
        return;
    }
    forget(h);
    if let Some(shown) = SHOWN.lock().unwrap().as_mut() {
        shown.rects.retain(|&(w, _)| w != h);
    }
    // It lands on the workspace underneath: the drawer closes first.
    close(mgr, true);
    let mi = mgr.focused_mon.min(mgr.monitors.len() - 1);
    let wi = mgr.monitors[mi].active;
    if let Some(at) = mgr.locate(h) {
        if at != (mi, wi) {
            mgr.move_window(h, mi, wi, None);
        }
    }
    if let Some((mi, wi)) = mgr.locate(h) {
        let hwnd = hwnd_from(h);
        let ws = &mut mgr.monitors[mi].workspaces[wi];
        if !should_float(hwnd, match_window_rule(hwnd)) {
            ws.floating.retain(|&w| w != h);
        }
        ws.focused = h;
        unmark_hidden_by_us(h);
        untop(h);
        SUPPRESS.store(true, Ordering::Relaxed);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        SUPPRESS.store(false, Ordering::Relaxed);
        retile_monitor(mgr, mi);
        focus_window(h);
    }
}

/// Something else took the foreground while it is open: Alt+Tab, the taskbar.
pub(super) unsafe fn focused_elsewhere(mgr: &mut Manager, h: isize) {
    let hwnd = hwnd_from(h);
    let owner = GetWindow(hwnd, GW_OWNER).map_or(0, |w| w.0 as isize);
    if OPEN.load(Ordering::Relaxed)
        && !is_member(h)
        && !is_member(owner)
        && GetForegroundWindow() == hwnd
    {
        close(mgr, false);
        focus_window(h);
    }
}

/// Turned off: every window it held is an ordinary one again.
pub(super) unsafe fn disband(mgr: &mut Manager) {
    close(mgr, false);
    for h in members() {
        forget(h);
        unmark_hidden_by_us(h);
        if let Some((mi, wi)) = mgr.locate(h) {
            let hwnd = hwnd_from(h);
            if !should_float(hwnd, match_window_rule(hwnd)) {
                mgr.monitors[mi].workspaces[wi].floating.retain(|&w| w != h);
            }
            if wi == mgr.monitors[mi].active {
                let _ = ShowWindow(hwnd, SW_SHOWNA);
            }
        }
    }
    for mi in 0..mgr.monitors.len() {
        retile_monitor(mgr, mi);
    }
}

/// Whether the touchpad's event is the drawer's (or swallowed by it). Decided
/// as a swipe starts, so its end follows it.
pub(super) fn take_swipe(event: &touchpad::Event) -> bool {
    match *event {
        touchpad::Event::Start(_) => {
            let ours = OPEN.load(Ordering::Relaxed) && BLOCK_SWIPE.load(Ordering::Relaxed);
            HORIZONTAL.store(ours, Ordering::Relaxed);
            ours
        }
        touchpad::Event::End(_) => HORIZONTAL.swap(false, Ordering::Relaxed),
        touchpad::Event::VerticalMove(dir, percent) => {
            let mut whose = VERTICAL.load(Ordering::Relaxed);
            if whose == UNDECIDED {
                whose = owner(
                    ENABLED.load(Ordering::Relaxed),
                    swipe_dir(),
                    OPEN.load(Ordering::Relaxed),
                    yasb::swipe_captured(),
                    dir,
                );
                VERTICAL.store(whose, Ordering::Relaxed);
            }
            if whose == OPENING || whose == CLOSING {
                push_cmd(Cmd::DrawerDrag(whose == OPENING, percent));
            }
            whose != NOT_OURS
        }
        touchpad::Event::Vertical(_) | touchpad::Event::VerticalCancel(_) => {
            let commit = matches!(event, touchpad::Event::Vertical(_));
            let whose = VERTICAL.swap(UNDECIDED, Ordering::Relaxed);
            if whose == OPENING || whose == CLOSING {
                push_cmd(Cmd::DrawerRelease(whose == OPENING, commit));
            }
            whose != UNDECIDED && whose != NOT_OURS
        }
    }
}

/// An open drawer takes both directions (only the opposite one closes it).
/// Closed, it takes its own, unless a client's view is up and reads swipes.
fn owner(enabled: bool, ours: i32, open: bool, view: bool, dir: i32) -> u8 {
    if !enabled || ours == 0 {
        NOT_OURS
    } else if open {
        if dir == -ours {
            CLOSING
        } else {
            IGNORED
        }
    } else if dir == ours && !view {
        OPENING
    } else {
        NOT_OURS
    }
}

unsafe extern "system" fn dim_wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            if CLOSE_OUTSIDE.load(Ordering::Relaxed) {
                push_cmd(Cmd::DrawerClose);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // Alt+F4 or a script must not destroy it.
        WM_CLOSE => LRESULT(0),
        _ => DefWindowProcW(h, msg, w, l),
    }
}

/// Owns the dim window and pumps its messages.
pub(super) fn dim_thread() {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let class = w!("astur_drawer");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(dim_wndproc),
            hInstance: module.into(),
            lpszClassName: class,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            HINSTANCE(module.0),
            None,
        ) else {
            return;
        };
        DIM.store(hwnd.0 as isize, Ordering::Relaxed);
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
    fn apps_read_their_match_command_and_mode() {
        let list = apps(
            "Discord.exe|C:\\d\\Discord.exe ;; CASCADIA*|wt.exe|startup;; x.exe||capture ;; |y",
        );
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].mode, Mode::Demand);
        assert_eq!(list[1].mode, Mode::Startup);
        assert_eq!(list[2].mode, Mode::Capture);
        assert!(list[0].takes("discord.exe", "Chrome_WidgetWin_1"));
        assert!(list[1].takes("WindowsTerminal.exe", "CASCADIA_HOSTING_WINDOW_CLASS"));
        assert!(!list[2].takes("y.exe", "x.exe"));
    }

    #[test]
    fn the_panel_is_centred_and_holds_every_window() {
        let p = panel(r(0, 100, 1000, 900), 80);
        assert_eq!(p, r(100, 180, 900, 820));
        for layout in [
            "columns",
            "rows",
            "grid",
            "monocle",
            "dwindle",
            "master_stack",
            "mosaic",
        ] {
            let sizes = [(600, 400); 3];
            for cell in arrange(layout, p, 3, 10, &sizes) {
                assert!(cell.left >= p.left && cell.right <= p.right, "{layout}");
                assert!(cell.top >= p.top && cell.bottom <= p.bottom, "{layout}");
            }
            assert_eq!(arrange(layout, p, 3, 10, &sizes).len(), 3, "{layout}");
        }
    }

    #[test]
    fn a_vertical_swipe_goes_to_the_drawer_or_the_view() {
        // Drawer on "down".
        assert_eq!(owner(true, 1, false, false, 1), OPENING);
        assert_eq!(owner(true, 1, false, false, -1), NOT_OURS);
        assert_eq!(owner(true, 1, false, true, 1), NOT_OURS, "the view is up");
        assert_eq!(owner(true, 1, true, false, -1), CLOSING);
        assert_eq!(owner(true, 1, true, false, 1), IGNORED);
        assert_eq!(owner(true, 0, false, false, 1), NOT_OURS);
        assert_eq!(owner(false, 1, false, false, 1), NOT_OURS);
    }

    #[test]
    fn the_backdrop_never_takes_the_whole_monitor() {
        let full = r(0, 0, 1000, 900);
        assert_eq!(backdrop(r(90, 0, 1000, 900), full), r(90, 0, 1000, 900));
        assert_eq!(backdrop(full, full), r(0, 0, 1000, 899));
    }

    #[test]
    fn auto_is_the_other_way_than_the_view() {
        assert_eq!(opening_dir(AUTO, 1), -1, "view down, drawer up");
        assert_eq!(opening_dir(AUTO, -1), 1);
        assert_eq!(opening_dir(AUTO, 0), 1, "not told");
        assert_eq!(opening_dir(-1, -1), -1, "a set way stays");
    }
}
