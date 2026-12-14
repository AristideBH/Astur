//! The drawer (`drawer_enabled`): a few windows kept aside, shown together over
//! the active workspace in a padded panel, the rest dimmed.
//!
//! A drawer window is an ordinary floating window of some workspace. Put away,
//! it is hidden like the old scratchpad (`hidden`), so focus picks, the bar,
//! exit restore and crash rescue already treat it right.
//!
//! Open, the drawer behaves as a workspace of its own (`Board`): the same
//! layouts, focus and move keys, mouse drop and resize, and layout shortcut.

use super::*;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use windows::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH, HBRUSH};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_NOTOPMOST, MA_NOACTIVATE, SW_SHOWNOACTIVATE, WM_MOUSEACTIVATE, WM_WINDOWPOSCHANGED,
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
const STRETCHING: u8 = 3;
const NOT_OURS: u8 = 4;
static VERTICAL: AtomicU8 = AtomicU8::new(UNDECIDED);
static HORIZONTAL: AtomicBool = AtomicBool::new(false);

static BLUR: AtomicBool = AtomicBool::new(false);

/// The blurred screen the dim paints (`drawer_blur`), 0 = plain black.
static BACKDROP: Mutex<isize> = Mutex::new(0);

static DIM: AtomicIsize = AtomicIsize::new(0);
/// The row of pixels the dim leaves free (a window covering the whole monitor
/// is a fullscreen app to a bar), dimmed by a second window.
static DIM_EDGE: AtomicIsize = AtomicIsize::new(0);
static MEMBERS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// The drawer on screen. Manager thread only.
struct Shown {
    monitor: isize,
    /// This monitor and the others, to park a strip column that is off screen.
    full: RECT,
    others: Vec<RECT>,
    strip: bool,
    /// Raw layout rects, the focus last on top.
    rects: Vec<(isize, RECT)>,
    /// From its place to just off the screen; negative comes from the top.
    travel: i32,
    /// Where the way out is short, the windows fade over it too.
    fade: Vec<Faded>,
    dim: u8,
    /// How far out it is drawn, 0 = away, 1 = in place.
    at: f64,
    /// Focused before it opened.
    previous: isize,
}
static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

/// A window's own opacity, to be given back once it is away or in place.
#[derive(Clone, Copy)]
struct Faded {
    window: isize,
    alpha: u8,
    /// It was not layered: the style goes again.
    added: bool,
}

/// None for a window that draws its own transparency: it is left as it is.
unsafe fn faded(h: isize) -> Option<Faded> {
    let hwnd = hwnd_from(h);
    let added = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0 == 0;
    let (mut alpha, mut flags) = (255u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
    if !added {
        GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).ok()?;
        if flags.0 & LWA_ALPHA.0 == 0 {
            return None;
        }
    }
    Some(Faded {
        window: h,
        alpha,
        added,
    })
}

/// `share` of the window's own opacity; 1 puts it back as it was.
unsafe fn fade_to(f: Faded, share: f64) {
    let hwnd = hwnd_from(f.window);
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    let whole = share >= 1.0;
    if f.added && !whole && ex & WS_EX_LAYERED.0 == 0 {
        SetWindowLongW(hwnd, GWL_EXSTYLE, (ex | WS_EX_LAYERED.0) as i32);
    }
    let alpha = (f64::from(f.alpha) * share.clamp(0.0, 1.0)).round() as u8;
    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    if f.added && whole && ex & WS_EX_LAYERED.0 != 0 {
        SetWindowLongW(hwnd, GWL_EXSTYLE, (ex & !WS_EX_LAYERED.0) as i32);
    }
}

/// What the drawer keeps between two openings, as a workspace does. Lives in
/// the Manager.
pub(super) struct Board {
    /// Order, focus, dwindle splits and scrolling columns of its windows.
    ws: Workspace,
    /// Chosen with the layout shortcut; None = `drawer_layout`, else `layout`.
    pub(super) layout: Option<&'static str>,
    /// The master layout's own ratio, once resized.
    ratio: Option<f32>,
}

impl Default for Board {
    fn default() -> Self {
        Board {
            ws: Workspace::new(),
            layout: None,
            ratio: None,
        }
    }
}

/// The state.conf line of the chosen layout (`remember_layouts`).
pub(super) fn state_line(board: &Board) -> String {
    board
        .layout
        .map_or_else(String::new, |l| format!("drawer_layout={l}\n"))
}

pub(super) fn restore(board: &mut Board, state: &str) {
    board.layout = state
        .lines()
        .find_map(|l| l.strip_prefix("drawer_layout="))
        .and_then(|name| known(name.trim()));
}

fn known(name: &str) -> Option<&'static str> {
    let name = if name == "master_stack" {
        "master"
    } else {
        name
    };
    config::LAYOUTS.iter().copied().find(|l| *l == name)
}

/// The layout in use: the shortcut's choice, else the configured one. A panel
/// has no floating layout.
fn pick_layout(chosen: Option<&'static str>, own: &str, default: &str) -> &'static str {
    chosen
        .into_iter()
        .chain(known(own))
        .chain(known(default))
        .find(|&l| l != "floating")
        .unwrap_or("dwindle")
}

fn layout_name(mgr: &Manager) -> &'static str {
    pick_layout(mgr.drawer.layout, &mgr.cfg.drawer_layout, &mgr.cfg.layout)
}

/// What the layout shortcut steps through: the workspaces' list, no floating.
fn cycle(list: &[String]) -> Vec<String> {
    config::cycle_list(list)
        .into_iter()
        .filter(|&l| l != "floating")
        .map(String::from)
        .collect()
}

const SLIDE_MS: f64 = 260.0;
const BOUNCE_PX: f64 = 10.0;

pub(super) fn configure(cfg: &Config) {
    ENABLED.store(cfg.drawer_enabled, Ordering::Relaxed);
    BLOCK_SWIPE.store(cfg.drawer_block_swipe, Ordering::Relaxed);
    CLOSE_OUTSIDE.store(cfg.drawer_close_outside, Ordering::Relaxed);
    BLUR.store(cfg.drawer_blur, Ordering::Relaxed);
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

/// Button presses counted, releases too: an even number apart, never equal to
/// an older press.
static PRESS: AtomicU32 = AtomicU32::new(0);
/// The press that went down on a drawer window.
static PRESS_FROM: AtomicU32 = AtomicU32::new(u32::MAX);

/// From the mouse hook: atomics only. A press while the drawer is open is
/// handed to the manager, which may look what it went down on.
pub(super) fn button(down: bool, pt: POINT) {
    let press = PRESS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if down && OPEN.load(Ordering::Relaxed) {
        push_cmd(Cmd::DrawerPress(pt.x, pt.y, press));
    }
}

pub(super) unsafe fn pressed(x: i32, y: i32, press: u32) {
    let at = WindowFromPoint(POINT { x, y });
    if !at.0.is_null() && is_member(GetAncestor(at, GA_ROOT).0 as isize) {
        PRESS_FROM.store(press, Ordering::Relaxed);
    }
}

/// The button now held went down on a drawer window, closed since or not.
pub(super) fn drag_from() -> bool {
    PRESS_FROM.load(Ordering::Relaxed) == PRESS.load(Ordering::Relaxed)
        && unsafe { vk_down(VK_LBUTTON) || vk_down(VK_RBUTTON) }
}

pub(super) fn open_now() -> bool {
    OPEN.load(Ordering::Relaxed)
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

/// Members that are the window of an `own` app's start.
static OWN: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// Gone, or moved to a workspace by hand: an ordinary window again.
pub(super) fn forget(h: isize) {
    OWN.lock().unwrap().retain(|&w| w != h);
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
    /// Started like Demand, but only the window that start opens is caught:
    /// the app's other windows stay where they are.
    Own,
}

pub(super) fn apps(text: &str) -> Vec<App> {
    config::drawer_entries(text)
        .map(|(pattern, command, mode)| App {
            pattern: pattern.to_string(),
            command: command.to_string(),
            mode: match mode {
                "capture" => Mode::Capture,
                "startup" => Mode::Startup,
                "own" => Mode::Own,
                _ => Mode::Demand,
            },
        })
        .collect()
}

impl App {
    fn takes(&self, exe: &str, class: &str) -> bool {
        takes(&self.pattern, exe, class)
    }
}

fn takes(pattern: &str, exe: &str, class: &str) -> bool {
    if pattern.to_ascii_lowercase().ends_with(".exe") {
        rule_field(pattern, exe, false)
    } else {
        rule_field(pattern, class, false)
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
    listed(&cfg.drawer_apps, h) || {
        let (exe, class) = exe_and_class(h);
        let launched = LAUNCHED.lock().unwrap();
        own_waits(&apps(&cfg.drawer_apps), &launched, &exe, &class)
    }
}

/// Is a window of `exe` / `class` the one an `own` app's start still owes.
fn own_waits(apps: &[App], launched: &[(String, Instant)], exe: &str, class: &str) -> bool {
    apps.iter().any(|a| {
        a.mode == Mode::Own
            && a.takes(exe, class)
            && launched
                .iter()
                .any(|(p, at)| *p == a.pattern && at.elapsed() < LAUNCH_WAIT)
    })
}

/// Did `h` go to the drawer by itself: a window of an app `drawer_apps`
/// catches, or the one an `own` app's start opened.
pub(super) fn listed(drawer_apps: &str, h: isize) -> bool {
    if OWN.lock().unwrap().contains(&h) {
        return true;
    }
    let (exe, class) = exe_and_class(h);
    apps(drawer_apps)
        .iter()
        .any(|a| a.mode != Mode::Own && a.takes(&exe, &class))
}

/// Every window of the drawer, shown or put away, in its on-screen order;
/// the ones it has not laid out yet come last.
pub(super) fn contents(mgr: &Manager) -> Vec<isize> {
    let mut all: Vec<isize> = mgr.drawer.ws.windows.clone();
    let members = members();
    all.retain(|h| members.contains(h));
    for h in members {
        if !all.contains(&h) {
            all.push(h);
        }
    }
    all
}

/// The monitor the drawer is on, 0 while it is closed.
pub(super) fn open_on() -> isize {
    if !OPEN.load(Ordering::Relaxed) {
        return 0;
    }
    SHOWN.lock().unwrap().as_ref().map_or(0, |s| s.monitor)
}

/// The panel: `area` less `pad` px on every side, never more than a third.
pub(super) fn panel(area: RECT, pad: i32) -> RECT {
    let px = pad.clamp(0, (area.right - area.left) / 3);
    let py = pad.clamp(0, (area.bottom - area.top) / 3);
    RECT {
        left: area.left + px,
        top: area.top + py,
        right: area.right - px,
        bottom: area.bottom - py,
    }
}

/// `n` windows laid out inside the panel with one of the tiled layouts,
/// `sizes` being their natural ones (mosaic).
pub(super) fn arrange(
    layout: &str,
    area: RECT,
    n: usize,
    inner: i32,
    sizes: &[(i32, i32)],
    splits: &[f32],
    ratio: f32,
) -> Vec<RECT> {
    let out = match layout {
        "mosaic" => layout::mosaic_layout(area, sizes, 0, inner),
        "rows" => layout::rows_layout(area, n, 0, inner),
        "grid" => layout::grid_layout(area, n, 0, inner),
        "monocle" => layout::monocle_layout(area, n, 0),
        "dwindle" => layout::dwindle_layout(area, n, 0, inner, splits),
        "master" => layout::master_stack(area, n, ratio, 0, inner),
        _ => layout::columns_layout(area, n, 0, inner),
    };
    if out.len() == n {
        out
    } else {
        layout::columns_layout(area, n, 0, inner)
    }
}

unsafe fn panel_of(mgr: &Manager, mi: usize) -> RECT {
    let m = &mgr.monitors[mi];
    panel(
        m.work_area,
        dpi_px(mgr.cfg.drawer_padding, monitor_dpi(m.hmon)),
    )
}

/// The strip geometry of the panel: (area, no outer gap, peek).
unsafe fn strip_area(mgr: &Manager, mi: usize) -> (RECT, i32, i32) {
    let peek = dpi_px(mgr.cfg.scroll_peek, monitor_dpi(mgr.monitors[mi].hmon));
    (panel_of(mgr, mi), 0, peek)
}

fn ratio(mgr: &Manager) -> f32 {
    mgr.drawer.ratio.unwrap_or(mgr.cfg.master_ratio)
}

/// Each drawer window and its raw layout rect, in the drawer's order.
unsafe fn layout_rects(mgr: &Manager, mi: usize) -> Vec<(isize, RECT)> {
    let ws = &mgr.drawer.ws;
    let tiled = tiled_windows(ws);
    if tiled.is_empty() {
        return Vec::new();
    }
    let name = layout_name(mgr);
    let rects = if config::is_strip(name) {
        strip_rects(
            &ws.strip,
            &tiled,
            ws.focused,
            strip_area(mgr, mi),
            &mgr.cfg,
            0,
            config::strip_vertical(name),
        )
    } else {
        let sizes = if name == "mosaic" {
            mosaic_sizes(mgr, mi, &tiled)
        } else {
            Vec::new()
        };
        arrange(
            name,
            panel_of(mgr, mi),
            tiled.len(),
            mgr.cfg.inner_gap,
            &sizes,
            &ws.splits,
            ratio(mgr),
        )
    };
    if rects.len() < tiled.len() {
        return Vec::new();
    }
    tiled.into_iter().zip(rects).collect()
}

/// Bring the board's windows in line with the members: gone ones out, new ones
/// in where the layout would put them.
unsafe fn sync(mgr: &mut Manager, mi: usize) {
    let list = members();
    let gone: Vec<isize> = mgr
        .drawer
        .ws
        .windows
        .iter()
        .copied()
        .filter(|h| !list.contains(h))
        .collect();
    for h in gone {
        mgr.drawer.ws.windows.retain(|&w| w != h);
        mgr.drawer.ws.strip.forget(h);
    }
    for h in list {
        if mgr.drawer.ws.windows.contains(&h) {
            continue;
        }
        natural_note(mgr, h);
        let name = layout_name(mgr);
        let tiled = tiled_windows(&mgr.drawer.ws);
        if config::is_strip(name) {
            let after = mgr.drawer.ws.focused;
            mgr.drawer.ws.insert_column(&tiled, after, h);
        } else if name == "mosaic" {
            let i = mosaic_insert(
                panel_of(mgr, mi),
                &mosaic_sizes(mgr, mi, &tiled),
                natural_px(mgr, mi, h),
                0,
                mgr.cfg.inner_gap,
            );
            let at = tiled
                .get(i)
                .and_then(|t| mgr.drawer.ws.windows.iter().position(|w| w == t))
                .unwrap_or(mgr.drawer.ws.windows.len());
            mgr.drawer.ws.windows.insert(at, h);
        } else {
            mgr.drawer.ws.windows.push(h);
        }
    }
    if !tiled_windows(&mgr.drawer.ws).contains(&mgr.drawer.ws.focused) {
        mgr.drawer.ws.focused = tiled_windows(&mgr.drawer.ws).first().copied().unwrap_or(0);
    }
}

/// Scroll the drawer's strip to its focused column, per `scroll_center`.
unsafe fn scroll(mgr: &mut Manager, mi: usize, snap: bool) {
    let name = layout_name(mgr);
    if !config::is_strip(name) {
        return;
    }
    let tiled = tiled_windows(&mgr.drawer.ws);
    let area = strip_area(mgr, mi);
    if let Some(offset) = strip_show_offset(
        &mgr.drawer.ws.strip,
        &tiled,
        mgr.drawer.ws.focused,
        area,
        &mgr.cfg,
        center_mode(&mgr.cfg.scroll_center),
        config::strip_vertical(name),
        snap,
    ) {
        mgr.drawer.ws.strip.offset = offset;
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
        .filter(|&h| !is_member(h) && listed(&mgr.cfg.drawer_apps, h))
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
            Mode::Demand | Mode::Own => !startup_only,
        };
        if wanted && !app.command.is_empty() && !here.iter().any(|(e, c)| app.takes(e, c)) {
            LAUNCHED
                .lock()
                .unwrap()
                .push((app.pattern.clone(), Instant::now()));
            launch(&app.command);
        }
    }
}

/// Draw it `at` of the way out (1 = in place, a little over = the bounce).
/// `park` sends a strip column that is off this monitor out of every monitor.
unsafe fn place(shown: &Shown, at: f64, park: bool) {
    let off = ((1.0 - at) * f64::from(shown.travel)).round() as i32;
    let mut all = shown.others.clone();
    all.push(shown.full);
    SUPPRESS.store(true, Ordering::Relaxed);
    for &(h, r) in &shown.rects {
        let parked = park && shown.strip && classify(r, shown.full, &shown.others) == Vis::Park;
        let to = if parked {
            park_rect(adjust_for_border(hwnd_from(h), r), shown.full, &all)
        } else {
            adjust_for_border(hwnd_from(h), rect_offset(r, 0, off))
        };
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
    let fade = at.clamp(0.0, 1.0);
    for &f in &shown.fade {
        if is_member(f.window) {
            fade_to(f, fade);
        }
    }
    let alpha = (f64::from(shown.dim) * fade).round() as u8;
    // Blurred, the picture is darkened already and the window only fades.
    // The row under the edge window is darkened like the picture.
    let (main, alpha) = if *BACKDROP.lock().unwrap() != 0 {
        let edge = (f64::from(shown.dim.min(BLUR_DIM_MAX)) * fade).round() as u8;
        ((255.0 * fade).round() as u8, edge)
    } else {
        (alpha, alpha)
    };
    let dim = hwnd_from(DIM.load(Ordering::Relaxed));
    let _ = SetLayeredWindowAttributes(dim, COLORREF(0), main, LWA_ALPHA);
    let edge = hwnd_from(DIM_EDGE.load(Ordering::Relaxed));
    let _ = SetLayeredWindowAttributes(edge, COLORREF(0), alpha, LWA_ALPHA);
}

/// The dim is shrunk this much before it is blurred: cheaper, and softer.
const BLUR_SHRINK: usize = 8;
const BLUR_RADIUS: usize = 3;
/// A blurred backdrop is darkened by half at most: more leaves it black.
const BLUR_DIM_MAX: u8 = 128;

/// Soften `px` (`w` x `h`, 0RGB) and keep `keep`/255 of its light: the screen
/// shrunk, box-blurred three times, and stretched back.
fn soften(px: &mut [u32], w: usize, h: usize, keep: u32) {
    if w == 0 || h == 0 || px.len() < w * h {
        return;
    }
    let (sw, sh) = (w.div_ceil(BLUR_SHRINK), h.div_ceil(BLUR_SHRINK));
    let split = |p: u32| [p & 0xFF, (p >> 8) & 0xFF, (p >> 16) & 0xFF];
    let mut small = vec![[0u32; 3]; sw * sh];
    for (i, out) in small.iter_mut().enumerate() {
        let (x0, y0) = (i % sw * BLUR_SHRINK, i / sw * BLUR_SHRINK);
        let (mut sum, mut n) = ([0u32; 3], 0);
        for y in y0..(y0 + BLUR_SHRINK).min(h) {
            for &p in &px[y * w + x0..y * w + (x0 + BLUR_SHRINK).min(w)] {
                let c = split(p);
                sum = [sum[0] + c[0], sum[1] + c[1], sum[2] + c[2]];
                n += 1;
            }
        }
        *out = sum.map(|v| v / n);
    }
    let mut back = small.clone();
    for _ in 0..3 {
        box_blur(&small, &mut back, sw, sh, (1, sw));
        box_blur(&back, &mut small, sh, sw, (sw, 1));
    }
    // Bilinear, in 1/256ths, each sample at its block's middle.
    let at = |v: usize, len: usize| {
        let f = ((v * 256 + 128) / BLUR_SHRINK).saturating_sub(128);
        let i = (f / 256).min(len - 1);
        (i, (i + 1).min(len - 1), (f % 256) as u32)
    };
    let mix =
        |a: [u32; 3], b: [u32; 3], t: u32| [0, 1, 2].map(|c| (a[c] * (256 - t) + b[c] * t) >> 8);
    let columns: Vec<_> = (0..w).map(|x| at(x, sw)).collect();
    for y in 0..h {
        let (y0, y1, ty) = at(y, sh);
        let row: Vec<[u32; 3]> = (0..sw)
            .map(|x| mix(small[y0 * sw + x], small[y1 * sw + x], ty))
            .collect();
        for (out, &(x0, x1, tx)) in px[y * w..(y + 1) * w].iter_mut().zip(&columns) {
            let c = mix(row[x0], row[x1], tx).map(|v| v * keep / 255);
            *out = c[0] | (c[1] << 8) | (c[2] << 16);
        }
    }
}

/// One box-blur pass along `lines` of `len` samples; `step` and `stride` are
/// the distance between two samples and between two lines.
fn box_blur(
    from: &[[u32; 3]],
    to: &mut [[u32; 3]],
    len: usize,
    lines: usize,
    (step, stride): (usize, usize),
) {
    for line in 0..lines {
        for i in 0..len {
            let (a, b) = (
                i.saturating_sub(BLUR_RADIUS),
                (i + BLUR_RADIUS).min(len - 1),
            );
            let mut sum = [0u32; 3];
            for j in a..=b {
                let c = from[line * stride + j * step];
                sum = [sum[0] + c[0], sum[1] + c[1], sum[2] + c[2]];
            }
            let n = (b - a + 1) as u32;
            to[line * stride + i * step] = sum.map(|v| v / n);
        }
    }
}

/// The screen over `area`, blurred and darkened by the dim's `alpha`, as a
/// bitmap. Taken before the drawer shows anything there.
unsafe fn blurred(area: RECT, alpha: u8) -> Option<HBITMAP> {
    let (w, h) = (area.right - area.left, area.bottom - area.top);
    if w <= 0 || h <= 0 {
        return None;
    }
    let screen = GetDC(None);
    let memory = CreateCompatibleDC(screen);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: core::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = core::ptr::null_mut::<c_void>();
    let made = CreateDIBSection(
        screen,
        &info,
        DIB_RGB_COLORS,
        &mut bits,
        HANDLE::default(),
        0,
    );
    let mut out = None;
    if let Ok(bitmap) = made {
        let old = SelectObject(memory, HGDIOBJ(bitmap.0));
        let copied = BitBlt(
            memory,
            0,
            0,
            w,
            h,
            screen,
            area.left,
            area.top,
            SRCCOPY | CAPTUREBLT,
        )
        .is_ok();
        SelectObject(memory, old);
        let _ = GdiFlush();
        if copied && !bits.is_null() {
            let (w, h) = (w as usize, h as usize);
            let px = core::slice::from_raw_parts_mut(bits.cast::<u32>(), w * h);
            soften(px, w, h, 255 - u32::from(alpha.min(BLUR_DIM_MAX)));
            out = Some(bitmap);
        } else {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
        }
    }
    let _ = DeleteDC(memory);
    ReleaseDC(None, screen);
    out
}

/// Hand the dim its picture (None: plain black again) and free the last one.
unsafe fn set_backdrop(bitmap: Option<HBITMAP>) {
    let mut current = BACKDROP.lock().unwrap();
    let old = std::mem::replace(&mut *current, bitmap.map_or(0, |b| b.0 as isize));
    if old != 0 {
        let _ = DeleteObject(HGDIOBJ(old as *mut c_void));
    }
}

/// Draw the blurred picture, if the dim has one.
unsafe fn paint_backdrop(h: HWND, dc: HDC) -> bool {
    let current = BACKDROP.lock().unwrap();
    if *current == 0 || h.0 as isize != DIM.load(Ordering::Relaxed) {
        return false;
    }
    let mut r = RECT::default();
    if GetClientRect(h, &mut r).is_err() {
        return false;
    }
    let memory = CreateCompatibleDC(dc);
    let old = SelectObject(memory, HGDIOBJ(*current as *mut c_void));
    let _ = BitBlt(dc, 0, 0, r.right, r.bottom, memory, 0, 0, SRCCOPY);
    SelectObject(memory, old);
    let _ = DeleteDC(memory);
    true
}

/// The part of `all` a dim of `covered` leaves free, if any: one side only.
fn leftover(all: RECT, covered: RECT) -> Option<RECT> {
    let mut r = covered;
    if covered.bottom < all.bottom {
        (r.top, r.bottom) = (covered.bottom, all.bottom);
    } else if covered.right < all.right {
        (r.left, r.right) = (covered.right, all.right);
    } else if covered.top > all.top {
        (r.top, r.bottom) = (all.top, covered.top);
    } else if covered.left > all.left {
        (r.left, r.right) = (all.left, covered.left);
    } else {
        return None;
    }
    Some(r)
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

unsafe fn topmost(h: HWND) -> bool {
    GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0
}

/// Where the dim goes: (the window it goes under, its rect, what it has to
/// cover with the edge window's help).
unsafe fn dim_area(mgr: &Manager, mi: usize) -> (HWND, RECT, RECT) {
    let m = &mgr.monitors[mi];
    // Under a topmost bar the dim reaches the screen's edges behind it, one
    // pixel short of the monitor (glide_box). A bar that is not topmost would
    // take what goes under it down: then the dim stops at its strip.
    let bar = bar_box(mgr, m).1;
    if bar != 0 && topmost(hwnd_from(bar)) {
        (hwnd_from(bar), glide_box(m.full, m.work_area), m.full)
    } else {
        (HWND_TOPMOST, backdrop(m.work_area, m.full), m.work_area)
    }
}

/// Members on top (under the bar when there is one), the dim just under them.
unsafe fn raise(mgr: &Manager, mi: usize, shown: &Shown) {
    let (under_bar, a, all) = dim_area(mgr, mi);
    let edge = hwnd_from(DIM_EDGE.load(Ordering::Relaxed));
    SUPPRESS.store(true, Ordering::Relaxed);
    let dim = hwnd_from(DIM.load(Ordering::Relaxed));
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    // Windows ignores "topmost" for this window unless it is told "not
    // topmost" just before.
    for w in [dim, edge] {
        if !topmost(w) {
            let _ = SetWindowPos(w, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
            let _ = SetWindowPos(w, HWND_TOPMOST, 0, 0, 0, 0, flags);
        }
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
    // The same window keeps its old pixels until told.
    let _ = InvalidateRect(dim, None, true);
    let _ = UpdateWindow(dim);
    if let Some(e) = leftover(all, a) {
        let _ = SetWindowPos(
            edge,
            under_bar,
            e.left,
            e.top,
            e.right - e.left,
            e.bottom - e.top,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    // Each goes right under the bar, so the first of the list ends on top,
    // then the focused one above it (monocle).
    let focused = mgr.drawer.ws.focused;
    let top = shown.rects.iter().filter(|e| e.0 == focused);
    for &(h, _) in shown.rects.iter().rev().chain(top) {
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
    // A file in hand: the screen it is over, whatever has the focus.
    let carried = (vk_down(VK_LBUTTON) || vk_down(VK_RBUTTON))
        && !ANY_DRAG.load(Ordering::Relaxed)
        && NATIVE_DRAG.load(Ordering::Relaxed) == 0;
    if let Some(under) = carried.then(|| mgr.mon_by_hmon(cursor_hmon())).flatten() {
        mgr.focused_mon = under;
    }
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
    sync(mgr, mi);
    scroll(mgr, mi, true);
    let rects = layout_rects(mgr, mi);
    let area = panel_of(mgr, mi);
    let m = &mgr.monitors[mi];
    let others: Vec<RECT> = mgr
        .monitors
        .iter()
        .filter(|o| o.hmon != m.hmon)
        .map(|o| o.full)
        .collect();
    let from_top = swipe_dir() > 0;
    // With a screen on that side the windows would slide across it (and be
    // resized for its scale): a short slide instead.
    let beyond = others.iter().any(|o| {
        let side = if from_top {
            o.bottom <= m.full.top
        } else {
            o.top >= m.full.bottom
        };
        side && o.left < m.full.right && o.right > m.full.left
    });
    let travel = match (beyond, from_top) {
        (true, true) => -dpi_px(80, monitor_dpi(m.hmon)),
        (true, false) => dpi_px(80, monitor_dpi(m.hmon)),
        (false, true) => m.full.top - area.bottom,
        (false, false) => m.full.bottom - area.top,
    };
    let shown = Shown {
        monitor: m.hmon,
        full: m.full,
        others,
        strip: config::is_strip(layout_name(mgr)),
        travel,
        fade: if beyond {
            rects.iter().filter_map(|&(h, _)| faded(h)).collect()
        } else {
            Vec::new()
        },
        dim: (mgr.cfg.drawer_dim.clamp(0, 90) * 255 / 100) as u8,
        rects,
        at: 0.0,
        previous,
    };
    OPEN.store(true, Ordering::Relaxed);
    let picture = BLUR.load(Ordering::Relaxed);
    set_backdrop(
        picture
            .then(|| blurred(dim_area(mgr, mi).1, shown.dim))
            .flatten(),
    );
    place(&shown, 0.0, true);
    SUPPRESS.store(true, Ordering::Relaxed);
    for &(h, _) in &shown.rects {
        unmark_hidden_by_us(h);
        let _ = ShowWindow(hwnd_from(h), SW_SHOWNA);
    }
    SUPPRESS.store(false, Ordering::Relaxed);
    for &(h, _) in &shown.rects {
        unmaximize(h);
    }
    place(&shown, 0.0, true);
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
        place(&shown, at, true);
        if t >= 1.0 {
            break;
        }
        if DwmFlush().is_err() {
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
    }
    shown.at = if open { 1.0 } else { 0.0 };
    if open {
        reassert(&shown);
    }
    *SHOWN.lock().unwrap() = Some(shown);
}

/// Some apps put their own size back right after being shown or moved: say it
/// once more.
unsafe fn reassert(shown: &Shown) {
    std::thread::sleep(std::time::Duration::from_millis(60));
    place(shown, 1.0, true);
}

/// The slide is over: focus the first window.
unsafe fn arrived(mgr: &mut Manager) {
    let h = mgr.drawer.ws.focused;
    if h != 0 && is_member(h) {
        note_focus(mgr, h);
        focus_window(h);
    }
    launch_missing(&mgr.cfg, false);
}

/// The workspace underneath holds the window too: keys that read the manager's
/// focus must find it.
fn note_focus(mgr: &mut Manager, h: isize) {
    if let Some((mi, wi)) = mgr.locate(h) {
        mgr.focused_mon = mi;
        mgr.monitors[mi].workspaces[wi].focused = h;
    }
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
    for &f in &shown.fade {
        fade_to(f, 1.0);
    }
    let _ = ShowWindow(hwnd_from(DIM.load(Ordering::Relaxed)), SW_HIDE);
    let _ = ShowWindow(hwnd_from(DIM_EDGE.load(Ordering::Relaxed)), SW_HIDE);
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

/// Slide away under a view that is opening: the keyboard is the view's, so
/// no window takes it back.
pub(super) unsafe fn dismiss(mgr: &mut Manager) {
    if !OPEN.load(Ordering::Relaxed) {
        return;
    }
    let back = SHOWN.lock().unwrap().as_ref().map_or(0, |s| s.previous);
    settle(false);
    gone(mgr, false);
    if back != 0 && !is_member(back) {
        note_focus(mgr, back);
    }
}

pub(super) unsafe fn toggle(mgr: &mut Manager) {
    if OPEN.load(Ordering::Relaxed) {
        close(mgr, true);
    } else if yasb::overview_open() {
        yasb::switcher_key(yasb::Switcher::Drawer);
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
        place(shown, shown.at, true);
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

/// How far the open drawer gives, px at 100% scale, when the fingers have
/// gone `percent` further than open: less and less, as on a rubber band.
fn stretch_px(percent: u8) -> f64 {
    let p = f64::from(percent.min(100)) / 100.0;
    72.0 * p / (p + 0.5)
}

/// Let go: back to its place (0), a little past it, then still.
fn spring(t: f64) -> f64 {
    if t >= 1.0 {
        return 0.0;
    }
    (-4.0 * t).exp() * (1.5 * std::f64::consts::PI * t).cos()
}

/// A swipe in the opening direction with the drawer already open: it follows
/// the fingers a little (Some), then bounces back (None).
pub(super) unsafe fn stretch(mgr: &mut Manager, percent: Option<u8>) {
    let Some(mut shown) = SHOWN.lock().unwrap().take() else {
        return;
    };
    let travel = f64::from(shown.travel.unsigned_abs().max(1));
    let dpi = mgr
        .mon_by_hmon(shown.monitor)
        .map_or(96, |mi| monitor_dpi(mgr.monitors[mi].hmon));
    if let Some(percent) = percent {
        let give = f64::from(dpi_px(stretch_px(percent) as i32, dpi));
        shown.at = 1.0 + give / travel;
        place(&shown, shown.at, true);
    } else if shown.at != 1.0 {
        let from = shown.at - 1.0;
        let start = Instant::now();
        loop {
            let t = (start.elapsed().as_secs_f64() * 1000.0 / SLIDE_MS).min(1.0);
            place(&shown, 1.0 + from * spring(t), true);
            if t >= 1.0 {
                break;
            }
            if DwmFlush().is_err() {
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
        }
        shown.at = 1.0;
        reassert(&shown);
    }
    *SHOWN.lock().unwrap() = Some(shown);
}

/// Lay the open drawer out again after its windows, order or layout changed.
/// `dragged` glides from where the user left it.
unsafe fn relayout(mgr: &mut Manager, dragged: Option<isize>) {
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
    for h in members() {
        unmaximize(h);
    }
    sync(mgr, mi);
    scroll(mgr, mi, false);
    let to = layout_rects(mgr, mi);
    // Each glides from where it was, like a retile.
    let from: Vec<RECT> = to
        .iter()
        .map(|&(h, r)| {
            let old = shown
                .rects
                .iter()
                .find(|&&(w, _)| w == h && Some(w) != dragged)
                .map(|&(_, r)| r);
            old.or_else(|| frame_bounds(hwnd_from(h))).unwrap_or(r)
        })
        .collect();
    let moved = to.iter().zip(&from).any(|(&(_, a), &b)| a != b);
    shown.at = 1.0;
    shown.strip = config::is_strip(layout_name(mgr));
    shown.rects = to.clone();
    raise(mgr, mi, &shown);
    let ms = f64::from(mgr.cfg.animation_ms);
    let start = Instant::now();
    let animate = moved && mgr.cfg.animations && ms > 0.0;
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
        place(&shown, 1.0, false);
        if DwmFlush().is_err() {
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
    }
    shown.rects = to;
    place(&shown, 1.0, true);
    if moved {
        reassert(&shown);
    }
    *SHOWN.lock().unwrap() = Some(shown);
}

/// Focus `h` in the open drawer, scrolled to and on top.
unsafe fn focus(mgr: &mut Manager, h: isize) {
    mgr.drawer.ws.focused = h;
    relayout(mgr, None);
    note_focus(mgr, h);
    focus_window(h);
    if mgr.cfg.cursor_follows_focus {
        center(h);
    }
    bump_follow_settle();
}

unsafe fn center(h: isize) {
    let at = SHOWN
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|s| s.rects.iter().find(|e| e.0 == h).map(|e| (e.1, s.full)));
    if let Some((r, full)) = at {
        let x = ((r.left + r.right) / 2).clamp(full.left, full.right - 1);
        let y = ((r.top + r.bottom) / 2).clamp(full.top, full.bottom - 1);
        let _ = SetCursorPos(x, y);
    }
}

/// Windows focused one of its windows (a click, Alt+Tab): remember it, and
/// bring its column in. False when it is not the open drawer's.
pub(super) unsafe fn focused(mgr: &mut Manager, h: isize) -> bool {
    if !OPEN.load(Ordering::Relaxed) || !is_member(h) {
        return false;
    }
    let changed = mgr.drawer.ws.focused != h;
    mgr.drawer.ws.focused = h;
    note_focus(mgr, h);
    // Never under a hand that is dragging it.
    if changed && NATIVE_DRAG.load(Ordering::Relaxed) == 0 && !ANY_DRAG.load(Ordering::Relaxed) {
        relayout(mgr, None);
    }
    true
}

/// A new window of a drawer app, already tracked on a workspace.
pub(super) unsafe fn adopt(mgr: &mut Manager, h: isize) {
    let (exe, class) = exe_and_class(h);
    let own = own_waits(
        &apps(&mgr.cfg.drawer_apps),
        &LAUNCHED.lock().unwrap(),
        &exe,
        &class,
    );
    if own {
        OWN.lock().unwrap().push(h);
    }
    let ours = astur_started(h);
    enrol(mgr, h);
    if OPEN.load(Ordering::Relaxed) {
        unmark_hidden_by_us(h);
        let _ = ShowWindow(hwnd_from(h), SW_SHOWNA);
        relayout(mgr, None);
        focus(mgr, h);
        return;
    }
    // Opened by the user (it has the keyboard): the drawer comes up on it.
    // One Astur started itself, or a background one, goes away quietly.
    let asked = !ours && GetForegroundWindow() == hwnd_from(h);
    refocus(mgr, h);
    if !(asked && summon(mgr, h)) {
        put_away(h);
    }
}

/// The user opened or picked `h`: the drawer comes up with it focused. False
/// when the drawer cannot open now.
pub(super) unsafe fn summon(mgr: &mut Manager, h: isize) -> bool {
    mgr.drawer.ws.focused = h;
    let hwnd = hwnd_from(h);
    if IsIconic(hwnd).as_bool() {
        SUPPRESS.store(true, Ordering::Relaxed);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SUPPRESS.store(false, Ordering::Relaxed);
    }
    open(mgr);
    OPEN.load(Ordering::Relaxed)
}

/// Apps Astur started that have not shown a window yet.
static LAUNCHED: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());
/// Longer than a slow app takes to show its first window.
const LAUNCH_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Is `h` the window of an app Astur started (once per start).
fn astur_started(h: isize) -> bool {
    let mut launched = LAUNCHED.lock().unwrap();
    launched.retain(|(_, at)| at.elapsed() < LAUNCH_WAIT);
    if launched.is_empty() {
        return false;
    }
    let (exe, class) = exe_and_class(h);
    take_launched(&mut launched, &exe, &class)
}

fn take_launched(launched: &mut Vec<(String, Instant)>, exe: &str, class: &str) -> bool {
    let found = launched
        .iter()
        .position(|(pattern, _)| takes(pattern, exe, class));
    if let Some(i) = found {
        launched.remove(i);
    }
    found.is_some()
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
    let next = (mgr.drawer.ws.focused == h).then(|| neighbour(&mgr.drawer.ws, h));
    forget(h);
    mgr.drawer.ws.windows.retain(|&w| w != h);
    mgr.drawer.ws.strip.forget(h);
    if let Some(n) = next {
        mgr.drawer.ws.focused = n;
    }
    relayout(mgr, None);
    // Else Windows picks a window under the dim, and the drawer closes.
    if OPEN.load(Ordering::Relaxed) {
        if let Some(n) = next.filter(|&n| n != 0) {
            focus(mgr, n);
        }
    }
}

/// The window before `h` in the drawer, else the one after it, else none.
fn neighbour(ws: &Workspace, h: isize) -> isize {
    let Some(i) = ws.windows.iter().position(|&w| w == h) else {
        return ws.windows.first().copied().unwrap_or(0);
    };
    i.checked_sub(1)
        .and_then(|j| ws.windows.get(j))
        .or_else(|| ws.windows.get(i + 1))
        .copied()
        .unwrap_or(0)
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
        relayout(mgr, None);
    } else {
        put_away(h);
        refocus(mgr, h);
        for mi in 0..mgr.monitors.len() {
            retile_monitor(mgr, mi);
        }
        let next = mgr.focused().2;
        // The keyboard stays with a client's view: Escape still closes it.
        if next != 0 && !yasb::overview_open() {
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
    mgr.drawer.ws = Workspace::new();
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

/// The open drawer's share of the manager's commands: keys and mouse act on
/// its windows as on a workspace. True when `cmd` is done with.
pub(super) unsafe fn command(mgr: &mut Manager, cmd: &Cmd) -> bool {
    if !OPEN.load(Ordering::Relaxed) {
        return false;
    }
    let Some(mi) = SHOWN
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|s| mgr.mon_by_hmon(s.monitor))
    else {
        return false;
    };
    let h = mgr.drawer.ws.focused;
    match *cmd {
        Cmd::SetLayout(ref name) => set_layout(mgr, mi, name),
        Cmd::CycleLayout(d) => set_layout(mgr, mi, if d > 0 { "next" } else { "previous" }),
        Cmd::DragMoved(w, x, y, r) if is_member(w) => {
            place_drag(DragFrame {
                hwnd: w,
                rect: r,
                resize: false,
            });
            dropped(mgr, mi, w, POINT { x, y }, r);
        }
        Cmd::DragResized(w, rect) if is_member(w) => resized(mgr, mi, w, rect),
        Cmd::RetileFor(w) if is_member(w) => relayout(mgr, None),
        Cmd::CloseFocused => {
            if h != 0 {
                let _ = PostMessageW(hwnd_from(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        // Out of the drawer first; the command then moves it.
        Cmd::MoveToWs(_) => {
            take_out(mgr, h);
            return false;
        }
        Cmd::ToggleFloat | Cmd::ToggleTabbed => {}
        Cmd::FocusGeo(dir) => {
            let items = layout_rects(mgr, mi);
            let from = items.iter().position(|e| e.0 == h).unwrap_or(0);
            if !items.is_empty() {
                if let Some(t) = pick_directional(&items, from, dir) {
                    focus(mgr, items[t].0);
                }
            }
        }
        Cmd::FocusDir(d) => {
            if let Some(t) = focus_step(&mgr.drawer.ws, d) {
                focus(mgr, t);
            }
        }
        Cmd::ScrollWheel { steps, carry, .. } => {
            let step = if carry {
                Cmd::ScrollMove(steps)
            } else {
                Cmd::ScrollFocus(steps)
            };
            edit(mgr, mi, &step);
        }
        Cmd::MoveGeo(_)
        | Cmd::SwapDir(_)
        | Cmd::PromoteMaster
        | Cmd::MaximizeColumn
        | Cmd::ResizeMaster(_)
        | Cmd::ResizeTile(_)
        | Cmd::ScrollFocus(_)
        | Cmd::ScrollMove(_)
        | Cmd::CycleWidth
        | Cmd::CycleHeight
        | Cmd::CenterColumn
        | Cmd::ConsumeOrExpel(_)
        | Cmd::ColumnEdge { .. } => edit(mgr, mi, cmd),
        _ => return false,
    }
    true
}

unsafe fn set_layout(mgr: &mut Manager, mi: usize, arg: &str) {
    let cur = layout_name(mgr);
    let Some(new) = config::layout_step(&cycle(&mgr.cfg.layout_cycle), cur, arg) else {
        return;
    };
    if new == cur || new == "floating" {
        return;
    }
    mgr.drawer.layout = Some(new);
    if mgr.cfg.remember_layouts {
        queue_manager_state(mgr);
    }
    scroll(mgr, mi, true);
    relayout(mgr, None);
    let h = mgr.drawer.ws.focused;
    if h != 0 {
        focus(mgr, h);
    }
}

/// A key that moves or resizes the focused window, or moves along a strip.
unsafe fn edit(mgr: &mut Manager, mi: usize, cmd: &Cmd) {
    let h = mgr.drawer.ws.focused;
    if h == 0 {
        return;
    }
    let name = layout_name(mgr);
    if config::is_strip(name) {
        strip_edit(mgr, mi, h, cmd, config::strip_vertical(name));
    } else {
        tile_edit(mgr, mi, h, cmd, name);
    }
    let h = mgr.drawer.ws.focused;
    focus(mgr, h);
}

unsafe fn strip_edit(mgr: &mut Manager, mi: usize, h: isize, cmd: &Cmd, vertical: bool) {
    let turn = |d: Dir| match (vertical, d) {
        (false, d) => d,
        (true, Dir::Up) => Dir::Left,
        (true, Dir::Down) => Dir::Right,
        (true, Dir::Left) => Dir::Up,
        (true, Dir::Right) => Dir::Down,
    };
    let default = mgr.cfg.scroll_default_width;
    let stack = mgr.cfg.scroll_move == "stack";
    let tiled = tiled_windows(&mgr.drawer.ws);
    let cols = mgr.drawer.ws.strip.columns(&tiled);
    let at = locate_tile(&cols, h).map(|p| p.0);
    let ws = &mut mgr.drawer.ws;
    let column = |ws: &Workspace, c: Option<usize>| c.map(|c| column_entry(&ws.strip, &cols[c]));
    match *cmd {
        Cmd::MoveGeo(d) => {
            match turn(d) {
                Dir::Left => ws.move_step(&tiled, h, -1, stack),
                Dir::Right => ws.move_step(&tiled, h, 1, stack),
                Dir::Up => ws.move_tile(&tiled, h, -1),
                Dir::Down => ws.move_tile(&tiled, h, 1),
            };
        }
        Cmd::SwapDir(d) => {
            ws.move_step(&tiled, h, d, stack);
        }
        Cmd::ScrollMove(n) => {
            for _ in 0..n.unsigned_abs() {
                let tiled = tiled_windows(ws);
                if !ws.move_step(&tiled, h, n.signum(), stack) {
                    break;
                }
            }
        }
        Cmd::ScrollFocus(n) => {
            if let Some(t) = column(ws, column_target(at, n, cols.len())) {
                ws.focused = t;
            }
        }
        Cmd::ColumnEdge { last, carry: false } => {
            let edge = if last {
                cols.len().checked_sub(1)
            } else {
                (!cols.is_empty()).then_some(0)
            };
            if let Some(t) = column(ws, edge) {
                ws.focused = t;
            }
        }
        Cmd::ColumnEdge { last, carry: true } => {
            ws.move_column_to_edge(&tiled, h, last);
        }
        Cmd::ResizeMaster(d) => ws.strip.adjust_width(h, 0.1 * d.signum(), default),
        Cmd::PromoteMaster | Cmd::MaximizeColumn => ws.strip.toggle_maximize(h, default),
        Cmd::CycleWidth => ws
            .strip
            .cycle_width(h, &mgr.cfg.scroll_width_presets, default),
        Cmd::CycleHeight => {
            ws.strip
                .cycle_tile_height(&tiled, h, &mgr.cfg.scroll_height_presets);
        }
        Cmd::ResizeTile(d) => {
            ws.strip.adjust_tile_height(&tiled, h, d);
        }
        Cmd::ConsumeOrExpel(d) => {
            ws.consume_or_expel(&tiled, h, d);
        }
        Cmd::CenterColumn => {
            let area = strip_area(mgr, mi);
            if let Some(offset) = strip_show_offset(
                &mgr.drawer.ws.strip,
                &tiled,
                h,
                area,
                &mgr.cfg,
                Center::Always,
                vertical,
                false,
            ) {
                mgr.drawer.ws.strip.offset = offset;
            }
        }
        _ => {}
    }
}

unsafe fn tile_edit(mgr: &mut Manager, mi: usize, h: isize, cmd: &Cmd, name: &str) {
    let tiled = tiled_windows(&mgr.drawer.ws);
    let Some(idx) = tiled.iter().position(|&w| w == h) else {
        return;
    };
    match *cmd {
        Cmd::MoveGeo(d) => {
            let items = layout_rects(mgr, mi);
            if let Some(t) = pick_directional(&items, idx, d) {
                swap_windows(&mut mgr.drawer.ws.windows, h, items[t].0);
            }
        }
        Cmd::SwapDir(d) => {
            let other = tiled[(idx as i32 + d).rem_euclid(tiled.len() as i32) as usize];
            swap_windows(&mut mgr.drawer.ws.windows, h, other);
        }
        // Mosaic: to the slot nearest the middle. Else: first in order.
        Cmd::PromoteMaster | Cmd::MaximizeColumn => {
            if name == "mosaic" {
                let area = panel_of(mgr, mi);
                let mid = (area.left + area.right, area.top + area.bottom);
                for _ in 0..tiled.len() {
                    let now = tiled_windows(&mgr.drawer.ws);
                    let Some(k) = now.iter().position(|&w| w == h) else {
                        break;
                    };
                    let sizes = mosaic_sizes(mgr, mi, &now);
                    let j = mosaic_pick(area, &sizes, 0, mgr.cfg.inner_gap, k, mid);
                    if j == k {
                        break;
                    }
                    swap_windows(&mut mgr.drawer.ws.windows, h, now[j]);
                }
            } else {
                swap_windows(&mut mgr.drawer.ws.windows, h, tiled[0]);
            }
        }
        Cmd::ResizeMaster(d) => grow(mgr, mi, h, d, name),
        Cmd::ResizeTile(d) => grow(mgr, mi, h, 0.05 * d.signum(), name),
        _ => {}
    }
}

/// Grow (`delta` > 0) or shrink the focused window, as the layout sizes it.
unsafe fn grow(mgr: &mut Manager, mi: usize, h: isize, delta: f32, name: &str) {
    let tiled = tiled_windows(&mgr.drawer.ws);
    let n = tiled.len();
    match name {
        "master" => mgr.drawer.ratio = Some((ratio(mgr) + delta).clamp(0.15, 0.85)),
        "mosaic" => {
            let k = if delta > 0.0 { 1.1 } else { 1.0 / 1.1 };
            let (w, hh) = natural_px(mgr, mi, h);
            let s = |v: i32| ((f64::from(v) * k).round() as i32).max(32);
            natural_store(mgr, mi, h, (s(w), s(hh)));
        }
        "dwindle" if n >= 2 => {
            if let Some(idx) = tiled.iter().position(|&w| w == h) {
                let (level, rest) = if idx < n - 1 {
                    (idx, false)
                } else {
                    (n - 2, true)
                };
                let splits = &mut mgr.drawer.ws.splits;
                if splits.len() < n - 1 {
                    splits.resize(n - 1, 0.5);
                }
                let cur = split_ratio(splits, level);
                let next = if rest { cur - delta } else { cur + delta };
                splits[level] = next.clamp(0.05, 0.95);
            }
        }
        _ => {}
    }
}

/// A drawer window moved with the mouse and released at `pt`: the same drop as
/// on a workspace.
unsafe fn dropped(mgr: &mut Manager, mi: usize, h: isize, pt: POINT, released: RECT) {
    let name = layout_name(mgr);
    let items = layout_rects(mgr, mi);
    let area = panel_of(mgr, mi);
    let target = items
        .iter()
        .find(|&&(w, r)| {
            w != h && pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
        })
        .map(|&(w, _)| w);
    if config::is_strip(name) {
        let v = config::strip_vertical(name);
        let tr = |r: RECT| if v { transpose(r) } else { r };
        let own = items.iter().find(|e| e.0 == h).map(|e| tr(e.1));
        let on = items
            .iter()
            .find(|e| Some(e.0) == target)
            .map(|&(w, r)| (w, tr(r)));
        let tiles: Vec<(isize, RECT)> = items
            .iter()
            .filter(|e| e.0 != h)
            .map(|&(w, r)| (w, tr(r)))
            .collect();
        let p = if v { POINT { x: pt.y, y: pt.x } } else { pt };
        let view = tr(mgr.monitors[mi].work_area);
        if let Some(zone) = drop_zone(p, on, own, view, &tiles, &[]) {
            let others: Vec<isize> = tiled_windows(&mgr.drawer.ws)
                .into_iter()
                .filter(|&w| w != h)
                .collect();
            mgr.drawer.ws.insert_in_strip(&others, h, Some(zone));
        }
    } else if name == "mosaic" {
        let tiled = tiled_windows(&mgr.drawer.ws);
        if let Some(k) = tiled.iter().position(|&w| w == h) {
            let c = (
                released.left + released.right,
                released.top + released.bottom,
            );
            let sizes = mosaic_sizes(mgr, mi, &tiled);
            let j = mosaic_pick(area, &sizes, 0, mgr.cfg.inner_gap, k, c);
            if j != k {
                swap_windows(&mut mgr.drawer.ws.windows, h, tiled[j]);
            }
        }
    } else if let Some(t) = target {
        swap_windows(&mut mgr.drawer.ws.windows, h, t);
    }
    mgr.drawer.ws.focused = h;
    note_focus(mgr, h);
    relayout(mgr, Some(h));
    focus_window(h);
}

/// A drawer window resized with the mouse (`rect` from Win+drag, None = a
/// native drag, already landed): the layout takes the new size, or it snaps
/// back.
unsafe fn resized(mgr: &mut Manager, mi: usize, h: isize, rect: Option<RECT>) {
    let live = match rect {
        Some(r) => r,
        None => {
            let mut r = RECT::default();
            if GetWindowRect(hwnd_from(h), &mut r).is_err() {
                return relayout(mgr, Some(h));
            }
            r
        }
    };
    let size = |r: RECT| (r.right - r.left, r.bottom - r.top);
    let Some(slot) = layout_rects(mgr, mi)
        .into_iter()
        .find(|e| e.0 == h)
        .map(|e| e.1)
    else {
        return;
    };
    let placed = adjust_for_border(hwnd_from(h), slot);
    if rect.is_none() {
        // A title-bar drag that kept the size is a move.
        let start = native_drag_start_size(h).unwrap_or_else(|| size(placed));
        if !mosaic_drop_resized(Some(start), size(live), size(slot), size(slot)) {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            return dropped(mgr, mi, h, pt, live);
        }
    }
    let name = layout_name(mgr);
    let tiled = tiled_windows(&mgr.drawer.ws);
    let area = panel_of(mgr, mi);
    let inner = mgr.cfg.inner_gap;
    if config::is_strip(name) {
        let v = config::strip_vertical(name);
        let tr = |r: RECT| if v { transpose(r) } else { r };
        let tile = strip_area(mgr, mi);
        let (slot, view) = (tr(slot), tr(tile.0));
        let (new_w, new_h) = strip_resize(tr(live), tr(placed), slot);
        let default = mgr.cfg.scroll_default_width;
        let ws = &mut mgr.drawer.ws;
        if let Some(px) = new_w {
            let cols = ws.strip.columns(&tiled);
            let widths: Vec<f32> = ws
                .strip
                .strip_cols(&cols, ws.focused, default)
                .iter()
                .map(|c| c.width)
                .collect();
            let ci = locate_tile(&cols, h).map_or(usize::MAX, |(ci, _)| ci);
            let len = view.right - view.left;
            let width = drag_width(len, &widths, ci, px, 0, inner, tile.2);
            ws.strip.set_width(h, width, default);
        }
        if let (Some(px), Some((_, share))) = (new_h, ws.strip.tile_share(&tiled, h)) {
            let total = (slot.bottom - slot.top).max(1) as f32 / share;
            ws.strip
                .adjust_tile_height(&tiled, h, px as f32 / total - share);
        }
    } else if name == "mosaic" {
        let got = match rect {
            // The hook's rect has the invisible borders: take them off.
            Some(r) => RECT {
                left: r.left + slot.left - placed.left,
                top: r.top + slot.top - placed.top,
                right: r.right - (placed.right - slot.right),
                bottom: r.bottom - (placed.bottom - slot.bottom),
            },
            None => frame_bounds(hwnd_from(h)).unwrap_or(live),
        };
        let nat = mosaic_resized(natural_px(mgr, mi, h), slot, got);
        natural_store(mgr, mi, h, nat);
    } else if name == "master" {
        if tiled.first() == Some(&h) {
            let total = (area.right - area.left - inner).max(1);
            let width = (live.right - live.left).max(1);
            mgr.drawer.ratio = Some((width as f32 / total as f32).clamp(0.15, 0.85));
        }
    } else if name == "dwindle" {
        if let Some(idx) = tiled.iter().position(|&w| w == h) {
            resize_dwindle(
                &mut mgr.drawer.ws.splits,
                area,
                tiled.len(),
                0,
                inner,
                idx,
                live,
            );
        }
    }
    mgr.drawer.ws.focused = h;
    note_focus(mgr, h);
    relayout(mgr, Some(h));
    focus_window(h);
}

/// Two taps of Escape close the open drawer: one alone still reaches the app
/// (a terminal needs it).
const ESC_MS: u32 = 500;
static ESC_AT: AtomicU32 = AtomicU32::new(0);
static ESC_HELD: AtomicBool = AtomicBool::new(false);
static ESC_EATEN: AtomicBool = AtomicBool::new(false);

fn second_tap(last: u32, now: u32) -> bool {
    last != 0 && now.wrapping_sub(last) <= ESC_MS
}

/// The keyboard hook's share: true swallows the key.
pub(super) unsafe fn key(vk: u32, down: bool, up: bool, time: u32) -> bool {
    let esc = vk == VK_ESCAPE.0 as u32;
    if up {
        if esc {
            ESC_HELD.store(false, Ordering::Relaxed);
            return ESC_EATEN.swap(false, Ordering::Relaxed);
        }
        return false;
    }
    if !down {
        return false;
    }
    if !esc || !OPEN.load(Ordering::Relaxed) {
        ESC_AT.store(0, Ordering::Relaxed);
        return false;
    }
    // Auto-repeat is not a second tap.
    if ESC_HELD.swap(true, Ordering::Relaxed) {
        return ESC_EATEN.load(Ordering::Relaxed);
    }
    let modified = main_held()
        || [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
            .into_iter()
            .any(|k| vk_down(k));
    if modified {
        ESC_AT.store(0, Ordering::Relaxed);
        return false;
    }
    if second_tap(ESC_AT.load(Ordering::Relaxed), time) {
        ESC_AT.store(0, Ordering::Relaxed);
        ESC_EATEN.store(true, Ordering::Relaxed);
        push_cmd(Cmd::DrawerClose);
        return true;
    }
    ESC_AT.store(time, Ordering::Relaxed);
    false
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
            } else if whose == STRETCHING {
                push_cmd(Cmd::DrawerStretch(Some(percent)));
            }
            whose != NOT_OURS
        }
        touchpad::Event::Vertical(_) | touchpad::Event::VerticalCancel(_) => {
            let commit = matches!(event, touchpad::Event::Vertical(_));
            let whose = VERTICAL.swap(UNDECIDED, Ordering::Relaxed);
            if whose == OPENING || whose == CLOSING {
                push_cmd(Cmd::DrawerRelease(whose == OPENING, commit));
            } else if whose == STRETCHING {
                push_cmd(Cmd::DrawerStretch(None));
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
            STRETCHING
        }
    } else if dir == ours && !view {
        OPENING
    } else {
        NOT_OURS
    }
}

/// A drag held this long over the dim closes the drawer, to drop underneath.
const DRAG_OUT_MS: u64 = 500;
const DRAG_POLL_MS: u32 = 100;
const DRAG_TIMER: usize = 1;
/// The button now held went down on the dim itself: a click, not a drag.
static PRESSED_ON_DIM: AtomicBool = AtomicBool::new(false);
/// Since when a drag has been over the dim, 0 = none. Dim thread only.
static DRAG_SINCE: AtomicU64 = AtomicU64::new(0);

/// The carried pointer has been over a drawer window: only then does the dim
/// count. A drawer opened mid drag often appears with the pointer on the dim,
/// on its way to a window. Dim thread only.
static DRAG_ARMED: AtomicBool = AtomicBool::new(false);

/// A file carried has been on a drawer window: resting on the dim closes it.
pub(crate) fn drag_armed() -> bool {
    DRAG_ARMED.load(Ordering::Relaxed)
}

fn armed(was: bool, carried: bool, on_window: bool) -> bool {
    carried && (was || on_window)
}

/// True once `since` (0 = not over) has lasted long enough; it then starts over.
fn dragged_out(since: &mut u64, over: bool, now: u64) -> bool {
    if !over {
        *since = 0;
    } else if *since == 0 {
        *since = now;
    } else if now.saturating_sub(*since) >= DRAG_OUT_MS {
        *since = 0;
        return true;
    }
    false
}

/// Another app's drag sends the dim no mouse message (its source holds the
/// mouse), so the button and the pointer are read instead, while it shows.
unsafe fn drag_tick() {
    let held = vk_down(VK_LBUTTON) || vk_down(VK_RBUTTON);
    if !held {
        PRESSED_ON_DIM.store(false, Ordering::Relaxed);
    }
    // Astur's own moves and a title bar drag are not a file being carried.
    let carried = held
        && !PRESSED_ON_DIM.load(Ordering::Relaxed)
        && !ANY_DRAG.load(Ordering::Relaxed)
        && NATIVE_DRAG.load(Ordering::Relaxed) == 0;
    let mut p = POINT::default();
    let at = if carried && GetCursorPos(&mut p).is_ok() {
        WindowFromPoint(p)
    } else {
        HWND::default()
    };
    let on_window = !at.0.is_null() && is_member(GetAncestor(at, GA_ROOT).0 as isize);
    let ready = armed(DRAG_ARMED.load(Ordering::Relaxed), carried, on_window);
    DRAG_ARMED.store(ready, Ordering::Relaxed);
    let at = at.0 as isize;
    let over =
        ready && (at == DIM.load(Ordering::Relaxed) || at == DIM_EDGE.load(Ordering::Relaxed));
    let mut since = DRAG_SINCE.load(Ordering::Relaxed);
    let out = dragged_out(&mut since, over, GetTickCount64());
    DRAG_SINCE.store(since, Ordering::Relaxed);
    if out {
        // Without giving the focus back: a change of foreground ends a drag.
        push_cmd(Cmd::DrawerDismiss);
    }
}

unsafe extern "system" fn dim_wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_WINDOWPOSCHANGED if h.0 as isize == DIM.load(Ordering::Relaxed) => {
            if IsWindowVisible(h).as_bool() {
                SetTimer(h, DRAG_TIMER, DRAG_POLL_MS, None);
            } else {
                let _ = KillTimer(h, DRAG_TIMER);
                DRAG_SINCE.store(0, Ordering::Relaxed);
                DRAG_ARMED.store(false, Ordering::Relaxed);
            }
            DefWindowProcW(h, msg, w, l)
        }
        WM_TIMER if w.0 == DRAG_TIMER => {
            drag_tick();
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            PRESSED_ON_DIM.store(true, Ordering::Relaxed);
            if CLOSE_OUTSIDE.load(Ordering::Relaxed) {
                push_cmd(Cmd::DrawerClose);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND if paint_backdrop(h, HDC(w.0 as *mut c_void)) => LRESULT(1),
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
            // With none, the pointer keeps the last window's shape over the
            // dim, a busy one included.
            hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                None,
                windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
            )
            .unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        for slot in [&DIM, &DIM_EDGE] {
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
            slot.store(hwnd.0 as isize, Ordering::Relaxed);
            crate::drop_image::keep_over(hwnd);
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
    fn the_dim_counts_only_after_the_drag_was_over_a_window() {
        assert!(
            !armed(false, true, false),
            "opened with the pointer on the dim"
        );
        assert!(armed(false, true, true));
        assert!(armed(true, true, false), "then out onto the dim");
        assert!(!armed(true, false, false), "let go");
    }

    #[test]
    fn a_drag_resting_on_the_dim_closes_once() {
        let mut since = 0;
        assert!(!dragged_out(&mut since, true, 1000));
        assert!(!dragged_out(&mut since, true, 1400));
        assert!(!dragged_out(&mut since, false, 1450), "left the dim");
        assert!(!dragged_out(&mut since, true, 1500), "starts over");
        assert!(dragged_out(&mut since, true, 2000));
        assert!(!dragged_out(&mut since, true, 2100));
    }

    #[test]
    fn an_own_app_takes_only_the_window_its_start_opens() {
        let apps = apps("CabinetWClass|explorer.exe|own ;; wt.exe|wt.exe|demand");
        assert_eq!(apps[0].mode, Mode::Own);
        // Nothing started: an Explorer window stays on its workspace.
        let mut launched = Vec::new();
        assert!(!own_waits(
            &apps,
            &launched,
            "explorer.exe",
            "CabinetWClass"
        ));
        // Started: the window the running explorer.exe opens is known by its
        // class, once.
        launched.push(("CabinetWClass".to_string(), Instant::now()));
        assert!(own_waits(&apps, &launched, "explorer.exe", "CabinetWClass"));
        assert!(!own_waits(&apps, &launched, "wt.exe", "x"), "not its mode");
        assert!(take_launched(
            &mut launched,
            "explorer.exe",
            "CabinetWClass"
        ));
        assert!(!own_waits(
            &apps,
            &launched,
            "explorer.exe",
            "CabinetWClass"
        ));
    }

    #[test]
    fn a_window_astur_started_is_taken_once() {
        let mut launched = vec![("wt*.exe".to_string(), Instant::now())];
        assert!(!take_launched(&mut launched, "notepad.exe", "Edit"));
        assert!(take_launched(&mut launched, "wt.exe", "x"));
        assert!(!take_launched(&mut launched, "wt.exe", "x"));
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
    fn the_panel_is_padded_and_holds_every_window() {
        let p = panel(r(0, 100, 1000, 900), 80);
        assert_eq!(p, r(80, 180, 920, 820));
        assert_eq!(panel(r(0, 0, 900, 600), 4000), r(300, 200, 600, 400));
        for layout in [
            "columns", "rows", "grid", "monocle", "dwindle", "master", "mosaic",
        ] {
            let sizes = [(600, 400); 3];
            let cells = arrange(layout, p, 3, 10, &sizes, &[], 0.5);
            assert_eq!(cells.len(), 3, "{layout}");
            for cell in cells {
                assert!(cell.left >= p.left && cell.right <= p.right, "{layout}");
                assert!(cell.top >= p.top && cell.bottom <= p.bottom, "{layout}");
            }
        }
    }

    #[test]
    fn the_layout_is_the_shortcuts_then_the_configured_one() {
        assert_eq!(pick_layout(Some("grid"), "rows", "mosaic"), "grid");
        assert_eq!(pick_layout(None, "master_stack", "mosaic"), "master");
        assert_eq!(pick_layout(None, "astur", "scrolling"), "scrolling");
        assert_eq!(pick_layout(None, "astur", "floating"), "dwindle");
        let list: Vec<String> = ["mosaic", "floating", "scrolling"].map(String::from).into();
        assert_eq!(cycle(&list), ["mosaic", "scrolling"]);
    }

    #[test]
    fn the_chosen_layout_survives_a_restart() {
        let mut board = Board {
            layout: Some("scrolling"),
            ..Default::default()
        };
        let line = state_line(&board);
        board.layout = None;
        restore(&mut board, &format!("version=1\n{line}"));
        assert_eq!(board.layout, Some("scrolling"));
        restore(&mut board, "version=1\n");
        assert_eq!(board.layout, None);
    }

    #[test]
    fn the_blur_spreads_light_and_darkens() {
        let (w, h) = (80, 40);
        let mut flat = vec![0x0080_4020u32; w * h];
        soften(&mut flat, w, h, 255);
        assert!(flat.iter().all(|&p| p == 0x0080_4020), "a flat stays flat");
        soften(&mut flat, w, h, 0);
        assert!(flat.iter().all(|&p| p == 0));
        // A hard edge becomes a ramp: white left half, black right half.
        let mut edge: Vec<u32> = (0..w * h)
            .map(|i| if i % w < w / 2 { 0xFF_FFFF } else { 0 })
            .collect();
        soften(&mut edge, w, h, 255);
        let at = |x: usize| edge[20 * w + x] & 0xFF;
        assert!(at(0) > at(w / 2) && at(w / 2) > at(w - 1));
        assert!((40..215).contains(&at(w / 2)), "{}", at(w / 2));
    }

    #[test]
    fn the_dim_covers_the_row_it_leaves_free() {
        let full = r(0, 0, 1000, 900);
        assert_eq!(
            leftover(full, r(0, 0, 1000, 899)),
            Some(r(0, 899, 1000, 900))
        );
        assert_eq!(
            leftover(full, r(0, 0, 999, 900)),
            Some(r(999, 0, 1000, 900))
        );
        assert_eq!(leftover(full, full), None);
    }

    #[test]
    fn only_a_quick_second_escape_closes() {
        assert!(!second_tap(0, 100));
        assert!(second_tap(100, 100 + ESC_MS));
        assert!(!second_tap(100, 101 + ESC_MS));
        assert!(second_tap(u32::MAX - 10, 20), "the clock wraps");
    }

    #[test]
    fn a_closed_window_hands_focus_to_its_neighbour() {
        let mut ws = Workspace::new();
        ws.windows = vec![1, 2, 3];
        assert_eq!(neighbour(&ws, 2), 1);
        assert_eq!(neighbour(&ws, 1), 2);
        ws.windows = vec![1];
        assert_eq!(neighbour(&ws, 1), 0);
    }

    #[test]
    fn a_stretched_drawer_gives_less_and_less_and_bounces_back() {
        assert_eq!(stretch_px(0), 0.0);
        assert!(stretch_px(50) - stretch_px(0) > stretch_px(100) - stretch_px(50));
        assert_eq!(spring(0.0), 1.0);
        assert!(spring(0.5) < 0.0, "past its place");
        assert_eq!(spring(1.0), 0.0);
    }

    #[test]
    fn a_vertical_swipe_goes_to_the_drawer_or_the_view() {
        // Drawer on "down".
        assert_eq!(owner(true, 1, false, false, 1), OPENING);
        assert_eq!(owner(true, 1, false, false, -1), NOT_OURS);
        assert_eq!(owner(true, 1, false, true, 1), NOT_OURS, "the view is up");
        assert_eq!(owner(true, 1, true, false, -1), CLOSING);
        assert_eq!(owner(true, 1, true, false, 1), STRETCHING);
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
