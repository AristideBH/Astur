//! Throwaway trial: the bar's full screen workspace overview in Rust, to
//! compare with the QML one. A program of its own; Astur is only asked what is
//! on which workspace, and told where to go.
//!
//! `astur-overview`            opens once, exits when closed
//! `astur-overview --resident` stays: Win+Tab (claimed from Astur, given back
//! on exit) or Ctrl+Alt+O opens; Delete or Win+Q closes the window chosen
//! The pointer: click goes, middle click closes, a window dragged onto another
//! card (or "Move to drawer") moves there, the wheel scrolls the row.
//! `--held <x>,<y>` as if files were held there as it opens, for tests
//! `--dock <file>` the bar's settings  `--away` off screen, takes no focus, for tests
//! `--url ws://…`  another server    `--fake-server <port>`  test windows
//! `--bench <n>`   n openings, timings to `--out <file>`
//! `--shot <file>` a picture of the view `--at <ms>` after opening, then exits
//! `--render <png>` draws the view off screen (`--at <percent>` of the way in,
//! `--tab <n>` presses), thumbnails as flat blocks: for a locked screen

#![windows_subsystem = "windows"]

mod drag_card;
mod fake;
mod files;
mod flyout;
mod layer;
mod model;
mod signals;
mod window;

use model::{Item, Rect, Settings, Workspace};
use signals::Signal;
use std::cell::RefCell;
use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Instant;
use tungstenite::{Message, WebSocket};
use windows::core::{w, Interface, HSTRING};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, CreateMutexW, GetCurrentProcess, GetCurrentThreadId, OpenProcess,
    WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The bar's glide time.
const GLIDE_MS: f32 = 340.0;
const HOTKEY: i32 = 1;
/// The bar's keys for the view, forwards and backwards.
const CHORD: i32 = 2;
const TIMER_CHORD: usize = 5;
const TIMER_HOLD: usize = 6;
/// Files off a grown card this long put it back.
const TIMER_BACK: usize = 7;
const BACK_MS: u32 = 400;
/// How much of a card not grown is taken away.
const DIMMED: f32 = 0.55;
/// The bar's `motionTime`.
const ZOOM_MS: f32 = 160.0;
/// A button held this long on a badge lists the layouts.
const HOLD_MS: u32 = 500;
/// "switch" mode: a Win+Tab let go before this shows no view.
const QUICK_TAP_MS: u32 = 250;
/// A window asked to close that is still there comes back after this.
const RETURN_MS: u64 = 1500;
const TIMER_SHOW: usize = 1;
const TIMER_RETURN: usize = 2;
/// The view made again once the server has moved a window.
const TIMER_MOVED: usize = 3;
const TIMER_DWELL: usize = 4;
/// Files resting this long on a window or a card open it.
const DWELL_MS: f32 = 800.0;
/// A ring takes this long to grow out.
const GROW_MS: f32 = 180.0;
/// Escape, ours while the view is up, whoever has the keyboard.
const ESCAPE_KEY: i32 = 0x5E5C;
const DRAWER_OPEN: &str = "command drawer open";
/// Astur's drawer: the give's way back.
const SPRING_MS: f32 = 260.0;

struct Stretch {
    give: f32,
    let_go: Option<Instant>,
}

struct Ground {
    bitmap: ID2D1Bitmap,
    pixels: Vec<u8>,
    size: (u32, u32),
}

/// Let go: back to 0, a little past it, then still. The drawer's own curve.
fn spring(t: f32) -> f32 {
    if t >= 1.0 {
        return 0.0;
    }
    (-4.0 * t).exp() * (1.5 * std::f32::consts::PI * t).cos()
}

/// `drawer_blur` and `drawer_dim` of astur.conf, with Astur's defaults: the
/// dim as an alpha, None without the blur.
fn drawer_glass() -> Option<u32> {
    let text = std::env::var_os("APPDATA")
        .and_then(|d| std::fs::read_to_string(std::path::Path::new(&d).join("astur/astur.conf")).ok())
        .unwrap_or_default();
    let value = |key: &str| {
        text.lines().rev().find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == key).then(|| v.trim().to_string())
        })
    };
    if value("drawer_blur").is_some_and(|v| v != "true") {
        return None;
    }
    let dim: u32 = value("drawer_dim").and_then(|v| v.parse().ok()).unwrap_or(40);
    // Darkened by half at most, as Astur does under a blur.
    Some((dim.min(90) * 255 / 100).min(128))
}
/// A swipe that says nothing more for this long closes the view.
const STALE_S: u64 = 5;
/// The card's ground takes this long to the next, as the bar's plate.
const PLATE_MS: f32 = 120.0;
/// Blocks take this long to their places in a new layout.
const MORPH_MS: f32 = 160.0;
/// A resized app has drawn itself by then, and its live image comes back over
/// its still in this long.
const THAW_MS: f32 = 350.0;
const THAW_FADE_MS: f32 = 100.0;
/// Astur has applied a layout by then.
const LAYOUT_MS: u32 = 120;
/// How far off the desktop `--away` puts the view.
const AWAY: f32 = -30000.0;

enum Event {
    /// The key, and whether it repeats.
    Key(u16, bool),
    Move(f32, f32),
    Down(f32, f32),
    Click(f32, f32),
    Middle(f32, f32),
    Right(f32, f32),
    Lost,
    Wheel(f32),
    Inactive,
    Hotkey,
    /// The bar's keys, 1 or -1.
    Chord(isize),
    Signals,
    Timer(usize),
    /// Files held over the view.
    Files(f32, f32),
    FilesGone,
    /// A button down on the desktop while a panel is open, in screen pixels.
    Outside(f32, f32),
}

const WM_OUTSIDE: u32 = WM_APP + 7;
static OUTSIDE_HOOK: AtomicIsize = AtomicIsize::new(0);
static OUTSIDE_FOR: AtomicIsize = AtomicIsize::new(0);

/// Sees every press while a panel is open: a bar takes no focus, so the panel
/// is not told of a click on it, its see-through sides included. Nothing is
/// eaten.
unsafe extern "system" fn outside_hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    let msg = w.0 as u32;
    if code == HC_ACTION as i32 && matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
        let at = (*(l.0 as *const MSLLHOOKSTRUCT)).pt;
        // Two signed halves, as a mouse message has them.
        let l = ((at.y as u16 as u32) << 16) | at.x as u16 as u32;
        let window = HWND(OUTSIDE_FOR.load(Ordering::Relaxed) as *mut core::ffi::c_void);
        let _ = PostMessageW(window, WM_OUTSIDE, WPARAM(0), LPARAM(l as isize));
    }
    CallNextHookEx(None, code, w, l)
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

fn push(e: Event) {
    EVENTS.with(|q| q.borrow_mut().push(e));
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let x = (l.0 & 0xffff) as u16 as i16 as f32;
    let y = ((l.0 >> 16) & 0xffff) as u16 as i16 as f32;
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => push(Event::Key(w.0 as u16, l.0 & (1 << 30) != 0)),
        WM_MOUSEMOVE => push(Event::Move(x, y)),
        WM_LBUTTONDOWN => push(Event::Down(x, y)),
        WM_LBUTTONUP => push(Event::Click(x, y)),
        WM_MBUTTONUP => push(Event::Middle(x, y)),
        WM_RBUTTONUP => push(Event::Right(x, y)),
        WM_CAPTURECHANGED => push(Event::Lost),
        WM_MOUSEWHEEL => push(Event::Wheel(((w.0 >> 16) as u16 as i16) as f32 / 120.0)),
        WM_ACTIVATE if w.0 & 0xffff == 0 => push(Event::Inactive),
        WM_HOTKEY => push(match w.0 as i32 {
            CHORD => Event::Chord(1),
            ESCAPE_KEY => Event::Key(VK_ESCAPE.0, false),
            n if n == CHORD + 1 => Event::Chord(-1),
            _ => Event::Hotkey,
        }),
        signals::WM_SIGNAL => push(Event::Signals),
        WM_OUTSIDE => push(Event::Outside(x, y)),
        files::WM_FILES => push(if w.0 != 0 {
            Event::Files(x, y)
        } else {
            Event::FilesGone
        }),
        WM_TIMER => push(Event::Timer(w.0)),
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(h, None);
            return LRESULT(0);
        }
        _ => return DefWindowProcW(h, msg, w, l),
    }
    LRESULT(0)
}

fn rgb(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn white(a: f32) -> D2D1_COLOR_F {
    rgb(1.0, 1.0, 1.0, a)
}

fn d2d(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.x + r.w,
        bottom: r.y + r.h,
    }
}

fn rounded(r: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: d2d(r),
        radiusX: radius,
        radiusY: radius,
    }
}

fn win_rect(r: Rect) -> RECT {
    RECT {
        left: r.x.round() as i32,
        top: r.y.round() as i32,
        right: (r.x + r.w).round() as i32,
        bottom: (r.y + r.h).round() as i32,
    }
}

struct Live {
    thumb: isize,
    size: SIZE,
}

impl Drop for Live {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.thumb);
        }
    }
}

/// The left button held on a window: a click until the pointer moves away.
struct Grab {
    space: usize,
    window: usize,
    from: (f32, f32),
    at: (f32, f32),
    dragging: bool,
}

/// Pictures of the windows Astur is resizing, shown in place of the live ones
/// while their apps draw themselves again.
struct Frozen {
    since: Instant,
    /// The stills are on screen under the live images, which may go.
    covering: bool,
    /// By handle, with the part of the picture that is the window.
    stills: std::collections::HashMap<isize, (ID2D1Bitmap, Rect)>,
}

impl Frozen {
    /// How much the live image is back over its still.
    fn thawed(&self) -> f32 {
        ((self.since.elapsed().as_secs_f32() * 1000.0 - THAW_MS) / THAW_FADE_MS).clamp(0.0, 1.0)
    }
}

/// The card's ground on its way to the card in hand.
struct Plate {
    from: Rect,
    to: Rect,
    since: Instant,
}

/// Windows on their way from where a layout had them.
struct Morph {
    /// One let go over other cards: not cut to its own until it has landed.
    free: Option<isize>,
    since: Instant,
    /// Each window's block as it was, by handle.
    from: std::collections::HashMap<isize, Rect>,
}

/// A card's list of layouts.
struct Menu {
    space: usize,
    rows: Vec<String>,
    current: Option<usize>,
    /// 0 the badge, 1 the list.
    grown: model::Tween,
    /// The plate under the current row, in rows.
    plate: model::Tween,
}

/// The view as a panel out of the bar's button.
struct Panel {
    ask: flyout::Ask,
    /// In the window's pixels, at rest.
    rect: Rect,
    /// What was behind the window, and the same blurred, for the glass.
    behind: Option<ID2D1Bitmap>,
    glass: Option<ID2D1Bitmap>,
    /// The glass again, for the corners painted over the thumbnails.
    glass_pixels: Option<(Vec<u8>, u32, u32)>,
    /// Where the row lies at rest.
    origin: (f32, f32),
}

/// A window's ring, growing out of it or back.
struct Glow {
    handle: isize,
    out: model::Tween,
    alpha: model::Tween,
}

/// Files resting on something that will open.
struct Dwell {
    /// The item under them, if any, and the card.
    on: (Option<usize>, usize),
    since: Instant,
}

/// A card grown under files, to choose among its windows; or on its way back.
struct Zoom {
    space: usize,
    /// The cards as they were.
    was: Vec<model::Card>,
    from: Vec<model::Card>,
    to: Vec<model::Card>,
    /// How dimmed each card is, and was as the move began.
    dim: Vec<f32>,
    dim_from: Vec<f32>,
    since: Instant,
    back: bool,
    /// Files have been over the grown card: leaving it goes back.
    entered: bool,
}

struct View {
    spaces: Vec<(Rect, Workspace)>,
    list: Vec<Item>,
    cards: Vec<model::Card>,
    row_w: f32,
    /// Where the row's left and top are in the window, before scrolling.
    origin: (f32, f32),
    /// Per window of each space.
    live: Vec<Vec<Option<Live>>>,
    icons: Vec<Vec<Option<ID2D1Bitmap>>>,
    /// The same pictures, for the labels' window, which draws with its own.
    sources: Vec<Vec<Option<IWICBitmapSource>>>,
    chosen: usize,
    /// The pointer is on a card beside its windows: the workspace is chosen.
    whole: bool,
    /// The window registered again to lie on top, as (card, window).
    raised: Option<(usize, usize)>,
    scroll: f32,
    slides: Vec<f32>,
    /// The workspace whose windows glide between the screen and its card.
    anchor: usize,
}

enum Phase {
    Opening(Instant),
    Open,
    /// Four fingers have it this far in, since they last said so.
    Held(f32, Instant),
    /// Sent once the windows have landed.
    Closing(Instant, Option<String>),
}

#[derive(Default)]
struct Timing {
    open_ms: Vec<f32>,
    query_ms: Vec<f32>,
    frames_ms: Vec<f32>,
    /// Drawing commands and thumbnail updates, then the present (which waits
    /// for the screen).
    draw_ms: Vec<f32>,
    present_ms: Vec<f32>,
    thumbs: (usize, usize),
    labels_ms: Vec<f32>,
}

/// A "switch" mode Win+Tab not shown yet.
struct Pending {
    direction: isize,
    /// Further presses, to apply when it shows.
    steps: isize,
}

struct App {
    hwnd: HWND,
    url: String,
    socket: Option<WebSocket<TcpStream>>,
    factory: ID2D1Factory,
    target: Option<ID2D1RenderTarget>,
    /// Off screen drawing goes into this picture instead of the window.
    offscreen: Option<IWICBitmap>,
    render: bool,
    /// Take the bar's picture even off screen (`--bar`).
    bar_wanted: bool,
    brush: Option<ID2D1SolidColorBrush>,
    text: IDWriteTextFormat,
    centred: IDWriteTextFormat,
    wic: IWICImagingFactory,
    wallpaper: Option<ID2D1Bitmap>,
    /// The desktop's picture as it was loaded.
    wallpaper_path: String,
    /// The cards' pictures, decoded once, and as the target has them.
    pictures: std::collections::HashMap<String, Option<IWICBitmapSource>>,
    bitmaps: std::collections::HashMap<String, ID2D1Bitmap>,
    /// The window's place on the desktop.
    screen: Rect,
    scale: f32,
    view: Option<View>,
    phase: Phase,
    last_frame: Option<Instant>,
    rest_pointer: Option<(f32, f32)>,
    timing: Timing,
    log: Option<String>,
    write: IDWriteFactory,
    away: bool,
    dock: String,
    settings: Settings,
    /// The server takes `--keep-cursor` on a focus.
    keep_cursor: bool,
    /// The claiming connection's events, and what is said to it.
    events: std::sync::mpsc::Receiver<Signal>,
    writer: signals::Writer,
    /// Win is held since a Win+Tab, and its release still counts.
    held: bool,
    presses: usize,
    pending: Option<Pending>,
    /// The pointer made the choice.
    leading: bool,
    grab: Option<Grab>,
    server: model::Server,
    menu: Option<Menu>,
    /// The badge the button is held on; `Err`: its list is already open.
    badge_held: Option<Result<usize, ()>>,
    dwell: Option<Dwell>,
    /// Where the pointer was as the view changed under files.
    rest: Option<(f32, f32)>,
    zoom: Option<Zoom>,
    /// Files are off the grown card, TIMER_BACK running.
    leaving: bool,
    /// Where files were last.
    files: (f32, f32),
    /// `--held`: stands for the pointer and its button.
    held_at: Option<(f32, f32)>,
    /// Over the thumbnails too: the layouts' list, the files' ring.
    over: Option<layer::Layer>,
    /// The first sight of dragged files is written down once per drag.
    files_seen: bool,
    /// The screen's last row, which the view leaves free.
    edge: Option<layer::Layer>,
    /// A swipe to open an open view: the cards give, then spring back.
    stretch: Option<Stretch>,
    /// How far the cards now stand from their place for it.
    stretched: f32,
    /// The drawer's blur and dim over the screen, shrunk; None without it.
    ground: Option<Ground>,
    /// Where YASB's bar is in its picture, to cut the picture to it.
    bar_shape: Option<Rect>,
    /// On the way out, fading, while the drawer comes up underneath.
    to_drawer: bool,
    /// The rings over the thumbnails, and what they were drawn for.
    ring_layer: Option<layer::Layer>,
    ringed: Vec<u32>,
    glows: Vec<Glow>,
    /// Set as a view opens: its rings show whole at once.
    fresh: bool,
    /// Each card's badge width, by workspace name.
    badges: std::collections::HashMap<String, model::Tween>,
    morph: Option<Morph>,
    frozen: Option<Frozen>,
    plate: Option<Plate>,
    /// The other card a window is carried over, and since when.
    aim: Option<(usize, Instant)>,
    /// Since the window in hand left its place.
    lifted: Instant,
    /// A window let go, held where it was until Astur has moved it.
    dropped: Option<(isize, Rect)>,
    /// How far "Move to drawer" is in.
    tray_in: model::Tween,
    wallpaper_source: Option<IWICBitmapSource>,
    /// Thumbnails of a view being made again, by handle: one registered anew
    /// shows the background until its first frame.
    spare: std::collections::HashMap<isize, Live>,
    /// Each screen's cards' area beside its whole one.
    full: Vec<(Rect, Rect)>,
    /// Each window's app, by handle.
    apps: std::collections::HashMap<isize, String>,
    /// Asked for by the next opening, and the one on screen.
    asked: Option<flyout::Ask>,
    panel: Option<Panel>,
    /// When a press outside last closed a panel: the bar's button, pressed,
    /// must not open it again.
    left_at: Option<Instant>,
    /// The list on its way back into its badge.
    closing_menu: Option<Menu>,
    /// The bar as it was as the view opened, and its height.
    bar: Option<(ID2D1Bitmap, f32)>,
    bar_height: f32,
    dark: bool,
    /// Where the pointer is, while it leads: a scrolled plan follows it.
    pointer: Option<(f32, f32)>,
    /// The pointer is on the close button.
    on_cross: bool,
    glyphs: std::collections::HashMap<&'static str, ID2D1PathGeometry>,
    /// The scale the text formats were made for.
    text_scale: f32,
    /// Where the row was left by the wheel or the pointer; None: it follows the choice.
    wanted: Option<f32>,
    /// Windows asked to close, and when to show them again if still there.
    gone: Vec<(isize, Instant)>,
    layer: Option<layer::Layer>,
    /// What the labels on screen were drawn for, and since when.
    labelled: Option<(u64, Vec<u32>, Instant)>,
    /// Counts the views built.
    generation: u64,
}

impl App {
    fn note(&self, line: &str) {
        if let Some(path) = &self.log {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(f, "{line}");
            }
        }
    }

    fn ask(&mut self, command: &str) -> Option<String> {
        for _ in 0..2 {
            if self.socket.is_none() {
                self.socket = connect(&self.url);
            }
            let socket = self.socket.as_mut()?;
            if socket.send(Message::Text(command.into())).is_ok() {
                loop {
                    match socket.read() {
                        Ok(Message::Text(t)) => {
                            let t = t.to_string();
                            if t.contains("client_response") {
                                return Some(t);
                            }
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            }
            // The server restarted: once more on a new connection.
            self.socket = None;
        }
        None
    }

    /// What the bar's settings say now.
    fn read_settings(&mut self) {
        self.settings = model::settings(&std::fs::read_to_string(&self.dock).unwrap_or_default());
        self.dark = self.settings.dark.unwrap_or_else(windows_dark);
    }

    /// The workspaces as the server has them now.
    fn workspaces(&mut self) -> Vec<(Rect, Workspace)> {
        let start = Instant::now();
        let reply = self.ask("query monitors").unwrap_or_default();
        self.timing
            .query_ms
            .push(start.elapsed().as_secs_f32() * 1000.0);
        self.keep_cursor = reply.contains("\"--keep-cursor\"");
        self.server = model::server(&reply);
        self.server.hidden_count = self
            .settings
            .hidden_count
            .unwrap_or(self.server.hidden_count);
        self.server.minimized = self.settings.minimized.unwrap_or(self.server.minimized);
        let gone: Vec<isize> = self.gone.iter().map(|g| g.0).collect();
        let mut spaces = model::spaces(&model::parse(&reply, self.settings.empty, &gone));
        // The cards show their screens without the bar's strip.
        self.full.clear();
        for (area, _) in &mut spaces {
            let cut = match self.full.iter().find(|(_, full)| full == area) {
                Some(known) => known.0,
                None => {
                    let (work, bars) = unsafe { window::work_and_bars(*area) };
                    let cut = model::cropped(*area, work, &bars);
                    self.full.push((cut, *area));
                    cut
                }
            };
            *area = cut;
        }
        spaces
    }

    /// The whole screen of which `area` is what the cards show.
    fn whole(&self, area: Rect) -> Rect {
        self.full
            .iter()
            .find(|(cut, _)| *cut == area)
            .map_or(area, |f| f.1)
    }

    /// A view of the workspaces, its thumbnails registered. `placing`: the
    /// window's place is worked out for it too.
    unsafe fn gather(&mut self, placing: bool) -> Option<View> {
        let spaces = self.workspaces();
        if spaces.is_empty() {
            self.note("nothing to show: no server, or no window");
            return None;
        }
        // Something in hand: the screen it is over, whatever has the focus.
        let under = (placing && self.asked.is_none() && !self.away)
            .then(carried_at)
            .flatten()
            .and_then(|(x, y)| {
                spaces
                    .iter()
                    .position(|(a, s)| s.displayed && self.whole(*a).has(x, y))
            });
        let anchor = under
            .or_else(|| spaces.iter().position(|(_, s)| s.focused))
            .or_else(|| spaces.iter().position(|(_, s)| s.displayed))
            .unwrap_or(0);
        let (cards, row_w, _, origin) = match self.asked {
            // A view made again keeps its panel as it is.
            Some(_) if !placing && self.panel.is_some() => {
                let origin = self.panel.as_ref().map_or((0.0, 0.0), |p| p.origin);
                let monitor = self.monitor_of(self.asked?.button).0;
                let (cards, w, h) = model::row_in(&spaces, self.panel_room(monitor), self.scale);
                (cards, w, h, origin)
            }
            Some(ask) => self.place_panel(ask, &spaces),
            None => {
                if placing {
                    self.panel = None;
                    self.place(self.whole(spaces[anchor].0));
                }
                let local = Rect::new(0.0, 0.0, self.screen.w, self.screen.h);
                let (cards, row_w, row_h) = model::row(&spaces, local, self.scale);
                let origin = (
                    ((self.screen.w - row_w) / 2.0)
                        .max(24.0 * self.scale)
                        .round(),
                    ((self.screen.h - row_h) / 2.0).round(),
                );
                (cards, row_w, row_h, origin)
            }
        };
        let target = self.render_target();
        if let Some(t) = &target {
            self.load_pictures(t, &spaces);
        }
        let (mut live, mut icons, mut sources) = (Vec::new(), Vec::new(), Vec::new());
        let (mut shown, mut total) = (0, 0);
        for (_, space) in &spaces {
            let (mut i, mut s) = (Vec::new(), Vec::new());
            let mut l: Vec<Option<Live>> = space
                .windows
                .iter()
                .map(|w| self.spare.remove(&w.handle))
                .collect();
            for w in model::levels(&space.windows) {
                if l[w].is_none() {
                    let source = HWND(space.windows[w].handle as *mut core::ffi::c_void);
                    l[w] = crate::live(self.hwnd, source);
                }
            }
            total += l.len();
            shown += l.iter().flatten().count();
            for window in &space.windows {
                let source = HWND(window.handle as *mut core::ffi::c_void);
                self.apps.entry(window.handle).or_insert_with(|| {
                    window::app_name(source, &window.process, &window.title)
                });
                let icon = self.icon(source);
                i.push(
                    target
                        .as_ref()
                        .zip(icon.as_ref())
                        .and_then(|(t, icon)| t.CreateBitmapFromWicBitmap(icon, None).ok()),
                );
                s.push(icon);
            }
            live.push(l);
            icons.push(i);
            sources.push(s);
        }
        self.timing.thumbs = (shown, total);
        let list = model::items(&spaces);
        let chosen = under
            .and_then(|a| list.iter().position(|i| i.space == a))
            .unwrap_or_else(|| model::initial(&spaces, &list));
        let slides = vec![0.0; spaces.len()];
        self.generation += 1;
        Some(View {
            spaces,
            list,
            cards,
            row_w,
            origin,
            live,
            icons,
            sources,
            chosen,
            whole: false,
            raised: None,
            scroll: 0.0,
            slides,
            anchor,
        })
    }

    /// Show the view, on the window used before; `direction` -1: on the last
    /// one; then `steps` further. False when there is nothing to show.
    unsafe fn open(&mut self, direction: isize, steps: isize) -> bool {
        if self.view.is_some() {
            return true;
        }
        let start = Instant::now();
        self.read_settings();
        // Asked again: a handle may be another program's by now.
        self.apps.clear();
        let Some(mut view) = self.gather(true) else {
            return false;
        };
        let len = view.list.len();
        if direction < 0 {
            view.chosen = len - 1;
        }
        view.chosen = model::step(len, view.chosen, steps);
        self.view = Some(view);
        self.fresh = true;
        self.badges.clear();
        self.morph = None;
        self.frozen = None;
        self.spare.clear();
        self.plate = None;
        self.aim = None;
        self.dropped = None;
        self.tray_in = model::Tween::still(0.0);
        self.grab = None;
        self.menu = None;
        self.closing_menu = None;
        self.badge_held = None;
        self.dwell = None;
        self.wanted = None;
        self.rest_pointer = None;
        self.pointer = None;
        self.on_cross = false;
        self.leading = false;
        self.reveal_step(true, 0.0);
        files::look(drag_card::Look {
            dark: self.dark,
            tint: self.settings.look.tint,
            scale: self.scale,
        });
        self.bar = None;
        self.bar_shape = None;
        self.ground = None;
        self.stretch = None;
        self.stretched = 0.0;
        self.to_drawer = false;
        if self.panel.is_none() && (self.bar_wanted || (!self.render && !self.away)) {
            self.shoot_ground();
        }
        if self.panel.is_some() {
            self.shoot_behind();
        } else if (self.bar_wanted || (!self.render && !self.away)) && !self.settings.keep_bar {
            self.shoot_bar();
        }
        // Opened under files in hand: where they are does not count yet.
        self.rest = self.held_pointer();
        if self.rest.is_some() {
            self.note("opened with a button held");
            self.files_seen = false;
        }
        self.zoom = None;
        self.leaving = false;
        // Its first frame is drawn before it is seen.
        cloak(self.hwnd, true);
        let quiet = if self.away {
            SWP_NOACTIVATE
        } else {
            SET_WINDOW_POS_FLAGS(0)
        };
        let _ = SetWindowPos(
            self.hwnd,
            HWND_TOPMOST,
            (self.screen.x + self.away_by()) as i32,
            self.screen.y as i32,
            self.screen.w as i32,
            self.screen.h as i32,
            SWP_SHOWWINDOW | quiet,
        );
        self.phase = Phase::Opening(Instant::now());
        self.draw(0.0);
        let _ = DwmFlush();
        cloak(self.hwnd, false);
        raise_drag_image();
        self.timing
            .open_ms
            .push(start.elapsed().as_secs_f32() * 1000.0);
        if !self.away && !take_focus(self.hwnd) {
            self.note("Windows refused the focus: the keys go elsewhere");
        }
        if !self.away {
            let key = u32::from(VK_ESCAPE.0);
            let _ = RegisterHotKey(self.hwnd, ESCAPE_KEY, MOD_NOREPEAT, key);
        }
        raise_drag_image();
        self.watch_outside(self.panel.is_some());
        signals::say(&self.writer, "command swipe_capture on");
        self.phase = Phase::Opening(Instant::now());
        self.last_frame = None;
        self.note_choice("shown");
        true
    }

    /// The bar's overshoot in pixels, as a share of the way the cards glide.
    fn over_by(&self) -> f32 {
        self.settings.spring * self.scale / (self.screen.w * 0.6).max(1.0)
    }

    fn watch_outside(&self, on: bool) {
        unsafe {
            let hook = OUTSIDE_HOOK.swap(0, Ordering::Relaxed);
            if hook != 0 {
                let _ = UnhookWindowsHookEx(HHOOK(hook as *mut core::ffi::c_void));
            }
            if on && !self.away {
                OUTSIDE_FOR.store(self.hwnd.0 as isize, Ordering::Relaxed);
                let module = GetModuleHandleW(None).unwrap_or_default();
                match SetWindowsHookExW(WH_MOUSE_LL, Some(outside_hook), module, 0) {
                    Ok(h) => OUTSIDE_HOOK.store(h.0 as isize, Ordering::Relaxed),
                    Err(e) => self.note(&format!("clicks on the bar are not seen: {e}")),
                }
            }
        }
    }

    fn away_by(&self) -> f32 {
        if self.away {
            AWAY
        } else {
            0.0
        }
    }

    fn shown(&self) -> bool {
        self.view.is_some() && !matches!(self.phase, Phase::Closing(..))
    }

    fn note_choice(&self, what: &str) {
        if let Some(v) = self.view.as_ref() {
            let item = v.list[v.chosen];
            let space = &v.spaces[item.space].1;
            let title = item.window.map_or("", |w| space.windows[w].title.as_str());
            self.note(&format!(
                "{what}: {} spaces, {} items, chosen {} on {} {title}",
                v.spaces.len(),
                v.list.len(),
                v.chosen,
                space.name
            ));
        }
    }

    /// The view made again from what the server says, the choice kept.
    unsafe fn rebuild(&mut self, chosen: Option<String>) {
        if !self.shown() {
            return;
        }
        self.stay();
        self.zoom = None;
        let Some(old) = self.view.as_ref() else {
            return;
        };
        let chosen = chosen.unwrap_or_else(|| key_of(old, old.chosen));
        let anchor = old.spaces[old.anchor].1.name.clone();
        let slides: Vec<(String, f32)> = old
            .spaces
            .iter()
            .zip(&old.slides)
            .map(|((_, s), slide)| (s.name.clone(), *slide))
            .collect();
        let (scroll, at, whole) = (old.scroll, old.chosen, old.whole);
        // Where each block is now: they glide from there.
        let mut from = std::collections::HashMap::new();
        for (space, (_, s)) in old.spaces.iter().enumerate() {
            for (w, window) in s.windows.iter().enumerate() {
                from.insert(window.handle, self.block_of(old, space, w).0);
            }
        }
        let free = self.dropped.take().map(|d| d.0);
        // The new view stands in its place: any give is added again from there.
        self.stretched = 0.0;
        self.drop_grab();
        self.close_menu();
        self.end_dwell();
        if let Some(old) = self.view.as_mut() {
            for ((_, s), lives) in old.spaces.iter().zip(&mut old.live) {
                for (w, kept) in s.windows.iter().zip(lives) {
                    if let Some(kept) = kept.take() {
                        self.spare.insert(w.handle, kept);
                    }
                }
            }
        }
        let Some(mut v) = self.gather(false) else {
            return;
        };
        // Those of windows gone.
        self.spare.clear();
        v.anchor = v
            .spaces
            .iter()
            .position(|(_, s)| s.name == anchor)
            .unwrap_or(0);
        v.chosen = (0..v.list.len())
            .find(|i| key_of(&v, *i) == chosen)
            .unwrap_or(at.min(v.list.len() - 1));
        v.scroll = scroll;
        v.whole = whole;
        for (space, (_, s)) in v.spaces.iter().enumerate() {
            if let Some((_, slide)) = slides.iter().find(|(name, _)| *name == s.name) {
                v.slides[space] = *slide;
            }
        }
        self.view = Some(v);
        self.morph = self.settings.animations.then(|| Morph {
            free,
            since: Instant::now(),
            from,
        });
        self.last_frame = None;
        // At once, or the new thumbnails show a frame late.
        if matches!(self.phase, Phase::Open) {
            self.draw(1.0);
        }
        // Timed from that frame: drawing new thumbnails takes a while.
        if let Some(m) = self.morph.as_mut() {
            m.since = Instant::now();
        }
        self.note_choice("rebuilt");
    }

    /// The chosen window over the ones it overlaps, the rest back in order.
    unsafe fn restack(&mut self) {
        let hwnd = self.hwnd;
        let Some(v) = self.view.as_mut() else { return };
        let item = v.list[v.chosen];
        let want = item
            .window
            .filter(|_| !v.whole)
            .map(|w| (item.space, w))
            .filter(|&(space, w)| overlaps(v, space, w));
        if want == v.raised {
            return;
        }
        let spaces = [v.raised.map(|r| r.0), want.map(|r| r.0)];
        v.raised = want;
        for space in 0..v.spaces.len() {
            if spaces.contains(&Some(space)) {
                let top = want.filter(|r| r.0 == space).map(|r| r.1);
                v.live[space] = register(hwnd, &v.spaces[space].1.windows, top);
            }
        }
    }

    /// Ask the chosen window to close; the view stays, without it.
    unsafe fn close_chosen(&mut self) {
        if !self.shown() {
            return;
        }
        let Some(v) = self.view.as_ref() else { return };
        let item = v.list[v.chosen];
        let Some(w) = picked(v, item.space) else {
            return;
        };
        let space = &v.spaces[item.space].1;
        let handle = space.windows[w].handle;
        let title = space.windows[w].title.clone();
        let next = if v.chosen + 1 < v.list.len() {
            v.chosen + 1
        } else {
            v.chosen.saturating_sub(1)
        };
        let key = if next == v.chosen {
            format!("space:{}", space.name)
        } else {
            key_of(v, next)
        };
        self.note(&format!("close: {title}"));
        // Letting go of Win after a close does nothing.
        self.held = false;
        let _ = PostMessageW(
            HWND(handle as *mut core::ffi::c_void),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        );
        self.gone.push((
            handle,
            Instant::now() + std::time::Duration::from_millis(RETURN_MS),
        ));
        SetTimer(self.hwnd, TIMER_RETURN, 250, None);
        self.rebuild(Some(key));
    }

    /// "switch" mode, let go before the view showed: to the window at once.
    fn quick_switch(&mut self, direction: isize) {
        let spaces = self.workspaces();
        let list = model::items(&spaces);
        if list.is_empty() {
            return;
        }
        let at = if direction < 0 {
            list.len() - 1
        } else {
            model::initial(&spaces, &list)
        };
        let command = command_for(&spaces[list[at].space].1, list[at].window);
        self.note(&format!("sent without the view: {command}"));
        let _ = self.ask(&command);
    }

    /// The pending "switch" mode view, shown.
    unsafe fn show_pending(&mut self) {
        let _ = KillTimer(self.hwnd, TIMER_SHOW);
        if let Some(p) = self.pending.take() {
            if !self.open(p.direction, p.steps) {
                self.held = false;
            }
        }
    }

    fn drop_pending(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_SHOW);
        }
        self.pending = None;
    }

    /// Astur's Win+Tab, as the bar's view takes it.
    unsafe fn heard(&mut self, signal: Signal) {
        match signal {
            Signal::Note(text) => self.note(&text),
            Signal::Press {
                shift, first: true, ..
            } => {
                let direction = if shift { -1 } else { 1 };
                if matches!(self.phase, Phase::Closing(..)) {
                    if let Phase::Closing(_, command) =
                        std::mem::replace(&mut self.phase, Phase::Open)
                    {
                        self.finish(command);
                    }
                }
                if self.view.is_some() {
                    // A first press on a view left open closes it.
                    self.send_away(None, None);
                    return;
                }
                self.presses = 1;
                self.held = true;
                self.read_settings();
                if self.settings.release == "switch" {
                    self.pending = Some(Pending {
                        direction,
                        steps: 0,
                    });
                    SetTimer(self.hwnd, TIMER_SHOW, QUICK_TAP_MS, None);
                } else if !self.open(direction, 0) {
                    self.held = false;
                }
            }
            Signal::Press { shift, repeat, .. } => {
                if !self.held {
                    return;
                }
                let direction = if shift { -1 } else { 1 };
                if let Some(p) = self.pending.as_mut() {
                    p.steps += direction;
                    self.presses += 1;
                    self.show_pending();
                } else if self.shown() && !(self.leading && repeat) {
                    self.presses += 1;
                    self.leading = false;
                    self.wanted = None;
                    self.pointer = None;
                    if let Some(v) = self.view.as_mut() {
                        advance(v, direction);
                    }
                    self.last_frame = None;
                    self.note_choice("stepped");
                }
            }
            Signal::Release => {
                if !std::mem::take(&mut self.held) {
                    return;
                }
                if let Some(p) = self.pending.take() {
                    self.drop_pending();
                    self.quick_switch(p.direction);
                } else if self.shown() && model::releases(&self.settings.release, self.presses) {
                    self.go();
                }
            }
            Signal::Close => self.close_chosen(),
            Signal::Layout(layout) => self.shortcut_layout(&layout),
            Signal::Drawer => {
                if self.shown() {
                    self.send_away(Some(DRAWER_OPEN.into()), None);
                }
            }
            Signal::Swipe(by) => {
                if !self.shown() || self.grab.as_ref().is_some_and(|g| g.dragging) {
                    return;
                }
                if let Some(v) = self.view.as_mut() {
                    v.chosen = model::space_step(&v.spaces, &v.list, v.chosen, by);
                    v.whole = false;
                    self.wanted = None;
                    self.leading = false;
                    self.last_frame = None;
                    self.note_choice("swiped");
                }
            }
            Signal::Vertical(dir) => self.swiped_vertically(dir),
            Signal::Progress(dir, value) => self.swipe_progress(dir, value),
            Signal::SwipeCancel(dir) => self.swipe_cancel(dir),
            Signal::Open {
                toggle,
                workspace,
                panel,
            } => self.commanded(toggle, workspace, panel),
            Signal::Cancel => {
                if std::mem::take(&mut self.held) {
                    self.drop_pending();
                    self.send_away(None, None);
                }
            }
            Signal::Lost => {
                self.held = false;
                self.drop_pending();
            }
        }
    }

    /// `command overview open|toggle`: the view, on `workspace`'s window used
    /// last when one is named.
    unsafe fn commanded(
        &mut self,
        toggle: bool,
        workspace: Option<String>,
        panel: Option<flyout::Ask>,
    ) {
        // The press on the button closed the panel before the bar asked.
        let left = self.left_at.take();
        if toggle && left.is_some_and(|at| at.elapsed().as_millis() < 400) {
            return;
        }
        if matches!(self.phase, Phase::Closing(..)) {
            if let Phase::Closing(_, command) = std::mem::replace(&mut self.phase, Phase::Open) {
                self.finish(command);
            }
        }
        if self.view.is_some() && toggle {
            self.send_away(None, None);
            return;
        }
        if self.view.is_none() {
            self.held = false;
            self.drop_pending();
            self.asked = panel;
            let opened = self.open(1, 0);
            if !opened {
                self.asked = None;
                return;
            }
        }
        let (Some(name), Some(v)) = (workspace, self.view.as_mut()) else {
            return;
        };
        let found = v
            .list
            .iter()
            .enumerate()
            .filter(|(_, i)| v.spaces[i.space].1.name == name)
            .min_by_key(|(_, i)| {
                i.window
                    .and_then(|w| v.spaces[i.space].1.windows[w].recent)
                    .unwrap_or(i64::MAX)
            });
        if let Some((at, _)) = found {
            v.chosen = at;
            v.whole = false;
            self.last_frame = None;
            self.note_choice("asked");
        }
    }

    fn accent(&self) -> D2D1_COLOR_F {
        match self.settings.accent {
            Some((r, g, b)) => rgb(r, g, b, 1.0),
            None => accent(self.dark),
        }
    }

    /// Whether a swipe that way opens the view; None: swipes are turned off.
    fn opens(&mut self, dir: isize) -> Option<bool> {
        self.read_settings();
        self.settings
            .swipe
            .then_some((dir > 0) == self.settings.swipe_down)
    }

    /// Opening by swipe is ours only where the server keeps the bar out of it.
    unsafe fn swipe_open(&mut self) -> bool {
        if self.view.is_some() {
            return true;
        }
        if let Some(reply) = self.ask("query monitors") {
            self.server = model::server(&reply);
        }
        self.server.claim_swipes && self.open(1, 0)
    }

    unsafe fn swiped_vertically(&mut self, dir: isize) {
        let Some(opens) = self.opens(dir) else { return };
        let held = match self.phase {
            Phase::Held(v, _) => Some(v),
            _ => None,
        };
        if opens {
            let fresh = self.view.is_none();
            if self.swipe_open() && (fresh || held.is_some()) {
                self.glide(true, held.unwrap_or(0.0));
            }
        } else if let Some(v) = held {
            self.glide(false, v);
        } else if self.shown() {
            self.send_away(None, None);
        }
        if opens {
            self.let_go();
        }
    }

    fn let_go(&mut self) {
        if let Some(s) = self.stretch.as_mut() {
            s.let_go.get_or_insert_with(Instant::now);
            self.last_frame = None;
        }
    }

    /// The cards where the give has them this frame.
    fn stretch_step(&mut self) {
        let offset = match &self.stretch {
            Some(Stretch { give, let_go: None }) => *give,
            Some(Stretch {
                give,
                let_go: Some(at),
            }) => {
                let t = at.elapsed().as_secs_f32() * 1000.0 / SPRING_MS;
                let offset = give * spring(t);
                if t >= 1.0 {
                    self.stretch = None;
                }
                offset
            }
            None => 0.0,
        };
        if let Some(v) = self.view.as_mut() {
            v.origin.1 += offset - self.stretched;
            self.stretched = offset;
        }
    }

    unsafe fn swipe_progress(&mut self, dir: isize, value: f32) {
        let Some(opens) = self.opens(dir) else { return };
        let held = matches!(self.phase, Phase::Held(..));
        if opens && !held {
            // Fingers again on an open view: it follows them a little, as
            // the drawer does, the other way.
            if self.view.is_some() {
                if self.shown() && matches!(self.phase, Phase::Open) {
                    let p = value.clamp(0.0, 1.0);
                    let give = 72.0 * p / (p + 0.5) * self.scale;
                    self.stretch = Some(Stretch {
                        give: if dir < 0 { -give } else { give },
                        let_go: None,
                    });
                    self.last_frame = None;
                }
                return;
            }
            if !self.swipe_open() {
                return;
            }
        } else if !opens && !self.shown() {
            return;
        }
        let at = if opens { value } else { 1.0 - value };
        self.close_menu();
        self.label(false);
        self.phase = Phase::Held(at, Instant::now());
        self.last_frame = None;
    }

    unsafe fn swipe_cancel(&mut self, dir: isize) {
        let Some(opens) = self.opens(dir) else { return };
        if let Phase::Held(v, _) = self.phase {
            self.glide(!opens, v);
        }
        if opens {
            self.let_go();
        }
    }

    /// The glide the rest of the way, from `from` of the way in.
    fn glide(&mut self, open: bool, from: f32) {
        let left = if open { 1.0 - from } else { from };
        let gone = model::time_for(left.clamp(0.0, 1.0), self.over_by()) * GLIDE_MS;
        let start = Instant::now() - std::time::Duration::from_secs_f32(gone / 1000.0);
        if open {
            self.phase = Phase::Opening(start);
        } else {
            self.send_away(None, None);
            self.phase = Phase::Closing(start, None);
        }
        self.last_frame = None;
    }

    /// The close button, at the top right of the chosen window.
    fn cross(&self) -> Option<Rect> {
        let v = self.view.as_ref()?;
        let item = v.list[v.chosen];
        let w = picked(v, item.space)?;
        let (block, inner) = self.block_of(v, item.space, w);
        let seen = block.shared(&inner);
        let s = self.scale;
        (self.settings.close_buttons && seen.w > 48.0 * s && seen.h > 26.0 * s).then(|| {
            Rect::new(
                seen.x + seen.w - 24.0 * s,
                seen.y + 2.0 * s,
                22.0 * s,
                22.0 * s,
            )
        })
    }

    /// The layout badge at the right of a card's header.
    fn badge(&self, frame: Rect, name: &str, layout: &str) -> Option<Rect> {
        let s = self.scale;
        // No room for it on a card made small beside a grown one.
        if !self.settings.badge || layout.is_empty() || frame.w < 130.0 * s {
            return None;
        }
        let w = self
            .badges
            .get(name)
            .map_or_else(|| badge_width(layout), |t| t.at(Instant::now()))
            * s;
        Some(Rect::new(
            frame.x + frame.w - w - 6.0 * s,
            frame.y + 6.0 * s,
            w,
            22.0 * s,
        ))
    }

    /// The badges towards the width of their layout's name.
    fn update_badges(&mut self) {
        let Some(v) = self.view.as_ref() else { return };
        let now = Instant::now();
        let ms = if self.settings.animations { 140.0 } else { 0.0 };
        for (_, s) in &v.spaces {
            let to = badge_width(&s.layout);
            self.badges
                .entry(s.name.clone())
                .or_insert_with(|| model::Tween::still(to))
                .towards(to, ms, now);
        }
    }

    fn badge_at(&self, x: f32, y: f32) -> Option<usize> {
        let v = self.view.as_ref()?;
        (0..v.spaces.len()).find(|&i| {
            let frame = v.cards[i].frame.moved(v.origin.0 - v.scroll, v.origin.1);
            self.badge(frame, &v.spaces[i].1.name, &v.spaces[i].1.layout)
                .is_some_and(|b| b.has(x, y))
        })
    }

    /// Where the list is: under the badge, their right edges together.
    fn menu_rect(&self, menu: &Menu) -> Option<Rect> {
        let v = self.view.as_ref()?;
        let frame = v.cards[menu.space]
            .frame
            .moved(v.origin.0 - v.scroll, v.origin.1);
        let space = &v.spaces[menu.space].1;
        let badge = self.badge(frame, &space.name, &space.layout)?;
        let wide = menu
            .rows
            .iter()
            .map(|name| (badge_width(name) + 2.0) * self.scale)
            .fold(badge.w, f32::max);
        let tall = (8.0 + 22.0 * menu.rows.len() as f32) * self.scale;
        let grown = menu.grown.at(Instant::now());
        let w = badge.w + (wide - badge.w) * grown;
        let h = badge.h + (tall - badge.h) * grown;
        Some(Rect::new((badge.x + badge.w - w).max(0.0), badge.y, w, h))
    }

    fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        let menu = self.menu.as_ref()?;
        let r = self.menu_rect(menu)?;
        let at = ((y - r.y) / self.scale - 4.0) / 22.0;
        (r.has(x, y) && at >= 0.0 && (at as usize) < menu.rows.len()).then_some(at as usize)
    }

    fn open_menu(&mut self, space: usize) {
        let Some(v) = self.view.as_ref() else { return };
        let (name, own) = (
            v.spaces[space].1.name.clone(),
            v.spaces[space].1.layout.clone(),
        );
        let rows = model::layouts(&self.server.cycle, self.settings.every_layout, &own);
        self.note(&format!("layouts of {name}: {}", rows.len()));
        let mut grown = model::Tween::still(0.0);
        grown.towards(1.0, self.menu_ms(), Instant::now());
        self.closing_menu = None;
        self.menu = Some(Menu {
            space,
            rows,
            current: None,
            grown,
            plate: model::Tween::still(0.0),
        });
        // Letting go of Win over an open list goes nowhere.
        self.held = false;
        self.wanted = self.view.as_ref().map(|v| v.scroll);
        self.show_over();
    }

    /// A click on a badge: the next layout.
    fn next_layout(&mut self, space: usize) {
        let Some(v) = self.view.as_ref() else { return };
        let (name, own) = (&v.spaces[space].1.name, &v.spaces[space].1.layout);
        let list = model::layouts(&self.server.cycle, self.settings.every_layout, own);
        let Some(next) = model::next_layout(&list, own) else {
            return;
        };
        let command = format!("command layout {next} --workspace {name}");
        self.send_layout(space, &command);
    }

    /// The layout shortcut: on the card under the pointer, else the chosen one.
    fn shortcut_layout(&mut self, layout: &str) {
        if !self.shown() {
            return;
        }
        self.close_menu();
        let Some(v) = self.view.as_ref() else { return };
        let under = self.pointer.and_then(|(x, y)| {
            v.cards.iter().position(|c| {
                c.frame
                    .moved(v.origin.0 - v.scroll, v.origin.1)
                    .has(x, y)
            })
        });
        let space = under.unwrap_or_else(|| v.list[v.chosen].space);
        let command = format!(
            "command layout {layout} --workspace {}",
            v.spaces[space].1.name
        );
        self.send_layout(space, &command);
    }

    /// Stills of the windows of a card on screen, shown before Astur resizes
    /// them: an app draws white where it has not drawn yet.
    unsafe fn freeze(&mut self, space: usize) {
        if self.render || !matches!(self.phase, Phase::Open) {
            return;
        }
        let (Some(v), Some(target)) = (self.view.as_ref(), self.target.clone()) else {
            return;
        };
        if !v.spaces[space].1.displayed {
            return;
        }
        // One still frozen may be mid way through its own drawing: kept.
        let (mut stills, covering) = self
            .frozen
            .take()
            .map_or_else(Default::default, |f| (f.stills, f.covering));
        for w in &v.spaces[space].1.windows {
            if w.rect.is_none()
                || stills.contains_key(&w.handle)
                || self.dropped.is_some_and(|d| d.0 == w.handle)
            {
                continue;
            }
            let source = HWND(w.handle as *mut core::ffi::c_void);
            let Some((bitmap, part)) = window::still(source) else {
                continue;
            };
            let picture = self
                .wic
                .CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), WICBitmapIgnoreAlpha)
                .ok()
                .and_then(|copy| {
                    let converter = self.wic.CreateFormatConverter().ok()?;
                    converter
                        .Initialize(
                            &copy,
                            &GUID_WICPixelFormat32bppPBGRA,
                            WICBitmapDitherTypeNone,
                            None,
                            0.0,
                            WICBitmapPaletteTypeCustom,
                        )
                        .ok()?;
                    target.CreateBitmapFromWicBitmap(&converter, None).ok()
                });
            let _ = DeleteObject(bitmap);
            if let Some(picture) = picture {
                stills.insert(w.handle, (picture, part));
            }
        }
        self.note(&format!("stills: {}", stills.len()));
        self.frozen = Some(Frozen {
            since: Instant::now(),
            covering,
            stills,
        });
        self.draw(1.0);
        let _ = DwmFlush();
        if let Some(f) = self.frozen.as_mut() {
            f.covering = true;
        }
        self.draw(1.0);
        let _ = DwmFlush();
    }

    /// Ask for a layout, and see the new places soon after. The view stays up
    /// when Win is let go.
    fn send_layout(&mut self, space: usize, command: &str) {
        self.held = false;
        unsafe { self.freeze(space) };
        self.note(&format!("sent: {command}"));
        let _ = self.ask(command);
        unsafe {
            SetTimer(self.hwnd, TIMER_MOVED, LAYOUT_MS, None);
        }
    }

    /// The button still down on a badge: its list.
    fn badge_long(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_HOLD);
        }
        if let Some(Ok(space)) = self.badge_held {
            self.badge_held = Some(Err(()));
            self.open_menu(space);
        }
    }

    fn menu_ms(&self) -> f32 {
        if self.settings.animations {
            160.0
        } else {
            0.0
        }
    }

    fn close_menu(&mut self) {
        if let Some(mut menu) = self.menu.take() {
            menu.grown.towards(0.0, self.menu_ms(), Instant::now());
            self.closing_menu = Some(menu);
            self.show_over();
        }
    }

    /// A frame of the list's growth and of its plate. True while they move.
    fn menu_frame(&mut self) -> bool {
        let now = Instant::now();
        if self
            .closing_menu
            .as_ref()
            .is_some_and(|m| m.grown.done(now))
        {
            self.closing_menu = None;
            self.show_over();
            return false;
        }
        let moving = self
            .menu
            .iter()
            .chain(&self.closing_menu)
            .any(|m| !m.grown.done(now) || !m.plate.done(now));
        // One more frame once still, so that the last one is drawn whole.
        let settled = self.menu.as_ref().is_some_and(|m| {
            !m.grown.done(now - std::time::Duration::from_millis(40))
                || !m.plate.done(now - std::time::Duration::from_millis(40))
        });
        if moving || settled {
            self.show_over();
        }
        moving || settled
    }

    fn pick_layout(&mut self, row: usize) {
        if row >= self.menu.as_ref().map_or(0, |m| m.rows.len()) {
            return;
        }
        let name = self
            .menu
            .as_ref()
            .map(|m| m.rows[row].clone())
            .unwrap_or_default();
        let Some(space) = self.menu.as_ref().map(|m| m.space) else {
            return;
        };
        self.close_menu();
        let Some(v) = self.view.as_ref() else { return };
        let command = format!(
            "command layout {} --workspace {}",
            name, v.spaces[space].1.name
        );
        self.send_layout(space, &command);
    }

    /// Round what files rest on, filling over the wait: the window's ring, or
    /// the same round a card's box.
    fn dwell_ring(&self) -> Option<layer::Ring> {
        let v = self.view.as_ref()?;
        let dwell = self.dwell.as_ref()?;
        let ((item, space), since) = (dwell.on, dwell.since);
        let part = (since.elapsed().as_secs_f32() * 1000.0 / DWELL_MS).min(1.0);
        // Slow off, quick in the middle, settling into its end.
        let part = (1.0 - (std::f32::consts::PI * part).cos()) / 2.0;
        let window = item.and_then(|i| v.list[i].window);
        let inner = v.cards[space]
            .inner
            .moved(v.origin.0 - v.scroll, v.origin.1);
        let corner = (self.settings.radius - 6.0).max(4.0);
        let corner = (corner - 6.0).max(4.0);
        let s = self.scale;
        let (block, radius, clip) = match window {
            Some(w) => {
                let (block, open) = self.block_of(v, space, w);
                let block = above_foot(block, self.room(v, space, open));
                (block, (corner - 2.0).max(4.0), inner)
            }
            // Grown past the box, so nothing to cut it to but the card.
            None => (
                inner,
                corner,
                v.cards[space]
                    .frame
                    .moved(v.origin.0 - v.scroll, v.origin.1),
            ),
        };
        Some(layer::Ring {
            block,
            radius: radius * s,
            clip,
            clip_radius: if window.is_some() { corner * s } else { 0.0 },
            out: 2.0,
            alpha: 1.0,
            part,
        })
    }

    /// What lies over the thumbnails: the list of layouts, or the files' ring.
    fn show_over(&mut self) {
        let Some(mut over) = self.over.take() else {
            return;
        };
        let s = self.scale;
        let at = (self.screen.x + self.away_by(), self.screen.y);
        let dark = self.dark;
        let tone = move |d: f32, l: f32, a: f32| {
            let v = if dark { d } else { l };
            rgb(v, v, v, a)
        };
        let mark = self.accent();
        let menu = self
            .menu
            .as_ref()
            .or(self.closing_menu.as_ref())
            .and_then(|m| Some((m, self.menu_rect(m)?)));
        if let Some((menu, r)) = menu {
            let own = self
                .view
                .as_ref()
                .map(|v| v.spaces[menu.space].1.layout.clone())
                .unwrap_or_default();
            let text = &self.text;
            let glyphs = &self.glyphs;
            let now = Instant::now();
            let (grown, plate) = (menu.grown.at(now), menu.plate.at(now));
            let _ = unsafe {
                over.paint(r, at, 1.0, |target, origin| {
                    let r = r.moved(-origin.0, -origin.1);
                    let brush = target.CreateSolidColorBrush(&tone(0.17, 0.976, 1.0), None)?;
                    target.FillRoundedRectangle(&rounded(r, 11.0 * s), &brush);
                    brush.SetColor(&tone(1.0, 0.0, 0.09));
                    target.DrawRoundedRectangle(&rounded(r, 11.0 * s), &brush, s, None);
                    target.PushAxisAlignedClip(&d2d(r), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    if menu.current.is_some() {
                        let row = Rect::new(
                            r.x + 4.0 * s,
                            r.y + (4.0 + 22.0 * plate) * s,
                            r.w - 8.0 * s,
                            22.0 * s,
                        );
                        brush.SetColor(&tone(1.0, 0.0, if dark { 0.07 } else { 0.05 } * grown));
                        target.FillRoundedRectangle(&rounded(row, 7.0 * s), &brush);
                    }
                    for (i, name) in menu.rows.iter().enumerate() {
                        let row = Rect::new(
                            r.x + 4.0 * s,
                            r.y + (4.0 + 22.0 * i as f32) * s,
                            r.w - 8.0 * s,
                            22.0 * s,
                        );
                        brush.SetColor(&if *name == own {
                            D2D1_COLOR_F { a: grown, ..mark }
                        } else {
                            tone(1.0, 0.11, 0.95 * grown)
                        });
                        let wide: Vec<u16> = model::layout_name(name).encode_utf16().collect();
                        if let Some(g) = glyphs.get(name.as_str()) {
                            symbol(target, g, &brush, row.x + 6.0 * s, row.y + 6.0 * s, s);
                        }
                        let room = Rect::new(row.x + 22.0 * s, row.y + 3.0 * s, row.w, 18.0 * s);
                        target.DrawText(
                            &wide,
                            text,
                            &d2d(room),
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                    target.PopAxisAlignedClip();
                    Ok(())
                })
            };
        } else if let Some(ring) = self.dwell_ring() {
            let r = ring.block;
            let out = 4.0 * s;
            let area = Rect::new(r.x - out, r.y - out, r.w + 2.0 * out, r.h + 2.0 * out);
            let _ = unsafe {
                over.paint(area, at, 1.0, |target, origin| {
                    layer::ring(target, &ring, mark, s, origin)
                })
            };
        } else {
            unsafe { over.hide() };
        }
        self.over = Some(over);
    }

    fn end_dwell(&mut self) {
        if self.dwell.take().is_some() {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_DWELL);
            }
            self.show_over();
        }
    }

    /// Where the pointer is in the view while a button is held.
    fn held_pointer(&self) -> Option<(f32, f32)> {
        if self.held_at.is_some() {
            return self.held_at;
        }
        if self.away {
            return None;
        }
        let mut p = POINT::default();
        unsafe {
            let down = |key: VIRTUAL_KEY| GetAsyncKeyState(i32::from(key.0)) < 0;
            // Either button: they may be swapped.
            if !(down(VK_LBUTTON) || down(VK_RBUTTON)) || GetCursorPos(&mut p).is_err() {
                return None;
            }
        }
        Some((p.x as f32 - self.screen.x, p.y as f32 - self.screen.y))
    }

    fn zone_at(&self, x: f32, y: f32) -> Option<model::Zone> {
        let card = self.card_at(x, y)?;
        Some((self.item_at(x, y), card))
    }

    /// Files over the view: a card they rest on grows, then a window of it
    /// opens. In a panel, what they rest on opens at once.
    fn files_at(&mut self, x: f32, y: f32) {
        // Letting go of Win with files in hand goes nowhere.
        self.held = false;
        self.close_menu();
        self.files = (x, y);
        if !std::mem::replace(&mut self.files_seen, true) {
            let card = drag_card::up();
            self.note(&format!("files came over the view, card: {card}"));
        }
        unsafe { raise_drag_image() };
        let (glyph, text) = self.files_hint(x, y);
        let waiting = glyph != drag_card::Glyph::Refused;
        unsafe { drag_card::say(glyph, &text, waiting) };
        let grown = self.zoom.as_ref().filter(|z| !z.back).map(|z| z.space);
        let card = self.card_at(x, y);
        if let Some(space) = grown {
            let on = card == Some(space);
            // Off every card, once it has been on the grown one: back.
            let entered = self.zoom.as_mut().is_some_and(|z| {
                z.entered |= on;
                z.entered
            });
            let off = card.is_none() && entered;
            if off != self.leaving {
                self.leaving = off;
                unsafe {
                    if off {
                        SetTimer(self.hwnd, TIMER_BACK, BACK_MS, None);
                    } else {
                        let _ = KillTimer(self.hwnd, TIMER_BACK);
                    }
                }
            }
        }
        if !model::arms(&mut self.rest, (x, y), 24.0 * self.scale) {
            return;
        }
        let zone = match grown {
            // On the grown card: its windows alone.
            Some(space) if card == Some(space) => self
                .item_at(x, y)
                .filter(|&i| {
                    self.view
                        .as_ref()
                        .is_some_and(|v| v.list[i].window.is_some())
                })
                .map(|i| (Some(i), space)),
            None if self.panel.is_some() => self.zone_at(x, y),
            // A whole card: the row's, or a small one to change to.
            _ => card.map(|c| (None, c)),
        };
        let Some((item, space)) = zone else {
            self.end_dwell();
            return;
        };
        if self.dwell.as_ref().is_some_and(|d| d.on == (item, space)) {
            return;
        }
        if let (Some(i), Some(v)) = (item, self.view.as_mut()) {
            v.chosen = i;
            v.whole = false;
            self.wanted = Some(v.scroll);
            self.last_frame = None;
        }
        self.note(&format!("files over card {space}, item {item:?}"));
        self.dwell = Some(Dwell {
            on: (item, space),
            since: Instant::now(),
        });
        unsafe {
            SetTimer(self.hwnd, TIMER_DWELL, 15, None);
        }
        self.show_over();
    }

    /// What files resting here do, as `files_at` and `dwelt` have it: a
    /// release is refused everywhere, nothing is ever moved.
    fn files_hint(&self, x: f32, y: f32) -> (drag_card::Glyph, String) {
        use drag_card::Glyph;
        let nothing = (Glyph::Refused, "Pas de d\u{e9}p\u{f4}t ici".to_string());
        let Some(v) = self.view.as_ref() else {
            return nothing;
        };
        let grown = self.zoom.as_ref().filter(|z| !z.back).map(|z| z.space);
        let card = self.card_at(x, y);
        let on_grown = grown.is_some() && card == grown;
        let window = (on_grown || (grown.is_none() && self.panel.is_some()))
            .then(|| self.item_at(x, y))
            .flatten()
            .and_then(|i| {
                let item = v.list[i];
                item.window.map(|w| &v.spaces[item.space].1.windows[w])
            });
        if let Some(window) = window {
            let name = self
                .apps
                .get(&window.handle)
                .map_or("la fen\u{ea}tre", String::as_str);
            let name: String = name.chars().take(24).collect();
            return (Glyph::Open, format!("Rester pour ouvrir {name}"));
        }
        let Some(space) = card.filter(|_| !on_grown) else {
            return nothing;
        };
        let name = &v.spaces[space].1.name;
        if self.panel.is_none() && self.has_windows(space) {
            (Glyph::Grow, format!("Rester pour agrandir l'espace {name}"))
        } else {
            (Glyph::Workspace, format!("Rester pour aller \u{e0} l'espace {name}"))
        }
    }

    /// Files gone from the view, or let go.
    fn files_gone(&mut self) {
        self.files_seen = false;
        self.rest = None;
        self.end_dwell();
        self.stay();
        if self.shown() {
            self.zoom_back();
        }
    }

    /// No way back pending.
    fn stay(&mut self) {
        if std::mem::take(&mut self.leaving) {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_BACK);
            }
        }
    }

    fn dwelt(&mut self) {
        let Some(dwell) = self.dwell.as_ref() else {
            return;
        };
        if dwell.since.elapsed().as_secs_f32() * 1000.0 < DWELL_MS {
            self.show_over();
            return;
        }
        let (item, space) = dwell.on;
        self.end_dwell();
        match item {
            Some(i) => {
                if let Some(v) = self.view.as_mut() {
                    v.chosen = i;
                    v.whole = false;
                }
                self.leading = true;
                self.go();
            }
            // A card with windows to tell apart grows; an empty one opens.
            None if self.panel.is_none() && self.has_windows(space) => self.zoom_in(space),
            None => self.go_space(space),
        }
    }

    fn has_windows(&self, space: usize) -> bool {
        self.view.as_ref().is_some_and(|v| {
            v.list
                .iter()
                .any(|i| i.space == space && i.window.is_some_and(|w| self.shows(v, space, w)))
        })
    }

    fn zoom_in(&mut self, space: usize) {
        let s = self.scale;
        let screen = Rect::new(0.0, 0.0, self.screen.w, self.screen.h);
        let at = self.files;
        let Some(v) = self.view.as_mut() else { return };
        // From wherever the cards are; the row they came from is kept.
        let (was, dim) = match self.zoom.take() {
            Some(z) => (z.was, z.dim),
            None => (v.cards.clone(), vec![0.0; v.cards.len()]),
        };
        let (dx, dy) = (v.origin.0 - v.scroll, v.origin.1);
        let mut to = model::zoomed(&was, space, screen, 6.0 * s, 22.0 * s);
        for card in &mut to {
            card.frame = card.frame.moved(-dx, -dy);
            card.inner = card.inner.moved(-dx, -dy);
        }
        if let Some(i) = v.list.iter().position(|i| i.space == space) {
            v.chosen = i;
            v.whole = false;
        }
        self.wanted = Some(v.scroll);
        self.zoom = Some(Zoom {
            space,
            was,
            from: v.cards.clone(),
            to,
            dim_from: dim.clone(),
            dim,
            since: Instant::now(),
            back: false,
            entered: false,
        });
        // What is now under the pointer must not open by resting.
        self.rest = Some(at);
        self.last_frame = None;
        self.note(&format!("card {space} grown"));
    }

    fn zoom_back(&mut self) {
        if !self.zoom.as_ref().is_some_and(|z| !z.back) {
            return;
        }
        let (Some(z), Some(v)) = (self.zoom.as_mut(), self.view.as_ref()) else {
            return;
        };
        z.from = v.cards.clone();
        z.to = z.was.clone();
        z.dim_from = z.dim.clone();
        z.since = Instant::now();
        z.back = true;
        self.rest = Some(self.files);
        self.end_dwell();
        self.last_frame = None;
        self.note("card back");
    }

    /// One frame of the cards growing or going back. True while they move.
    fn zoom_step(&mut self) -> bool {
        let whole = if self.settings.animations {
            ZOOM_MS
        } else {
            1.0
        };
        let (Some(z), Some(v)) = (self.zoom.as_mut(), self.view.as_mut()) else {
            return false;
        };
        let t = (z.since.elapsed().as_secs_f32() * 1000.0 / whole).min(1.0);
        let e = 1.0 - (1.0 - t).powi(3);
        for (i, card) in v.cards.iter_mut().enumerate() {
            *card = model::Card {
                frame: Rect::lerp(z.from[i].frame, z.to[i].frame, e),
                inner: Rect::lerp(z.from[i].inner, z.to[i].inner, e),
            };
            let aim = if z.back || i == z.space { 0.0 } else { 1.0 };
            z.dim[i] = z.dim_from[i] + (aim - z.dim_from[i]) * e;
        }
        let done = t >= 1.0;
        if done && z.back {
            self.zoom = None;
        }
        !done
    }

    /// How strongly a card is seen.
    fn lit(&self, space: usize) -> f32 {
        let dim = self.zoom.as_ref().and_then(|z| z.dim.get(space).copied());
        1.0 - DIMMED * dim.unwrap_or(0.0)
    }

    fn go_space(&mut self, space: usize) {
        let name = self.view.as_ref().map(|v| v.spaces[space].1.name.clone());
        if let Some(name) = name {
            self.send_away(
                Some(format!("command focus --workspace {name}")),
                Some(space),
            );
        }
    }

    /// The bar's keys pressed: opens, then steps, as its own view does.
    unsafe fn chord(&mut self, direction: isize) {
        if self.shown() {
            self.presses += 1;
            self.pointer = None;
            self.wanted = None;
            if let Some(v) = self.view.as_mut() {
                advance(v, direction);
            }
            self.last_frame = None;
            self.note_choice("stepped");
            return;
        }
        self.presses = 1;
        self.held = self.open(direction, 0);
        if self.held {
            SetTimer(self.hwnd, TIMER_CHORD, 30, None);
        }
    }

    /// Letting go of Ctrl and Win ends them.
    unsafe fn chord_released(&mut self) {
        let down = |key: VIRTUAL_KEY| GetAsyncKeyState(i32::from(key.0)) < 0;
        if down(VK_CONTROL) || down(VK_LWIN) || down(VK_RWIN) || down(VK_MENU) {
            return;
        }
        let _ = KillTimer(self.hwnd, TIMER_CHORD);
        if std::mem::take(&mut self.held)
            && self.shown()
            && model::releases(&self.settings.release, self.presses)
        {
            self.go();
        }
    }

    /// The bar's keys for ourselves, where nothing else holds them.
    unsafe fn take_chord(&mut self) {
        self.read_settings();
        let Some((mods, key)) = model::chord(&self.settings.hotkey) else {
            return;
        };
        let mods = HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT;
        let taken = RegisterHotKey(self.hwnd, CHORD, mods, key).is_ok();
        if taken && mods.0 & MOD_SHIFT.0 == 0 {
            let _ = RegisterHotKey(self.hwnd, CHORD + 1, mods | MOD_SHIFT, key);
        }
        self.note(&format!(
            "{}: {}",
            self.settings.hotkey,
            if taken {
                "ours"
            } else {
                "held by another program"
            }
        ));
    }

    /// All that lies over the thumbnails of a still view.
    fn scene<'a>(&'a self, v: &'a View) -> layer::Scene<'a> {
        let screen = self.seen();
        let s = self.scale;
        let radius = (self.settings.radius - 14.0).max(4.0) * s;
        let box_radius = ((self.settings.radius - 6.0).max(4.0) - 6.0).max(4.0) * s;
        let flight = self.flight();
        let crossed = |r: Rect| {
            flight.is_some_and(|(_, f)| {
                let both = f.shared(&r);
                both.w > 0.0 && both.h > 0.0
            })
        };
        let mut rounds = Vec::new();
        let mut boxes = Vec::new();
        for (at, (area, space)) in v.spaces.iter().enumerate() {
            let path = picture_of(space, &self.wallpaper_path);
            let picture = self.pictures.get(path).and_then(Option::as_ref);
            let covered = model::covered(&space.windows, *area);
            let mut cornered = false;
            let inner = v.cards[at].inner.moved(v.origin.0 - v.scroll, v.origin.1);
            for (w, window) in space.windows.iter().enumerate() {
                let on = picked(v, at) == Some(w);
                if window.rect.is_none() || v.live[at][w].is_none() || (covered[w] && !on) {
                    continue;
                }
                if self.lit(at) < 1.0 {
                    continue;
                }
                let flying = self.flying(v, window.handle);
                let (block, _) = self.block_of(v, at, w);
                let rect = block.shared(&self.room_of(v, at, w, inner)).shared(&screen);
                // A side that is cut goes on past the box: only the box's own
                // corner shapes it.
                let left = rect.x > block.x + 0.5;
                let top = rect.y > block.y + 0.5;
                let right = rect.x + rect.w < block.x + block.w - 0.5;
                let bottom = rect.y + rect.h < block.y + block.h - 0.5;
                if rect.w <= 0.0 || rect.h <= 0.0 {
                    continue;
                }
                // Whether it reaches into a corner of its box.
                cornered |= !flying
                    && (rect.x < inner.x + box_radius
                        || rect.x + rect.w > inner.x + inner.w - box_radius)
                    && (rect.y < inner.y + box_radius
                        || rect.y + rect.h > inner.y + inner.h - box_radius);
                if rect.w < 2.0 * radius
                    || rect.h < 2.0 * radius
                    || (!flying && (crossed(rect) || self.under(v, at, w, rect)))
                {
                    continue;
                }
                let mut paint = vec![match picture {
                    Some(p) => layer::Paint::Cover(p, inner),
                    None => layer::Paint::Fill(self.base(1.0)),
                }];
                paint.push(layer::Paint::Fill(layer::veil(self.dark)));
                rounds.push(layer::Round {
                    rect,
                    radius,
                    corners: [
                        !(left || top),
                        !(right || top),
                        !(left || bottom),
                        !(right || bottom),
                    ],
                    full: false,
                    paint,
                });
            }
            let shown = inner.shared(&screen);
            if cornered && shown == inner && !crossed(inner) {
                boxes.push(layer::Round {
                    rect: inner,
                    radius: box_radius,
                    corners: [true; 4],
                    full: false,
                    paint: self.behind(v),
                });
            }
        }
        // Over the windows' own.
        rounds.append(&mut boxes);
        layer::Scene {
            rounds,
            chips: self.chips(v),
            cross: self.cross().map(|c| (c, self.on_cross)),
        }
    }

    /// The view's own colour.
    fn base(&self, alpha: f32) -> D2D1_COLOR_F {
        // The bar's glass colours, #101010 and #f3f3f3.
        let v = if self.dark { 0.063 } else { 0.953 };
        rgb(v, v, v, alpha)
    }

    /// What `draw` lays under the cards' boxes, coat by coat.
    fn behind<'a>(&'a self, v: &'a View) -> Vec<layer::Paint<'a>> {
        let (w, h) = (self.screen.w, self.screen.h);
        let all = Rect::new(0.0, 0.0, w, h);
        let white = |a: f32| {
            let c = if self.dark { 1.0 } else { 0.0 };
            rgb(c, c, c, a)
        };
        let mut coats = vec![layer::Paint::Fill(self.base(1.0))];
        match &self.panel {
            Some(panel) => {
                if let Some((pixels, pw, ph)) = &panel.glass_pixels {
                    coats.push(layer::Paint::Pixels(pixels, *pw, *ph, all));
                }
                let (r, g, b) = flyout::glass(self.dark);
                coats.push(layer::Paint::Fill(rgb(r, g, b, self.settings.look.tint)));
            }
            None => {
                if let (Some(source), Some(picture)) = (&self.wallpaper_source, &self.wallpaper) {
                    let size = unsafe { picture.GetSize() };
                    let at = Rect::new(
                        (w - size.width) / 2.0,
                        (h - size.height) / 2.0,
                        size.width,
                        size.height,
                    );
                    coats.push(layer::Paint::Placed(source, at));
                }
                if let Some(g) = &self.ground {
                    let (w, h) = (g.size.0 as f32 * 8.0, g.size.1 as f32 * 8.0);
                    let at = Rect::new(0.0, 0.0, w, h);
                    coats.push(layer::Paint::Pixels(&g.pixels, g.size.0, g.size.1, at));
                }
                coats.push(layer::Paint::Fill(self.base(self.settings.backdrop)));
            }
        }
        if let Some(plate) = self.plate_now() {
            let plate = plate.moved(v.origin.0 - v.scroll, v.origin.1);
            coats.push(layer::Paint::Within(white(0.07), plate));
        }
        coats
    }

    /// Whether a window lying over this one reaches into `rect`.
    fn under(&self, v: &View, space: usize, window: usize, rect: Rect) -> bool {
        if picked(v, space) == Some(window) {
            return false;
        }
        let (area, s) = &v.spaces[space];
        let order = model::levels(&s.windows);
        let covered = model::covered(&s.windows, *area);
        let at = order.iter().position(|i| *i == window).unwrap_or(0);
        let top = picked(v, space);
        order[at + 1..]
            .iter()
            .copied()
            .chain(top)
            .filter(|&i| s.windows[i].rect.is_some() && (!covered[i] || top == Some(i)))
            .any(|i| {
                let (block, inner) = self.block_of(v, space, i);
                let both = block.shared(&inner).shared(&rect);
                both.w > 4.0 && both.h > 4.0
            })
    }

    /// Aim the ground at the card in hand.
    fn update_plate(&mut self) {
        let Some(v) = self.view.as_ref() else { return };
        let to = v.cards[v.list[v.chosen].space].frame;
        let now = self.plate_now();
        match self.plate.as_mut() {
            Some(p) if p.to != to => {
                (p.from, p.to, p.since) = (now.unwrap_or(to), to, Instant::now());
            }
            Some(_) => {}
            None => {
                self.plate = Some(Plate {
                    from: to,
                    to,
                    since: Instant::now(),
                })
            }
        }
    }

    /// Which windows wear a ring: the chosen one and those of the drawer. Each
    /// grows out in 180 ms and fades in 120, and back the same way.
    fn update_glows(&mut self) {
        let Some(v) = self.view.as_ref() else {
            self.glows.clear();
            return;
        };
        let now = Instant::now();
        let fresh = std::mem::take(&mut self.fresh);
        if fresh {
            self.glows.clear();
        }
        let mut lit = Vec::new();
        for (at, (_, space)) in v.spaces.iter().enumerate() {
            for (w, window) in space.windows.iter().enumerate() {
                let waited = self.dwell.as_ref().is_some_and(|d| {
                    d.on.0
                        .is_some_and(|i| v.list[i].space == at && v.list[i].window == Some(w))
                });
                if !waited && (picked(v, at) == Some(w) || (window.drawer && window.rect.is_some()))
                {
                    lit.push(window.handle);
                }
            }
        }
        let moves = self.settings.animations && !fresh;
        let (out_ms, alpha_ms) = if moves { (180.0, 120.0) } else { (0.0, 0.0) };
        for handle in &lit {
            if !self.glows.iter().any(|g| g.handle == *handle) {
                self.glows.push(Glow {
                    handle: *handle,
                    out: model::Tween::still(0.0),
                    alpha: model::Tween::still(0.0),
                });
            }
        }
        for glow in &mut self.glows {
            let on = lit.contains(&glow.handle);
            glow.out.towards(if on { 2.0 } else { 0.0 }, out_ms, now);
            glow.alpha.towards(f32::from(on), alpha_ms, now);
        }
        self.glows
            .retain(|g| g.alpha.to > 0.0 || !g.alpha.done(now) || !g.out.done(now));
    }

    fn glowing(&self) -> bool {
        let now = Instant::now();
        self.glows
            .iter()
            .any(|g| !g.alpha.done(now) || !g.out.done(now))
    }

    fn ring_of(&self, handle: isize, block: Rect, inner: Rect) -> Option<layer::Ring> {
        let glow = self.glows.iter().find(|g| g.handle == handle)?;
        let now = Instant::now();
        let card = self.settings.radius - 6.0;
        let clip_radius = (card.max(4.0) - 6.0).max(4.0);
        Some(layer::Ring {
            block,
            radius: (clip_radius - 2.0).max(4.0) * self.scale,
            clip: inner,
            clip_radius: clip_radius * self.scale,
            out: glow.out.at(now),
            alpha: glow.alpha.at(now),
            part: 1.0,
        })
    }

    /// Every ring where its window is drawn, the view standing still.
    fn rings(&self, v: &View) -> Vec<layer::Ring> {
        let mut rings = Vec::new();
        for (at, (area, space)) in v.spaces.iter().enumerate() {
            let covered = model::covered(&space.windows, *area);
            for (w, window) in space.windows.iter().enumerate() {
                // A dimmed card wears no ring.
                if self.lit(at) < 1.0
                    || !self.shows(v, at, w)
                    || (covered[w] && picked(v, at) != Some(w))
                {
                    continue;
                }
                let (mut block, mut inner) = self.block_of(v, at, w);
                if window.rect.is_some() {
                    block = above_foot(block, self.room_of(v, at, w, inner));
                }
                if self.flying(v, window.handle) {
                    inner = self.seen();
                }
                if let Some(ring) = self.ring_of(window.handle, block, inner) {
                    let seen = block.shared(&inner);
                    if seen.w > 1.0 && seen.h > 1.0 {
                        rings.push(ring);
                    }
                }
            }
        }
        rings
    }

    /// The rings over the thumbnails, on a window of their own so that a
    /// growing one costs no new labels.
    unsafe fn show_rings(&mut self, still: bool) {
        let Some(mut layer) = self.ring_layer.take() else {
            return;
        };
        let rings = match self.view.as_ref() {
            Some(v) if still && !self.render => self.rings(v),
            _ => Vec::new(),
        };
        let out = 4.0 * self.scale;
        let area = rings.iter().map(|r| r.block.shared(&r.clip)).fold(
            None::<(f32, f32, f32, f32)>,
            |all, r| {
                let one = (r.x - out, r.y - out, r.x + r.w + out, r.y + r.h + out);
                Some(all.map_or(one, |a| {
                    (
                        a.0.min(one.0),
                        a.1.min(one.1),
                        a.2.max(one.2),
                        a.3.max(one.3),
                    )
                }))
            },
        );
        let stamp: Vec<u32> = rings
            .iter()
            .flat_map(|r| [r.block.x, r.block.y, r.block.w, r.block.h, r.out, r.alpha])
            .map(f32::to_bits)
            .collect();
        match area {
            None => {
                if !self.ringed.is_empty() {
                    layer.hide();
                }
            }
            Some((l, t, r, b)) if stamp != self.ringed => {
                let (accent, scale) = (self.accent(), self.scale);
                let (l, t) = (l.floor().max(0.0), t.floor().max(0.0));
                let shown = layer.paint(
                    Rect::new(l, t, r - l, b - t),
                    (self.screen.x + self.away_by(), self.screen.y),
                    1.0,
                    |target, origin| {
                        for ring in &rings {
                            layer::ring(target, ring, accent, scale, origin)?;
                        }
                        Ok(())
                    },
                );
                if let Err(e) = shown {
                    self.note(&format!("rings failed: {e}"));
                }
            }
            Some(_) => {}
        }
        self.ringed = stamp;
        self.ring_layer = Some(layer);
    }

    /// The thumbnails' labels, in the view's pixels.
    fn chips<'a>(&'a self, v: &'a View) -> Vec<layer::Chip<'a>> {
        let screen = self.seen();
        let flight = self.flight();
        let mut chips = Vec::new();
        for (at, (area, space)) in v.spaces.iter().enumerate() {
            let covered = model::covered(&space.windows, *area);
            for (w, window) in space.windows.iter().enumerate() {
                let on = picked(v, at) == Some(w);
                if window.rect.is_none() || v.live[at][w].is_none() || (covered[w] && !on) {
                    continue;
                }
                if self.lit(at) < 1.0 {
                    continue;
                }
                let flying = self.flying(v, window.handle);
                let (block, inner) = self.block_of(v, at, w);
                let visible = block.shared(&self.room_of(v, at, w, inner)).shared(&screen);
                if let Some(rect) = layer::place(visible, self.scale) {
                    let crossed = flight.is_some_and(|(_, f)| {
                        let both = f.shared(&rect);
                        both.w > 0.0 && both.h > 0.0
                    });
                    if !flying && (crossed || self.under(v, at, w, rect)) {
                        continue;
                    }
                    chips.push(layer::Chip {
                        rect,
                        at: block.x + block.w / 2.0,
                        name: self.apps.get(&window.handle).unwrap_or(&window.title),
                        icon: v.sources[at][w].as_ref(),
                    });
                }
            }
        }
        chips
    }

    /// The labels, while the view stands still. True while they fade in.
    unsafe fn label(&mut self, still: bool) -> bool {
        let Some(mut layer) = self.layer.take() else {
            return false;
        };
        let mut fading = false;
        match self.view.as_ref() {
            Some(v) if still => {
                let stamp: Vec<u32> = [v.scroll, v.origin.1]
                    .into_iter()
                    .chain(v.slides.iter().copied())
                    .chain(self.morph.as_ref().map(|m| m.since.elapsed().as_secs_f32()))
                    // A window in flight, and the ground under a box's corners.
                    .chain(
                        self.flight()
                            .into_iter()
                            .flat_map(|(_, r)| [r.x, r.y, r.w]),
                    )
                    .chain(self.plate_now().into_iter().flat_map(|r| [r.x, r.w]))
                    // The rings and the cross go with the choice.
                    .chain([v.chosen as f32, f32::from(v.whole)])
                    .chain(
                        self.cross()
                            .map(|c| c.x + c.y * 7.0 + f32::from(self.on_cross)),
                    )
                    .map(f32::to_bits)
                    .collect();
                let since = match &self.labelled {
                    Some((g, s, since)) if *g == self.generation && *s == stamp => Some(*since),
                    _ => None,
                };
                if let Some(since) = since {
                    let age = since.elapsed().as_secs_f32();
                    fading = age < 0.16;
                    if fading {
                        layer.fade(age / 0.12);
                    }
                } else {
                    let seen = self.labelled.is_some();
                    // Pictures kept from another view may be other windows'.
                    if self
                        .labelled
                        .as_ref()
                        .is_none_or(|l| l.0 != self.generation)
                    {
                        layer.forget();
                    }
                    let drawing = Instant::now();
                    let scene = self.scene(v);
                    let count = scene.chips.len();
                    let shown = layer.show(
                        &self.write,
                        &scene,
                        (self.screen.x + self.away_by(), self.screen.y),
                        self.scale,
                        if seen { 1.0 } else { 0.0 },
                        self.dark,
                    );
                    let ms = drawing.elapsed().as_secs_f32() * 1000.0;
                    self.timing.labels_ms.push(ms);
                    match shown {
                        Ok(()) if !seen => self.note(&format!("labels: {count} in {ms:.1} ms")),
                        Ok(()) => {}
                        Err(e) => self.note(&format!("labels failed: {e}")),
                    }
                    let faded = std::time::Duration::from_millis(if seen { 200 } else { 0 });
                    self.labelled = Some((self.generation, stamp, Instant::now() - faded));
                    fading = true;
                }
            }
            _ => {
                if self.labelled.take().is_some() {
                    layer.hide();
                }
            }
        }
        self.layer = Some(layer);
        fading
    }

    /// The monitor less the bar's strip, and less one row (a window over the
    /// whole monitor is a game to Windows, and the bar hides).
    unsafe fn place(&mut self, monitor: Rect) {
        let mut at = POINT {
            x: (monitor.x + monitor.w / 2.0) as i32,
            y: (monitor.y + monitor.h / 2.0) as i32,
        };
        self.rescale(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST));
        // The bar: a wide, short window at the top that lies over everything.
        let mut bar = 0.0f32;
        at.y = monitor.y as i32 + 2;
        at.x = monitor.x as i32 + 4;
        let top = GetAncestor(WindowFromPoint(at), GA_ROOT);
        let mut r = RECT::default();
        if !top.0.is_null() && GetWindowRect(top, &mut r).is_ok() {
            let height = (r.bottom - monitor.y as i32) as f32;
            let topmost = GetWindowLongW(top, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            if topmost && height > 0.0 && height < 100.0 * self.scale {
                bar = height;
            }
        }
        // A bar with room round it is not under that point: ask for it.
        for r in window::work_and_bars(monitor).1 {
            let height = r.y + r.h - monitor.y;
            let across = r.x < monitor.x + monitor.w && r.x + r.w > monitor.x;
            if across && r.y <= monitor.y + 16.0 && height > 0.0 && height < 100.0 * self.scale {
                bar = bar.max(height);
            }
        }
        self.bar_height = bar;
        // Over the bar unless it is to stay; its picture slides away.
        let kept = if self.settings.keep_bar { bar } else { 0.0 };
        self.screen = Rect::new(
            monitor.x,
            monitor.y + kept,
            monitor.w,
            monitor.h - kept - 1.0,
        );
    }

    /// The scale of screen `h`, the text with it.
    unsafe fn rescale(&mut self, h: HMONITOR) {
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        self.scale = dx as f32 / 96.0;
        if self.scale != self.text_scale {
            if let (Ok(text), Ok(centred)) = (
                text_format(&self.write, self.scale, false),
                text_format(&self.write, self.scale, true),
            ) {
                (self.text, self.centred) = (text, centred);
                self.text_scale = self.scale;
            }
        }
    }

    /// The screen a rectangle of the desktop is on.
    fn monitor_of(&self, r: Rect) -> (Rect, HMONITOR) {
        let at = POINT {
            x: (r.x + r.w / 2.0) as i32,
            y: (r.y + r.h / 2.0) as i32,
        };
        unsafe {
            let h = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(h, &mut info);
            let m = info.rcMonitor;
            let area = Rect::new(
                m.left as f32,
                m.top as f32,
                (m.right - m.left) as f32,
                (m.bottom - m.top) as f32,
            );
            (area, h)
        }
    }

    /// The room of a panel's row, as the bar's panel gives it.
    fn panel_room(&self, monitor: Rect) -> model::Room {
        model::Room {
            width: monitor.w - (48.0 + 12.0) * self.scale,
            // `Board.qml`: a panel's box is 138 high, less on a low screen.
            least: (monitor.h * 0.6).min(138.0 * self.scale),
            most: (monitor.h * 0.6).min(138.0 * self.scale),
            bleed: 0.0,
        }
    }

    /// The window and the panel in it for a view out of a button, and its row.
    unsafe fn place_panel(
        &mut self,
        ask: flyout::Ask,
        spaces: &[(Rect, Workspace)],
    ) -> (Vec<model::Card>, f32, f32, (f32, f32)) {
        let (monitor, handle) = self.monitor_of(ask.button);
        self.rescale(handle);
        let s = self.scale;
        let room = self.panel_room(monitor);
        let (cards, row_w, row_h) = model::row_in(spaces, room, s);
        let margin = 6.0 * s;
        let size = (row_w.min(room.width) + 2.0 * margin, row_h + 2.0 * margin);
        let look = self.settings.look;
        let gap = look.gap * s;
        let panel = flyout::place(&ask, size, gap, monitor, 8.0 * s);
        // Room for the shadow and for the little the spring goes past.
        self.screen = flyout::window(panel, ask.edge, gap, 40.0 * s, monitor);
        let rect = panel.moved(-self.screen.x, -self.screen.y);
        let origin = (rect.x + margin, rect.y + margin);
        self.bar_height = 0.0;
        self.panel = Some(Panel {
            ask,
            rect,
            behind: None,
            glass: None,
            glass_pixels: None,
            origin,
        });
        (cards, row_w, row_h, origin)
    }

    /// What lies behind a panel's window, before it shows.
    unsafe fn shoot_behind(&mut self) {
        let Some(target) = self.target.clone() else {
            return;
        };
        let (w, h) = (self.screen.w as i32, self.screen.h as i32);
        let Some(mut px) = grab(self.screen.x as i32, self.screen.y as i32, w, h) else {
            return;
        };
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        let picture = |px: &[u8], w: usize, h: usize| {
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            target
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: w as u32,
                        height: h as u32,
                    },
                    Some(px.as_ptr() as *const core::ffi::c_void),
                    w as u32 * 4,
                    &props,
                )
                .ok()
        };
        let (small, sw, sh) = flyout::blurred(&px, w as usize, h as usize, 8);
        if let Some(panel) = self.panel.as_mut() {
            panel.behind = picture(&px, w as usize, h as usize);
            panel.glass = picture(&small, sw, sh);
            panel.glass_pixels = Some((small, sw as u32, sh as u32));
        }
    }

    /// The screen as the drawer's dim has it: blurred and darkened. Taken
    /// before the view shows.
    unsafe fn shoot_ground(&mut self) {
        let Some(dim) = drawer_glass() else { return };
        let Some(target) = self.render_target() else {
            return;
        };
        // With the last row, which the edge strip paints.
        let (w, h) = (self.screen.w as i32, self.screen.h as i32 + 1);
        let Some(mut px) = grab(self.screen.x as i32, self.screen.y as i32, w, h) else {
            return;
        };
        let (w, h) = (w as usize, h as usize);
        // The bar leaves: what is under it stands in, mirrored, so that no
        // ghost of it stays in the blur.
        let bar = if self.settings.keep_bar {
            0
        } else {
            (self.bar_height as usize).min(h / 2)
        };
        for y in 0..bar {
            let from = (2 * bar - 1 - y) * w * 4;
            px.copy_within(from..from + w * 4, y * w * 4);
        }
        let (mut small, sw, sh) = flyout::blurred(&px, w, h, 8);
        for pixel in small.chunks_exact_mut(4) {
            for c in &mut pixel[..3] {
                let v = u32::from(*c);
                *c = if self.dark {
                    v * (255 - dim) / 255
                } else {
                    v + (255 - v) * dim / 255
                } as u8;
            }
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let size = D2D_SIZE_U {
            width: sw as u32,
            height: sh as u32,
        };
        self.ground = target
            .CreateBitmap(size, Some(small.as_ptr().cast()), sw as u32 * 4, &props)
            .ok()
            .map(|bitmap| Ground {
                bitmap,
                pixels: small,
                size: (sw as u32, sh as u32),
            });
    }

    /// What the cards may show of the window: all of it, or the panel's inside.
    fn seen(&self) -> Rect {
        match &self.panel {
            Some(p) => {
                let (x, y) = self.slid();
                p.rect.moved(x, y)
            }
            None => Rect::new(0.0, 0.0, self.screen.w, self.screen.h),
        }
    }

    /// How far the row stands from its place in a panel.
    fn slid(&self) -> (f32, f32) {
        match (&self.panel, &self.view) {
            (Some(p), Some(v)) => (v.origin.0 - p.origin.0, v.origin.1 - p.origin.1),
            _ => (0.0, 0.0),
        }
    }

    /// The width the row scrolls in.
    fn view_width(&self) -> f32 {
        match &self.panel {
            Some(p) => p.rect.w - 12.0 * self.scale,
            None => self.screen.w - 48.0 * self.scale,
        }
    }

    unsafe fn shoot_bar(&mut self) {
        let (w, h) = (self.screen.w as i32, self.bar_height as i32);
        let Some(target) = self.target.clone() else {
            return;
        };
        if h <= 0 || w <= 0 {
            return;
        }
        let from = GetDC(None);
        let to = CreateCompatibleDC(from);
        let bitmap = CreateCompatibleBitmap(from, w, h);
        let old = SelectObject(to, bitmap);
        let taken = BitBlt(
            to,
            0,
            0,
            w,
            h,
            from,
            self.screen.x as i32,
            self.screen.y as i32,
            SRCCOPY | CAPTUREBLT,
        );
        SelectObject(to, old);
        let picture = || -> Option<ID2D1Bitmap> {
            taken.ok()?;
            let copy = self
                .wic
                .CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), WICBitmapIgnoreAlpha)
                .ok()?;
            let converter = self.wic.CreateFormatConverter().ok()?;
            converter
                .Initialize(
                    &copy,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .ok()?;
            target.CreateBitmapFromWicBitmap(&converter, None).ok()
        };
        self.bar = picture().map(|p| (p, h as f32));
        self.bar_shape = window::bar_shape(Rect::new(
            self.screen.x,
            self.screen.y,
            self.screen.w,
            h as f32,
        ))
        .map(|r| r.moved(-self.screen.x, -self.screen.y));
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(to);
        ReleaseDC(None, from);
    }

    unsafe fn render_target(&mut self) -> Option<ID2D1RenderTarget> {
        let size = D2D_SIZE_U {
            width: self.screen.w as u32,
            height: self.screen.h as u32,
        };
        if let Some(t) = &self.target {
            let now = t.GetPixelSize();
            if now.width == size.width && now.height == size.height {
                return Some(t.clone());
            }
        }
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            // Units are the screen's pixels.
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let target: ID2D1RenderTarget = if self.render {
            let picture = self
                .wic
                .CreateBitmap(
                    size.width,
                    size.height,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapCacheOnDemand,
                )
                .ok()?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                ..props
            };
            let target = self
                .factory
                .CreateWicBitmapRenderTarget(&picture, &props)
                .ok()?;
            self.offscreen = Some(picture);
            target
        } else {
            let window = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: size,
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.factory
                .CreateHwndRenderTarget(&props, &window)
                .ok()?
                .cast()
                .ok()?
        };
        self.brush = target.CreateSolidColorBrush(&white(1.0), None).ok();
        self.wallpaper_path.clear();
        self.bitmaps.clear();
        self.target = Some(target.clone());
        Some(target)
    }

    /// The desktop's picture and each card's, loaded where they changed.
    unsafe fn load_pictures(&mut self, target: &ID2D1RenderTarget, spaces: &[(Rect, Workspace)]) {
        let desktop = desktop_picture();
        if desktop != self.wallpaper_path {
            let loaded = self.load_wallpaper(target, &desktop);
            (self.wallpaper, self.wallpaper_source) = loaded.unzip();
            self.wallpaper_path = desktop.clone();
        }
        for (_, space) in spaces {
            let path = picture_of(space, &desktop);
            if !self.pictures.contains_key(path) {
                let picture = self.decode(path);
                self.pictures.insert(path.to_string(), picture);
            }
            if !self.bitmaps.contains_key(path) {
                if let Some(Some(source)) = self.pictures.get(path) {
                    if let Ok(bitmap) = target.CreateBitmapFromWicBitmap(source, None) {
                        self.bitmaps.insert(path.to_string(), bitmap);
                    }
                }
            }
        }
    }

    /// A picture at a card's size, kept in memory.
    unsafe fn decode(&self, path: &str) -> Option<IWICBitmapSource> {
        let frame = self
            .wic
            .CreateDecoderFromFilename(
                &HSTRING::from(path),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?
            .GetFrame(0)
            .ok()?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h).ok()?;
        let k = (1200.0 / w.max(1) as f32).min(1.0);
        let scaler = self.wic.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(
                &frame,
                (w as f32 * k).ceil() as u32,
                (h as f32 * k).ceil() as u32,
                WICBitmapInterpolationModeFant,
            )
            .ok()?;
        let converter = self.wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        self.wic
            .CreateBitmapFromSource(&converter, WICBitmapCacheOnLoad)
            .ok()?
            .cast()
            .ok()
    }

    /// The desktop's picture, scaled to cover the screen.
    unsafe fn load_wallpaper(
        &self,
        target: &ID2D1RenderTarget,
        path: &str,
    ) -> Option<(ID2D1Bitmap, IWICBitmapSource)> {
        let frame = self
            .wic
            .CreateDecoderFromFilename(
                &HSTRING::from(path),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?
            .GetFrame(0)
            .ok()?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h).ok()?;
        let cover = (self.screen.w / w as f32).max(self.screen.h / h as f32);
        let scaler = self.wic.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(
                &frame,
                (w as f32 * cover).ceil() as u32,
                (h as f32 * cover).ceil() as u32,
                WICBitmapInterpolationModeFant,
            )
            .ok()?;
        let converter = self.wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        // Decoded once: the corners' layer draws from it too.
        let kept: IWICBitmapSource = self
            .wic
            .CreateBitmapFromSource(&converter, WICBitmapCacheOnLoad)
            .ok()?
            .cast()
            .ok()?;
        let bitmap = target.CreateBitmapFromWicBitmap(&kept, None).ok()?;
        Some((bitmap, kept))
    }

    unsafe fn icon(&self, window: HWND) -> Option<IWICBitmapSource> {
        let mut found = 0usize;
        let _ = SendMessageTimeoutW(
            window,
            WM_GETICON,
            WPARAM(ICON_BIG as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            20,
            Some(&mut found),
        );
        if found == 0 {
            found = GetClassLongPtrW(window, GCLP_HICON);
        }
        if found == 0 {
            found = LoadIconW(None, IDI_APPLICATION).ok()?.0 as usize;
        }
        let bitmap = self
            .wic
            .CreateBitmapFromHICON(HICON(found as *mut core::ffi::c_void))
            .ok()?;
        let converter = self.wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &bitmap,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        converter.cast().ok()
    }

    /// Where a window's block is in the window now, and its card's box.
    fn block_of(&self, v: &View, space: usize, window: usize) -> (Rect, Rect) {
        let card = v.cards[space];
        let (area, s) = &v.spaces[space];
        let inner = card.inner.moved(v.origin.0 - v.scroll, v.origin.1);
        let w = &s.windows[window];
        let block = match model::block(w, *area, inner, self.scale) {
            Some(b) if s.layout == "scrolling_vertical" => b.moved(0.0, -v.slides[space]),
            Some(b) if s.layout == "scrolling" => b.moved(-v.slides[space], 0.0),
            // Parked off its screen: shown inside the box when chosen.
            Some(b)
                if picked(v, space) == Some(window)
                    && w.rect.is_some_and(|r| model::off(r, *area)) =>
            {
                Rect::new(
                    b.x.min(inner.x + inner.w - b.w).max(inner.x),
                    b.y.min(inner.y + inner.h - b.h).max(inner.y),
                    b.w.min(inner.w),
                    b.h.min(inner.h),
                )
            }
            Some(b) => b,
            None => {
                // Minimised: a small square in the row at the foot of the box.
                let side = 22.0 * self.scale;
                let small = |up_to: usize| {
                    (0..up_to)
                        .filter(|&w| s.windows[w].rect.is_none() && self.shows(v, space, w))
                        .count() as f32
                };
                let (at, all) = (small(window), small(s.windows.len()));
                let step = 24.0 * self.scale;
                Rect::new(
                    inner.x + (inner.w - all * step) / 2.0 + at * step + self.scale,
                    inner.y + inner.h - side - 4.0 * self.scale,
                    side,
                    side,
                )
            }
        };
        let was = self.morph.as_ref().and_then(|m| {
            let t = (m.since.elapsed().as_secs_f32() * 1000.0 / MORPH_MS).min(1.0);
            Some((*m.from.get(&w.handle)?, 1.0 - (1.0 - t).powi(3)))
        });
        let block = match was {
            Some((from, e)) => between(from, block, e),
            None => block,
        };
        let block = match (&self.dropped, &self.grab) {
            (Some((handle, at)), _) if *handle == w.handle => *at,
            (_, Some(g)) if g.dragging && g.space == space && g.window == window => {
                let width = block.w.min(220.0 * self.scale);
                let height = block.h * width / block.w.max(1.0);
                let held = Rect::new(g.at.0 - width / 2.0, g.at.1 - height / 2.0, width, height);
                between(block, held, self.eased(self.lifted, MORPH_MS))
            }
            _ => block,
        };
        (block, inner)
    }

    /// 0 to 1, out on a cubic, over `ms` since `since`.
    fn eased(&self, since: Instant, ms: f32) -> f32 {
        if !self.settings.animations {
            return 1.0;
        }
        let t = (since.elapsed().as_secs_f32() * 1000.0 / ms).min(1.0);
        1.0 - (1.0 - t).powi(3)
    }

    /// In hand, or on its way from it: over the cards, cut to none.
    fn flying(&self, v: &View, handle: isize) -> bool {
        self.dropped.is_some_and(|d| d.0 == handle)
            || self.morph.as_ref().is_some_and(|m| m.free == Some(handle))
            || self
                .grab
                .as_ref()
                .is_some_and(|g| g.dragging && v.spaces[g.space].1.windows[g.window].handle == handle)
    }

    /// The window in flight and where it is.
    fn flight(&self) -> Option<(isize, Rect)> {
        let v = self.view.as_ref()?;
        v.spaces.iter().enumerate().find_map(|(space, (_, s))| {
            (0..s.windows.len())
                .find(|&w| self.flying(v, s.windows[w].handle))
                .map(|w| (s.windows[w].handle, self.block_of(v, space, w).0))
        })
    }

    /// What a window is cut to.
    fn room_of(&self, v: &View, space: usize, window: usize, inner: Rect) -> Rect {
        if self.flying(v, v.spaces[space].1.windows[window].handle) {
            self.seen()
        } else {
            self.room(v, space, inner)
        }
    }

    /// Where the ground of the card in hand is, in the row.
    fn plate_now(&self) -> Option<Rect> {
        let p = self.plate.as_ref()?;
        Some(between(p.from, p.to, self.eased(p.since, PLATE_MS)))
    }

    /// A minimised window shows when the setting says so, or when chosen.
    fn shows(&self, v: &View, space: usize, window: usize) -> bool {
        v.spaces[space].1.windows[window].rect.is_some()
            || self.server.minimized
            || (!self.leading && picked(v, space) == Some(window))
    }

    /// The count at a card's foot, 0 when the setting leaves it out.
    fn counted(&self, v: &View, space: usize) -> usize {
        if self.server.hidden_count {
            self.unseen(v, space)
        } else {
            0
        }
    }

    /// How many of a card's windows are off its screen or behind another.
    fn unseen(&self, v: &View, space: usize) -> usize {
        let (area, s) = &v.spaces[space];
        let covered = model::covered(&s.windows, *area);
        s.windows
            .iter()
            .zip(covered)
            .filter(|(w, hidden)| *hidden || w.rect.is_some_and(|r| model::off(r, *area)))
            .count()
    }

    /// What of a card's box live images may take: not the row at its foot with
    /// the minimised windows and the count.
    fn room(&self, v: &View, space: usize, inner: Rect) -> Rect {
        let windows = &v.spaces[space].1.windows;
        let footed =
            (0..windows.len()).any(|w| windows[w].rect.is_none() && self.shows(v, space, w));
        let foot = if footed { 28.0 * self.scale } else { 0.0 };
        Rect::new(inner.x, inner.y, inner.w, inner.h - foot)
    }

    /// The slides and the row's scroll that show the choice, at once or a
    /// step towards them. True while still on the way.
    fn reveal_step(&mut self, at_once: bool, seconds: f32) -> bool {
        let scale = self.scale;
        let view_w = self.view_width();
        let Some(v) = self.view.as_mut() else {
            return false;
        };
        let item = v.list[v.chosen];
        let card = v.cards[item.space];
        let most = (v.row_w - view_w).max(0.0);
        let mut scroll = v.scroll.min(most);
        let peek = 48.0 * scale;
        if let Some(wanted) = self.wanted {
            scroll = wanted.clamp(0.0, most);
        } else if card.frame.x - peek < scroll {
            scroll = (card.frame.x - peek).max(0.0);
        } else if card.frame.x + card.frame.w + peek > scroll + view_w {
            scroll = (card.frame.x + card.frame.w + peek - view_w).min(most);
        }
        // A scrolled plan goes where the pointer is across it, else shows the
        // choice.
        let slides: Vec<f32> = v
            .spaces
            .iter()
            .zip(&v.cards)
            .enumerate()
            .map(|(space, ((area, s), card))| {
                let upright = s.layout == "scrolling_vertical";
                if !upright && s.layout != "scrolling" {
                    return 0.0;
                }
                let turn = |r: Rect| if upright { model::flip(r) } else { r };
                let inner = turn(card.inner);
                let of = |w: &model::Window| model::block(w, *area, card.inner, scale).map(turn);
                let shown = card.inner.moved(v.origin.0 - v.scroll, v.origin.1);
                let pointed = self.pointer.filter(|p| shown.has(p.0, p.1)).map(|(x, y)| {
                    let blocks: Vec<Rect> = s.windows.iter().filter_map(of).collect();
                    let shown = turn(shown);
                    let along = if upright { y } else { x };
                    model::slide_at(
                        (along - shown.x) / shown.w.max(1.0),
                        &model::stops(&blocks, inner),
                    )
                });
                let chosen = picked(v, space)
                    .and_then(|w| of(&s.windows[w]))
                    .map(|b| model::slide(b, inner));
                model::plan(pointed, self.pointer.is_some(), chosen, v.slides[space])
            })
            .collect();
        let k = if at_once {
            1.0
        } else {
            1.0 - (-seconds / 0.06).exp()
        };
        let mut moving = false;
        let mut towards = |from: &mut f32, to: f32| {
            *from += (to - *from) * k;
            if (to - *from).abs() < 0.5 {
                *from = to;
            } else {
                moving = true;
            }
        };
        towards(&mut v.scroll, scroll);
        for (from, to) in v.slides.iter_mut().zip(slides) {
            towards(from, to);
        }
        moving
    }

    /// `raw`: 0 as the screen was, 1 in place, past either end as it bounces.
    unsafe fn draw(&mut self, raw: f32) {
        self.update_glows();
        self.update_badges();
        self.update_plate();
        let held = self.grab.as_ref().filter(|g| g.dragging).zip(self.view.as_ref());
        let from_row = held.is_some_and(|(g, v)| !v.spaces[g.space].1.windows[g.window].drawer);
        let tray_to = f32::from(from_row && self.server.drawer);
        let tray_ms = if self.settings.animations { 160.0 } else { 0.0 };
        self.tray_in.towards(tray_to, tray_ms, Instant::now());
        let Some(target) = self.target.clone() else {
            return;
        };
        let slide = self.panel.as_ref().map(|panel| {
            let entering = !matches!(self.phase, Phase::Closing(..));
            let thickness = self.settings.look.thickness * self.scale;
            let (x, y, _) = flyout::motion(panel.ask.edge, raw, thickness, entering);
            (panel.origin.0 + x, panel.origin.1 + y)
        });
        if let (Some(at), Some(v)) = (slide, self.view.as_mut()) {
            v.origin = at;
        }
        let (Some(v), Some(brush)) = (self.view.as_ref(), self.brush.clone()) else {
            return;
        };
        // A panel has no glide of its own cards: the whole of it comes and goes.
        let motion = self.panel.as_ref().map(|panel| {
            let entering = !matches!(self.phase, Phase::Closing(..));
            flyout::motion(
                panel.ask.edge,
                raw,
                self.settings.look.thickness * self.scale,
                entering,
            )
        });
        let raw = if motion.is_some() { 1.0 } else { raw };
        let p = raw.clamp(0.0, 1.0);
        let strength = motion.map_or(1.0, |m| m.2);
        let s = self.scale;
        let (screen_w, screen_h) = (self.screen.w, self.screen.h);
        let drawing = Instant::now();
        target.BeginDraw();
        target.SetTransform(&Matrix3x2::identity());
        let dark = self.dark;
        let tone = |d: f32, l: f32| if dark { d } else { l };
        let white = |a: f32| {
            let v = tone(1.0, 0.0);
            rgb(v, v, v, a)
        };
        let ink = |a: f32| {
            let v = tone(1.0, 0.11);
            rgb(v, v, v, a)
        };
        let surface = |a: f32| {
            let v = tone(0.17, 0.976);
            rgb(v, v, v, a)
        };
        let base = tone(0.063, 0.953);
        target.Clear(Some(&rgb(base, base, base, 1.0)));
        let fill = |r: Rect, radius: f32, color: D2D1_COLOR_F| {
            brush.SetColor(&color);
            target.FillRoundedRectangle(&rounded(r, radius), &brush);
        };
        let line = |r: Rect, radius: f32, width: f32, color: D2D1_COLOR_F| {
            brush.SetColor(&color);
            target.DrawRoundedRectangle(&rounded(r, radius), &brush, width, None);
        };
        let write = |text: &str, r: Rect, format: &IDWriteTextFormat, color: D2D1_COLOR_F| {
            brush.SetColor(&color);
            let wide: Vec<u16> = text.encode_utf16().collect();
            target.DrawText(
                &wide,
                format,
                &d2d(r),
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        };
        let seen = self.seen();
        if let Some(panel) = &self.panel {
            let all = Rect::new(0.0, 0.0, screen_w, screen_h);
            if let Some(behind) = &panel.behind {
                target.DrawBitmap(
                    behind,
                    Some(&d2d(all)),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                );
            }
            let radius = self.settings.radius * s;
            if self.settings.look.shadow {
                // The bar's: 28 of blur, 6 down, as rings of little strength.
                let strong = if dark { 0.5 } else { 0.2 };
                for i in 0..14 {
                    let grow = (i as f32 - 4.0) * 2.0 * s;
                    let r = Rect::new(
                        seen.x - grow,
                        seen.y - grow + 6.0 * s,
                        seen.w + 2.0 * grow,
                        seen.h + 2.0 * grow,
                    );
                    fill(
                        r,
                        (radius + grow).max(0.0),
                        rgb(0.0, 0.0, 0.0, strong * strength / 14.0),
                    );
                }
            }
            // All in the panel is cut to its round corners, and fades with it.
            let _ = push_round(&target, seen, radius, strength);
            if let Some(glass) = &panel.glass {
                // The small picture, stretched back over the window.
                target.DrawBitmap(
                    glass,
                    Some(&d2d(all)),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
            let (r, g, b) = flyout::glass(dark);
            fill(seen, radius, rgb(r, g, b, self.settings.look.tint));
            line(seen, radius, s, white(if dark { 0.07 } else { 0.059 }));
        } else {
            // Gone to another workspace: its picture, the screen not being it yet.
            let landing = match &self.phase {
                Phase::Closing(_, Some(_)) if !v.spaces[v.anchor].1.displayed => self
                    .bitmaps
                    .get(picture_of(&v.spaces[v.anchor].1, &self.wallpaper_path)),
                _ => None,
            };
            if let Some(picture) = landing {
                let size = picture.GetSize();
                let all = Rect::new(0.0, 0.0, screen_w, screen_h);
                if let Ok(wide) = target.CreateBitmapBrush(picture, None, None) {
                    wide.SetTransform(&layer::cover((size.width, size.height), all));
                    target.FillRectangle(&d2d(all), &wide);
                }
            } else if let Some(picture) = &self.wallpaper {
                let size = picture.GetSize();
                let place = Rect::new(
                    (screen_w - size.width) / 2.0,
                    (screen_h - size.height) / 2.0,
                    size.width,
                    size.height,
                );
                target.DrawBitmap(
                    picture,
                    Some(&d2d(place)),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                );
            }
            // The blur is what the way there shows; the bar's backdrop
            // strength is what it ends on.
            if let Some(g) = &self.ground {
                let (w, h) = (g.size.0 as f32 * 8.0, g.size.1 as f32 * 8.0);
                target.DrawBitmap(
                    &g.bitmap,
                    Some(&d2d(Rect::new(0.0, 0.0, w, h))),
                    p.clamp(0.0, 1.0),
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
            fill(
                Rect::new(0.0, 0.0, screen_w, screen_h),
                0.0,
                rgb(base, base, base, self.settings.backdrop * p),
            );
        }
        let chosen = v.list[v.chosen];
        let accent = self.accent();
        let span = screen_w * 0.6;
        let drag = self.grab.as_ref().filter(|g| g.dragging);
        let over = drag.and_then(|g| self.drop_at(g.at.0, g.at.1));
        // The ground of the card in hand, gliding to it.
        if let Some(plate) = self.plate_now() {
            let side = (chosen.space as isize - v.anchor as isize).signum() as f32;
            let seen_as = if side == 0.0 { p } else { (p * 3.0).min(1.0) };
            let frame = plate.moved(
                v.origin.0 - v.scroll + side * (1.0 - p) * span,
                v.origin.1,
            );
            let radius = (self.settings.radius - 6.0).max(4.0) * s;
            fill(frame, radius, white(0.07 * seen_as));
            line(frame, radius, s, white(0.09 * seen_as));
        }
        for (at, (_, space)) in v.spaces.iter().enumerate() {
            let side = (at as isize - v.anchor as isize).signum() as f32;
            let lit = self.lit(at);
            let alpha = lit * if side == 0.0 { p } else { (p * 3.0).min(1.0) };
            let dx = side * (1.0 - p) * span;
            let card = v.cards[at];
            let frame = card.frame.moved(v.origin.0 - v.scroll + dx, v.origin.1);
            let inner = card.inner.moved(v.origin.0 - v.scroll + dx, v.origin.1);
            if side != 0.0 && (frame.x > screen_w || frame.x + frame.w < 0.0) {
                for live in v.live[at].iter().flatten() {
                    hide(live);
                }
                continue;
            }
            // The cards follow the view's corner, the boxes the cards'.
            let corner = (self.settings.radius - 6.0).max(4.0);
            let radius = corner * s;
            // A line where the next screen's workspaces begin.
            if at > 0 && v.spaces[at - 1].0 != v.spaces[at].0 {
                brush.SetColor(&white(0.16 * alpha));
                let x = frame.x - 3.0 * s;
                target.DrawLine(
                    D2D_POINT_2F { x, y: frame.y },
                    D2D_POINT_2F {
                        x,
                        y: frame.y + frame.h,
                    },
                    &brush,
                    s,
                    None,
                );
            }
            if over == Some(model::Drop::Space(at)) && drag.is_some_and(|g| g.space != at) {
                fill(frame, radius, white(0.06));
                // Its outline grows out of the card's edge, no gap, as a
                // chosen window's ring does.
                let e = self.aim.map_or(1.0, |a| self.eased(a.1, GROW_MS));
                let width = 2.0 * s * e;
                let half = width / 2.0;
                let ring = Rect::new(
                    frame.x - half,
                    frame.y - half,
                    frame.w + width,
                    frame.h + width,
                );
                line(ring, radius + half, width, D2D1_COLOR_F { a: e, ..accent });
            }
            let name = model::title(&space.label, self.settings.numbers);
            let badge = self.badge(frame, &space.name, &space.layout);
            let mut badge_w = badge.map_or(0.0, |b| b.w + 6.0 * s);
            // The windows off their screen or behind another, counted left of
            // the layout.
            let unseen = self.counted(v, at);
            if unseen > 0 {
                let text = format!("+{unseen}");
                let width = (12.0 + 7.0 * text.len() as f32) * s;
                let right = badge.map_or(frame.x + frame.w - 8.0 * s, |b| b.x - 4.0 * s);
                let pill = Rect::new(
                    right - width,
                    badge.map_or(frame.y + 8.0 * s, |b| b.y),
                    width,
                    badge.map_or(20.0 * s, |b| b.h),
                );
                fill(pill, pill.h / 2.0, white(0.08 * alpha));
                write(
                    &text,
                    Rect::new(pill.x, pill.y + 3.0 * s, pill.w, pill.h),
                    &self.centred,
                    ink(0.95 * alpha),
                );
                badge_w += width + 4.0 * s;
            }
            write(
                &name,
                Rect::new(
                    frame.x + 14.0 * s,
                    frame.y + 9.0 * s,
                    (frame.w - 58.0 * s - badge_w).max(0.0),
                    20.0 * s,
                ),
                &self.text,
                ink(0.95 * alpha),
            );
            if let Some(b) = badge {
                fill(b, (corner - 6.0).clamp(4.0, 11.0) * s, white(0.08 * alpha));
                if let Some(g) = self.glyphs.get(space.layout.as_str()) {
                    brush.SetColor(&D2D1_COLOR_F { a: alpha, ..accent });
                    symbol(&target, g, &brush, b.x + 8.0 * s, b.y + 6.0 * s, s);
                }
                write(
                    &model::layout_name(&space.layout),
                    Rect::new(b.x + 14.0 * s, b.y + 3.0 * s, b.w - 14.0 * s, 18.0 * s),
                    &self.centred,
                    ink(0.95 * alpha),
                );
            }
            let box_radius = (corner - 6.0).max(4.0) * s;
            let path = picture_of(space, &self.wallpaper_path);
            if let Some(picture) = self.bitmaps.get(path) {
                let size = picture.GetSize();
                if let Ok(paint) = target.CreateBitmapBrush(picture, None, None) {
                    paint.SetTransform(&layer::cover((size.width, size.height), inner));
                    paint.SetOpacity(alpha);
                    target.FillRoundedRectangle(&rounded(inner, box_radius), &paint);
                }
            }
            fill(inner, box_radius, white(0.03 * alpha));
            line(inner, (corner - 6.0).max(4.0) * s, s, white(0.07 * alpha));
            if space.focused {
                fill(
                    Rect::new(
                        frame.x + frame.w / 2.0 - 8.0 * s,
                        frame.y + frame.h - 4.5 * s,
                        16.0 * s,
                        3.0 * s,
                    ),
                    1.5 * s,
                    D2D1_COLOR_F { a: alpha, ..accent },
                );
            }
            // What the windows are cut to: their card's box, opening out to the
            // screen for the ones gliding.
            let room = self.room(v, at, inner);
            let open_out = |to: Rect| match (motion.is_some(), side == 0.0) {
                (true, _) => to.shared(&seen),
                (false, true) => Rect::lerp(Rect::new(0.0, 0.0, screen_w, screen_h), to, p),
                (false, false) => to,
            };
            // The minimised sit in the row at the foot, the others above it.
            let (cut, low) = (open_out(room), open_out(inner));
            let covered = model::covered(&space.windows, v.spaces[at].0);
            for &w in &model::levels(&space.windows) {
                // Behind another: counted, and shown only when chosen.
                if covered[w] && picked(v, at) != Some(w) && p >= 1.0 {
                    if let Some(live) = &v.live[at][w] {
                        hide(live);
                    }
                }
            }
            // Bottom first; the minimised over the rest.
            let mut order = model::levels(&space.windows);
            order.sort_by_key(|i| (space.windows[*i].rect.is_none(), picked(v, at) == Some(*i)));
            for w in order {
                let window = &space.windows[w];
                if !self.shows(v, at, w) || (covered[w] && picked(v, at) != Some(w) && p >= 1.0) {
                    continue;
                }
                let flying = self.flying(v, window.handle);
                let (block, _) = self.block_of(v, at, w);
                let mut block = block.moved(dx, 0.0);
                // The gliding card's windows go from where they are on screen.
                if side == 0.0 {
                    if let Some(real) = window.rect {
                        let real = real.moved(-self.screen.x, -self.screen.y);
                        block = Rect::lerp(real, block, raw);
                    }
                }
                let small = window.rect.is_none();
                let visible = block.shared(match (flying, small) {
                    (true, _) => &seen,
                    (false, true) => &low,
                    (false, false) => &cut,
                });
                if p > 0.9 && visible.w > 1.0 && lit >= 1.0 {
                    let ringed = if small || flying {
                        block
                    } else {
                        above_foot(block, cut)
                    };
                    let open = if flying { seen } else { low };
                    if let Some(ring) = self.ring_of(window.handle, ringed, open) {
                        let ring = layer::Ring {
                            alpha: ring.alpha * p,
                            ..ring
                        };
                        let _ = layer::ring(&target, &ring, accent, s, (0.0, 0.0));
                    }
                }
                match &v.live[at][w] {
                    Some(live) if !small => {
                        let opacity = match (motion.is_some(), side == 0.0) {
                            (true, _) => strength,
                            (false, true) => lit,
                            (false, false) => alpha,
                        };
                        if self.render {
                            if visible.w > 1.0 && visible.h > 1.0 {
                                let tone = 0.25 + 0.12 * ((at + w) % 5) as f32;
                                fill(visible, 0.0, rgb(0.15, tone, 0.45, opacity));
                            }
                        } else {
                            let still = self.frozen.as_ref().and_then(|f| {
                                let part = if f.covering { f.thawed() } else { 1.0 };
                                Some((f.stills.get(&window.handle)?, part))
                            });
                            match still {
                                Some(((picture, part), thawed)) => {
                                    if visible.w > 1.0 && visible.h > 1.0 {
                                        let (fx, fy) = (part.w / block.w, part.h / block.h);
                                        let from = Rect::new(
                                            part.x + (visible.x - block.x) * fx,
                                            part.y + (visible.y - block.y) * fy,
                                            visible.w * fx,
                                            visible.h * fy,
                                        );
                                        target.DrawBitmap(
                                            picture,
                                            Some(&d2d(visible)),
                                            opacity,
                                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                            Some(&d2d(from)),
                                        );
                                    }
                                    if thawed > 0.0 {
                                        show(live, block, visible, opacity * thawed);
                                    } else {
                                        hide(live);
                                    }
                                }
                                None => show(live, block, visible, opacity),
                            }
                        }
                    }
                    live => {
                        if let Some(live) = live {
                            hide(live);
                        }
                        if visible.w <= 1.0 || visible.h <= 1.0 {
                            continue;
                        }
                        fill(visible, (corner - 8.0).max(4.0) * s, surface(0.88 * alpha));
                        let side = (32.0 * s)
                            .min(visible.w - 6.0)
                            .min(visible.h - 6.0)
                            .max(10.0);
                        if let Some(icon) = &v.icons[at][w] {
                            let spot = Rect::new(
                                visible.x + (visible.w - side) / 2.0,
                                visible.y + (visible.h - side) / 2.0,
                                side,
                                side,
                            );
                            target.DrawBitmap(
                                icon,
                                Some(&d2d(spot)),
                                alpha,
                                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                None,
                            );
                        }
                        if !small && visible.h > 80.0 * s {
                            write(
                                &window.title,
                                Rect::new(
                                    visible.x + 4.0 * s,
                                    visible.y + visible.h / 2.0 + side / 2.0 + 4.0 * s,
                                    visible.w - 8.0 * s,
                                    18.0 * s,
                                ),
                                &self.centred,
                                ink(0.9 * alpha),
                            );
                        }
                    }
                }
            }
        }
        if let Some((picture, h)) = &self.bar {
            if p < 1.0 {
                let place = Rect::new(0.0, -p * h, screen_w, *h);
                // Its own shape alone: what is round it is the view's ground.
                let cut = self.bar_shape.map(|r| r.moved(0.0, -p * h));
                if let Some(cut) = cut {
                    let _ = push_round(&target, cut, self.settings.look.radius * s, 1.0);
                }
                target.DrawBitmap(
                    picture,
                    Some(&d2d(place)),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                );
                if cut.is_some() {
                    target.PopLayer();
                }
            }
        }
        let shown = self.tray_in.at(Instant::now());
        if shown > 0.0 {
            // Out of the cards' top edge, and back into it.
            let tray = self.tray(v).moved(0.0, (1.0 - shown) * 18.0 * s);
            let on = over == Some(model::Drop::Drawer);
            let outer = self.settings.look.radius;
            let corner = (outer - 6.0).max(outer.min(4.0)) * s;
            let (r, g, b) = flyout::glass(dark);
            fill(tray, corner, rgb(r, g, b, self.settings.look.tint * shown));
            fill(tray, corner, white(if on { 0.09 } else { 0.03 } * shown));
            let edge = if on {
                D2D1_COLOR_F { a: shown, ..accent }
            } else {
                white(0.09 * shown)
            };
            line(tray, corner, s, edge);
            // The icon and the words, centred together.
            let x = tray.x + (tray.w - 114.0 * s) / 2.0;
            if let Some(icon) = self.glyphs.get("drawer") {
                brush.SetColor(&ink(0.95 * shown));
                symbol(&target, icon, &brush, x, tray.y + 14.0 * s, 0.8 * s);
            }
            let text = Rect::new(x + 22.0 * s, tray.y + 13.0 * s, 92.0 * s, 20.0 * s);
            write("Move to drawer", text, &self.centred, ink(0.95 * shown));
        }
        if self.render && p >= 1.0 {
            let scene = self.scene(v);
            let _ = layer::draw(
                &target,
                &self.write,
                &scene,
                (0.0, 0.0),
                s,
                1.0,
                dark,
                &mut layer::Cache::default(),
            );
            for ring in self.rings(v) {
                let _ = layer::ring(&target, &ring, accent, s, (0.0, 0.0));
            }
        }
        if motion.is_some() {
            target.PopLayer();
        }
        let drawn = drawing.elapsed().as_secs_f32() * 1000.0;
        let present = Instant::now();
        let lost = target.EndDraw(None, None).is_err();
        self.timing.draw_ms.push(drawn);
        self.timing
            .present_ms
            .push(present.elapsed().as_secs_f32() * 1000.0);
        if lost {
            // The device was lost: built anew at the next opening.
            self.target = None;
        }
    }

    /// Back to the screen, `anchor`'s windows gliding to their places.
    fn send_away(&mut self, command: Option<String>, anchor: Option<usize>) {
        if matches!(self.phase, Phase::Closing(..)) {
            return;
        }
        if let Some(v) = self.view.as_mut() {
            if let Some(a) = anchor {
                v.anchor = a;
            }
        }
        self.drop_grab();
        self.close_menu();
        self.closing_menu = None;
        self.morph = None;
        self.frozen = None;
        self.dropped = None;
        self.show_over();
        self.end_dwell();
        // A grown card and the dimmed ones leave as they are.
        self.stay();
        self.watch_outside(false);
        // Our own glide was the animation: the switch after it has none.
        let command = command.map(|c| {
            // A panel does not zoom: Astur's animation is the only one.
            if self.panel.is_none() && self.server.instant && c.starts_with("command focus") {
                format!("{c} --instant")
            } else {
                c
            }
        });
        let command = match command {
            Some(c) if self.panel.is_none() && c.ends_with(" --instant") => {
                self.land(&c);
                None
            }
            c => c,
        };
        let command = match command {
            Some(c) if c == DRAWER_OPEN => {
                unsafe { self.hand_to_drawer() };
                None
            }
            c => c,
        };
        self.phase = Phase::Closing(Instant::now(), command);
        self.last_frame = None;
        self.held = false;
        unsafe {
            self.label(false);
            self.show_rings(false);
        }
    }

    /// The drawer comes up while the view fades over it: asked for at once,
    /// the view left out of the picture Astur blurs for it.
    unsafe fn hand_to_drawer(&mut self) {
        self.to_drawer = true;
        // The bar comes back through the fade: no second one over it.
        self.bar = None;
        let _ = UnregisterHotKey(self.hwnd, ESCAPE_KEY);
        if let Some(edge) = &self.edge {
            edge.hide();
        }
        let _ = SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE);
        let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
        let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), 255, LWA_ALPHA);
        signals::say(&self.writer, "command swipe_capture off");
        std::thread::sleep(std::time::Duration::from_millis(30));
        self.note(&format!("sent: {DRAWER_OPEN}"));
        let _ = self.ask(DRAWER_OPEN);
    }

    /// Ask for the switch while the view still covers it, and take the
    /// windows' new places: the glide out ends where they now are, a scrolled
    /// plan included, and nothing moves after it.
    fn land(&mut self, command: &str) {
        self.note(&format!("sent: {command}"));
        let _ = self.ask(command);
        std::thread::sleep(std::time::Duration::from_millis(90));
        let now = self.workspaces();
        let Some(v) = self.view.as_mut() else { return };
        let space = &mut v.spaces[v.anchor].1;
        let Some((_, there)) = now.iter().find(|(_, s)| s.name == space.name) else {
            return;
        };
        for window in &mut space.windows {
            if let Some(n) = there.windows.iter().find(|n| n.handle == window.handle) {
                window.rect = n.rect;
            }
        }
    }

    fn go(&mut self) {
        if !self.shown() {
            return;
        }
        let Some(v) = self.view.as_ref() else { return };
        let item = v.list[v.chosen];
        let mut command = command_for(&v.spaces[item.space].1, picked(v, item.space));
        // The pointer chose: it stays where the hand put it.
        if self.leading && self.keep_cursor {
            command.push_str(" --keep-cursor");
        }
        self.send_away(Some(command), Some(item.space));
    }

    unsafe fn finish(&mut self, command: Option<String>) {
        // A panel is gone already: Astur's switch is seen.
        if self.panel.is_some() {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        drag_card::end();
        let _ = UnregisterHotKey(self.hwnd, ESCAPE_KEY);
        if let Some(edge) = &self.edge {
            edge.hide();
        }
        if let Some(command) = command {
            self.note(&format!("sent: {command}"));
            let _ = self.ask(&command);
            // Astur moves under the last picture, unseen.
            std::thread::sleep(std::time::Duration::from_millis(90));
        }
        let _ = ShowWindow(self.hwnd, SW_HIDE);
        if std::mem::take(&mut self.to_drawer) {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
            let _ = SetWindowDisplayAffinity(self.hwnd, WDA_NONE);
        } else {
            signals::say(&self.writer, "command swipe_capture off");
        }
        let _ = KillTimer(self.hwnd, TIMER_RETURN);
        self.gone.clear();
        self.view = None;
        self.asked = None;
        self.phase = Phase::Open;
        self.note("hidden");
    }

    /// The row under the view, painted as the view's ground: the view itself
    /// stops short of it, or Windows takes it for a game and the bar hides.
    unsafe fn paint_edge(&mut self, raw: f32) {
        let Some(mut edge) = self.edge.take() else {
            return;
        };
        let alpha = raw.clamp(0.0, 1.0);
        match self.view.as_ref() {
            Some(v) if self.panel.is_none() && alpha > 0.0 => {
                let rect = Rect::new(0.0, self.screen.h, self.screen.w, 1.0);
                let ground = [layer::Round {
                    rect,
                    radius: 0.0,
                    corners: [false; 4],
                    full: true,
                    paint: self.behind(v),
                }];
                let at = (self.screen.x + self.away_by(), self.screen.y);
                let _ = edge.paint(rect, at, alpha, |target, origin| {
                    layer::corners(target, &ground, origin, &mut layer::Cache::default())
                });
            }
            _ => edge.hide(),
        }
        self.edge = Some(edge);
    }

    /// One frame of whatever moves. False once all is still.
    unsafe fn tick(&mut self) -> bool {
        if self.view.is_none() {
            return false;
        }
        if matches!(self.phase, Phase::Held(_, at) if at.elapsed().as_secs() >= STALE_S) {
            self.send_away(None, None);
        }
        let now = Instant::now();
        let step = self.last_frame.map_or(0.0, |l| (now - l).as_secs_f32());
        let whole = match (&self.panel, &self.phase) {
            _ if !self.settings.animations => 1.0,
            (Some(_), Phase::Closing(..)) => self.settings.look.close_ms.max(1.0),
            (Some(_), _) => self.settings.look.open_ms.max(1.0),
            (None, _) => GLIDE_MS,
        };
        let linear = self.panel.is_some();
        let over = self.over_by();
        let since = |start: Instant| (now - start).as_secs_f32() * 1000.0 / whole;
        let (raw, gliding, done) = match &self.phase {
            Phase::Opening(start) => {
                let t = since(*start);
                let raw = if linear {
                    t.min(1.0)
                } else {
                    1.0 - model::left(t, over)
                };
                (raw, t < 1.0, false)
            }
            Phase::Open => (1.0, false, false),
            Phase::Held(v, _) => (*v, true, false),
            Phase::Closing(start, _) => {
                let t = since(*start);
                let raw = if linear {
                    (1.0 - t).max(0.0)
                } else {
                    model::left(t, over)
                };
                (raw, t < 1.0, t >= 1.0)
            }
        };
        if gliding && step > 0.0 {
            self.timing.frames_ms.push(step * 1000.0);
        }
        self.restack();
        self.stretch_step();
        let zooming = self.zoom_step();
        let morphing = self.morph.is_some();
        // This frame is the last: its blocks are drawn in place.
        let landed = self
            .morph
            .as_ref()
            .is_some_and(|m| m.since.elapsed().as_secs_f32() * 1000.0 >= MORPH_MS);
        let sliding = self.reveal_step(false, if step > 0.0 { step.min(0.05) } else { 0.008 });
        self.draw(raw);
        if self.to_drawer {
            let alpha = (raw.clamp(0.0, 1.0) * 255.0) as u8;
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
        } else {
            self.paint_edge(raw);
        }
        self.last_frame = Some(now);
        if done {
            if let Phase::Closing(_, command) = std::mem::replace(&mut self.phase, Phase::Open) {
                self.finish(command);
            }
            return false;
        }
        if !gliding && matches!(self.phase, Phase::Opening(_)) {
            self.phase = Phase::Open;
        }
        if landed {
            self.morph = None;
        }
        let frozen = self.frozen.is_some();
        if self.frozen.as_ref().is_some_and(|f| f.thawed() >= 1.0) {
            // Drawn once more, live alone.
            self.frozen = None;
            self.draw(raw);
        }
        // Labels and rings follow a plan the pointer slides and blocks on their
        // way: hidden and faded in again, they blink.
        let up = !gliding && !zooming && matches!(self.phase, Phase::Open);
        let aiming = self
            .aim
            .is_some_and(|a| a.1.elapsed().as_secs_f32() * 1000.0 < GROW_MS + 60.0);
        let gliding_ground = self
            .plate
            .as_ref()
            .is_some_and(|p| p.since.elapsed().as_secs_f32() * 1000.0 < PLATE_MS);
        let carrying = self.grab.as_ref().is_some_and(|g| g.dragging)
            && self.lifted.elapsed().as_secs_f32() * 1000.0 < MORPH_MS;
        let traying = !self.tray_in.done(now);
        let labelling = self.label(up);
        self.show_rings(up);
        let listing = self.menu_frame();
        let badging = self.badges.values().any(|t| !t.done(now));
        let moving = labelling
            || listing
            || badging
            || self.glowing()
            || gliding
            || sliding
            || zooming
            || morphing
            || frozen
            || aiming
            || gliding_ground
            || carrying
            || self.stretch.is_some()
            || traying;
        if !moving {
            self.last_frame = None;
        }
        moving
    }

    fn item_at(&self, x: f32, y: f32) -> Option<usize> {
        let v = self.view.as_ref()?;
        if !self.seen().has(x, y) {
            return None;
        }
        let mut empty = None;
        for (i, item) in v.list.iter().enumerate() {
            let card = v.cards[item.space]
                .frame
                .moved(v.origin.0 - v.scroll, v.origin.1);
            if !card.has(x, y) {
                continue;
            }
            match item.window {
                Some(w) => {
                    let (block, inner) = self.block_of(v, item.space, w);
                    if self.shows(v, item.space, w) && block.shared(&inner).has(x, y) {
                        return Some(i);
                    }
                }
                None => empty = Some(i),
            }
        }
        empty
    }

    fn card_at(&self, x: f32, y: f32) -> Option<usize> {
        let v = self.view.as_ref()?;
        if !self.seen().has(x, y) {
            return None;
        }
        v.cards
            .iter()
            .position(|c| c.frame.moved(v.origin.0 - v.scroll, v.origin.1).has(x, y))
    }

    /// "Move to drawer", above the cards.
    fn tray(&self, v: &View) -> Rect {
        let (w, h) = (240.0 * self.scale, 44.0 * self.scale);
        // Half way down the room over the cards.
        let top = v
            .cards
            .iter()
            .map(|c| c.frame.y)
            .fold(f32::MAX, f32::min);
        Rect::new(
            (self.screen.w - w) / 2.0,
            match &self.panel {
                Some(_) => v.origin.1,
                None => ((v.origin.1 + top - h) / 2.0).max(0.0),
            },
            w,
            h,
        )
    }

    fn drop_at(&self, x: f32, y: f32) -> Option<model::Drop> {
        let v = self.view.as_ref()?;
        if self.server.drawer && self.tray(v).has(x, y) {
            return Some(model::Drop::Drawer);
        }
        self.card_at(x, y).map(model::Drop::Space)
    }

    /// The card a carried window would go to.
    fn aim_at(&mut self, over: Option<usize>) {
        if self.aim.map(|a| a.0) != over {
            self.aim = over.map(|space| (space, Instant::now()));
            self.last_frame = None;
        }
    }

    /// Glide from where it was let go to where it now belongs.
    fn glide_from(&mut self, flight: Option<(isize, Rect)>) {
        let Some((handle, at)) = flight.filter(|_| self.settings.animations) else {
            return;
        };
        self.morph = Some(Morph {
            free: Some(handle),
            since: Instant::now(),
            from: std::iter::once((handle, at)).collect(),
        });
        self.last_frame = None;
    }

    fn drop_grab(&mut self) {
        self.aim_at(None);
        if self.grab.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.last_frame = None;
        }
    }

    fn press(&mut self, x: f32, y: f32) {
        let Some(i) = self.item_at(x, y) else { return };
        let Some(v) = self.view.as_ref() else { return };
        let item = v.list[i];
        let Some(window) = item.window else { return };
        self.grab = Some(Grab {
            space: item.space,
            window,
            from: (x, y),
            at: (x, y),
            dragging: false,
        });
        unsafe {
            SetCapture(self.hwnd);
        }
    }

    /// True once the pointer has a window in hand.
    fn drag(&mut self, x: f32, y: f32) -> bool {
        let far = 6.0 * self.scale;
        let Some(g) = self.grab.as_mut() else {
            return false;
        };
        g.at = (x, y);
        let starts = !g.dragging && (x - g.from.0).abs() + (y - g.from.1).abs() > far;
        g.dragging |= starts;
        let (dragging, space, window) = (g.dragging, g.space, g.window);
        if starts {
            self.lifted = Instant::now();
            // Letting go of Win with a window in hand goes nowhere.
            self.held = false;
            // The row stays put under the pointer.
            self.wanted = self.view.as_ref().map(|v| v.scroll);
            // Registered again: the last one lies over the others.
            let hwnd = self.hwnd;
            if let Some(v) = self.view.as_mut() {
                if v.live[space][window].is_some() {
                    v.live[space][window] = None;
                    let handle = v.spaces[space].1.windows[window].handle;
                    let source = HWND(handle as *mut core::ffi::c_void);
                    v.live[space][window] = unsafe { live(hwnd, source) };
                }
            }
        }
        if dragging {
            self.last_frame = None;
            let over = match self.drop_at(x, y) {
                Some(model::Drop::Space(to)) if to != space => Some(to),
                _ => None,
            };
            self.aim_at(over);
        }
        dragging
    }

    /// The window in hand, let go.
    fn drop_window(&mut self, grab: Grab, flight: Option<(isize, Rect)>) {
        self.aim_at(None);
        let to = self.drop_at(grab.at.0, grab.at.1);
        let command = self.view.as_ref().zip(to).and_then(|(v, to)| {
            let from_drawer = to == model::Drop::Drawer && !self.server.drawer;
            (!from_drawer)
                .then(|| model::drop_command(&v.spaces, grab.space, grab.window, to))
                .flatten()
        });
        if let Some(command) = command {
            // Held where it was let go until Astur has moved it; the windows it
            // leaves and joins are resized meanwhile.
            self.dropped = flight;
            unsafe {
                self.freeze(grab.space);
                if let Some(model::Drop::Space(to)) = to {
                    self.freeze(to);
                }
            }
            self.note(&format!("sent: {command}"));
            let _ = self.ask(&command);
            unsafe {
                SetTimer(self.hwnd, TIMER_MOVED, 200, None);
            }
        } else {
            self.glide_from(flight);
        }
        self.last_frame = None;
    }

    fn event(&mut self, e: Event, keep: bool) {
        match e {
            Event::Hotkey => {
                if self.view.is_none() {
                    self.held = false;
                    unsafe {
                        self.open(1, 0);
                    }
                } else {
                    self.send_away(None, None);
                }
                return;
            }
            Event::Signals => {
                while let Ok(signal) = self.events.try_recv() {
                    unsafe { self.heard(signal) }
                }
                return;
            }
            Event::Timer(TIMER_SHOW) => {
                unsafe { self.show_pending() }
                return;
            }
            Event::Timer(TIMER_RETURN) => {
                let now = Instant::now();
                // Only one still there is worth making the view again for.
                let back = self.gone.iter().any(|(handle, until)| unsafe {
                    let window = HWND(*handle as *mut core::ffi::c_void);
                    *until <= now && IsWindowVisible(window).as_bool()
                });
                self.gone.retain(|g| g.1 > now);
                if self.gone.is_empty() {
                    unsafe {
                        let _ = KillTimer(self.hwnd, TIMER_RETURN);
                    }
                }
                if back {
                    unsafe { self.rebuild(None) }
                }
                return;
            }
            Event::Timer(TIMER_MOVED) => {
                unsafe {
                    let _ = KillTimer(self.hwnd, TIMER_MOVED);
                    self.rebuild(None);
                    // What Astur moved may have taken the keyboard.
                    if !self.away && GetForegroundWindow() != self.hwnd {
                        take_focus(self.hwnd);
                    }
                }
                return;
            }
            Event::Timer(TIMER_DWELL) => {
                self.dwelt();
                return;
            }
            Event::Timer(TIMER_HOLD) => {
                self.badge_long();
                return;
            }
            Event::FilesGone => {
                self.files_gone();
                return;
            }
            Event::Timer(TIMER_BACK) => {
                self.stay();
                self.zoom_back();
                return;
            }
            Event::Chord(direction) => {
                unsafe { self.chord(direction) }
                return;
            }
            Event::Timer(TIMER_CHORD) => {
                unsafe { self.chord_released() }
                return;
            }
            _ => {}
        }
        if self.view.is_none() || matches!(self.phase, Phase::Closing(..)) {
            return;
        }
        match e {
            // A held key stops stepping once the pointer has the choice.
            Event::Key(_, true) if self.leading => {}
            Event::Key(key, _) => {
                self.stay();
                self.zoom_back();
                self.key(key)
            }
            Event::Files(x, y) => self.files_at(x, y),
            Event::Down(x, y) => {
                let on_cross = self.cross().is_some_and(|c| c.has(x, y));
                self.badge_held = None;
                if let Some(space) = self.badge_at(x, y).filter(|_| self.menu.is_none()) {
                    self.badge_held = Some(Ok(space));
                    unsafe {
                        SetTimer(self.hwnd, TIMER_HOLD, HOLD_MS, None);
                        SetCapture(self.hwnd);
                    }
                    return;
                }
                if self.menu.is_none() && !on_cross {
                    self.press(x, y);
                }
            }
            Event::Lost => {
                self.aim_at(None);
                if self.grab.take().is_some() {
                    self.last_frame = None;
                }
            }
            Event::Right(x, y) => match self.badge_at(x, y) {
                Some(space) if self.menu.is_none() => self.open_menu(space),
                _ => self.close_menu(),
            },
            Event::Middle(x, y) => {
                self.close_menu();
                if let Some(i) = self.item_at(x, y) {
                    if let Some(v) = self.view.as_mut() {
                        v.chosen = i;
                        v.whole = false;
                    }
                    self.wanted = self.view.as_ref().map(|v| v.scroll);
                    unsafe { self.close_chosen() }
                }
            }
            Event::Move(x, y) => {
                if self.menu.is_some() {
                    let row = self.row_at(x, y);
                    if let Some(menu) = self.menu.as_mut() {
                        if menu.current != row {
                            glide_plate(menu, row, self.settings.animations);
                            self.show_over();
                        }
                    }
                    return;
                }
                if self.drag(x, y) {
                    return;
                }
                // A pointer lying still takes nothing from the keys.
                let rest = *self.rest_pointer.get_or_insert((x, y));
                if (x - rest.0).abs() + (y - rest.1).abs() > 3.0 {
                    self.pointer = Some((x, y));
                    self.on_cross = self.cross().is_some_and(|c| c.has(x, y));
                    self.last_frame = None;
                    if self.on_cross {
                        return;
                    }
                    let found = self.item_at(x, y);
                    let beside = self.card_at(x, y).filter(|_| found.is_none());
                    if let Some(v) = self.view.as_mut() {
                        let first = beside.and_then(|s| v.list.iter().position(|i| i.space == s));
                        let Some(i) = found.or(first) else { return };
                        v.chosen = i;
                        v.whole = found.is_none();
                        self.leading = true;
                        self.wanted = Some(v.scroll);
                        self.rest_pointer = Some((x, y));
                    }
                }
            }
            Event::Click(x, y) => {
                if let Some(held) = self.badge_held.take() {
                    unsafe {
                        let _ = KillTimer(self.hwnd, TIMER_HOLD);
                        let _ = ReleaseCapture();
                    }
                    match held {
                        Ok(space) if self.badge_at(x, y) == Some(space) => self.next_layout(space),
                        // The long press's own release leaves its list open.
                        _ => {}
                    }
                    return;
                }
                if self.menu.is_some() {
                    match self.row_at(x, y) {
                        Some(row) => self.pick_layout(row),
                        None => self.close_menu(),
                    }
                    return;
                }
                if self.grab.is_none() && self.cross().is_some_and(|c| c.has(x, y)) {
                    self.wanted = self.view.as_ref().map(|v| v.scroll);
                    unsafe { self.close_chosen() }
                    return;
                }
                self.drag(x, y);
                let flight = self.flight();
                let grab = self.grab.take();
                if grab.is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                if let Some(grab) = grab.filter(|g| g.dragging) {
                    self.drop_window(grab, flight);
                    return;
                }
                if let Some(i) = self.item_at(x, y) {
                    if let Some(v) = self.view.as_mut() {
                        v.chosen = i;
                        v.whole = false;
                    }
                    self.leading = true;
                    self.go();
                } else if let Some(card) = self.card_at(x, y) {
                    self.go_space(card);
                } else if self.panel.is_none() || !self.seen().has(x, y) {
                    self.send_away(None, None);
                }
            }
            Event::Wheel(steps) => {
                self.close_menu();
                // A notch moves the row by one card.
                let view_w = self.view_width();
                if let Some(v) = self.view.as_ref() {
                    let most = (v.row_w - view_w).max(0.0);
                    let card = v.cards.first().map_or(0.0, |c| c.frame.w);
                    let from = self.wanted.unwrap_or(v.scroll);
                    self.wanted = Some((from - steps * card).clamp(0.0, most));
                    self.last_frame = None;
                }
            }
            Event::Outside(x, y) if self.panel.is_some() => {
                let (x, y) = (x - self.screen.x, y - self.screen.y);
                let in_menu = self
                    .menu
                    .as_ref()
                    .and_then(|m| self.menu_rect(m))
                    .is_some_and(|r| r.has(x, y));
                if !self.seen().has(x, y) && !in_menu {
                    // The bar's button must not open it again.
                    self.left_at = Some(Instant::now());
                    self.send_away(None, None);
                }
            }
            Event::Inactive if !keep => {
                if self.panel.is_some() {
                    self.left_at = Some(Instant::now());
                }
                self.send_away(None, None)
            }
            _ => {}
        }
    }

    fn key(&mut self, key: u16) {
        let key = VIRTUAL_KEY(key);
        if let Some(menu) = self.menu.as_mut() {
            let len = menu.rows.len() as isize;
            let step = |from: Option<usize>, by: isize| {
                let start = if by > 0 { -1 } else { 0 };
                Some((from.map_or(start, |f| f as isize) + by).rem_euclid(len) as usize)
            };
            let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            let mut picked = None;
            match key {
                VK_ESCAPE => {
                    self.close_menu();
                    return;
                }
                VK_DOWN => glide_plate(menu, step(menu.current, 1), self.settings.animations),
                VK_UP => glide_plate(menu, step(menu.current, -1), self.settings.animations),
                VK_TAB => {
                    let row = step(menu.current, if back { -1 } else { 1 });
                    glide_plate(menu, row, self.settings.animations)
                }
                VK_RETURN | VK_SPACE => picked = menu.current,
                _ => {}
            }
            match picked {
                Some(row) => self.pick_layout(row),
                None => self.show_over(),
            }
            return;
        }
        if key == VK_ESCAPE && self.grab.as_ref().is_some_and(|g| g.dragging) {
            let flight = self.flight();
            self.drop_grab();
            self.glide_from(flight);
            return;
        }
        self.wanted = None;
        self.pointer = None;
        if key == VK_ESCAPE {
            self.send_away(None, None);
            return;
        }
        if key == VK_RETURN || key == VK_SPACE {
            self.go();
            return;
        }
        if key == VK_DELETE {
            unsafe { self.close_chosen() }
            return;
        }
        let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let blocks: Vec<Rect> = match self.view.as_ref() {
            Some(v) => v
                .list
                .iter()
                .map(|i| match i.window {
                    Some(w) => self.block_of(v, i.space, w).0,
                    None => v.cards[i.space].inner,
                })
                .collect(),
            None => return,
        };
        let Some(v) = self.view.as_mut() else { return };
        match key {
            VK_RIGHT => advance(v, 1),
            VK_LEFT => advance(v, -1),
            VK_TAB => advance(v, if back { -1 } else { 1 }),
            VK_DOWN | VK_UP => {
                v.chosen = model::vertical(&v.list, &blocks, v.chosen, key == VK_DOWN);
                v.whole = false;
            }
            _ => {}
        }
        self.leading = false;
        self.last_frame = None;
        self.note_choice("key");
    }

    /// Messages, then frames while something moves. Waits when nothing does.
    unsafe fn run(&mut self, keep: bool, until_closed: bool) {
        let mut moving = true;
        loop {
            let mut msg = MSG::default();
            if !moving {
                if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    return;
                }
                dispatch(&msg);
            }
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                dispatch(&msg);
            }
            let events = EVENTS.with(|q| std::mem::take(&mut *q.borrow_mut()));
            for e in events {
                self.event(e, keep);
            }
            // Drawn vsync by vsync (the render target waits for it).
            moving = self.tick();
            if until_closed && self.view.is_none() {
                return;
            }
        }
    }

    /// Frames for `ms`, taking no input.
    unsafe fn wait(&mut self, ms: u64) {
        let end = Instant::now() + std::time::Duration::from_millis(ms);
        while Instant::now() < end {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            EVENTS.with(|q| q.borrow_mut().clear());
            if !self.tick() {
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
        }
    }
}

unsafe fn dispatch(msg: &MSG) {
    // A hotkey may be posted to the thread, not to the window.
    if msg.message == WM_HOTKEY && msg.hwnd.0.is_null() {
        push(Event::Hotkey);
    }
    let _ = TranslateMessage(msg);
    DispatchMessageW(msg);
}

/// What is drawn until `PopLayer` is cut to a rounded rectangle, at `alpha`.
unsafe fn push_round(
    target: &ID2D1RenderTarget,
    r: Rect,
    radius: f32,
    alpha: f32,
) -> windows::core::Result<()> {
    let mask = target
        .GetFactory()?
        .CreateRoundedRectangleGeometry(&rounded(r, radius))?;
    let layer = target.CreateLayer(None)?;
    target.PushLayer(
        &D2D1_LAYER_PARAMETERS {
            contentBounds: d2d(r),
            // Borrowed, not given: `mask` outlives the call that takes it.
            geometricMask: std::mem::transmute_copy(&mask),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: alpha,
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        },
        &layer,
    );
    Ok(())
}

/// The screen's pixels in a rectangle, BGRA rows from the top.
unsafe fn grab(x: i32, y: i32, w: i32, h: i32) -> Option<Vec<u8>> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let from = GetDC(None);
    let to = CreateCompatibleDC(from);
    let bitmap = CreateCompatibleBitmap(from, w, h);
    let old = SelectObject(to, bitmap);
    let taken = BitBlt(to, 0, 0, w, h, from, x, y, SRCCOPY | CAPTUREBLT);
    SelectObject(to, old);
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    let read = GetDIBits(
        to,
        bitmap,
        0,
        h as u32,
        Some(px.as_mut_ptr() as *mut core::ffi::c_void),
        &mut info,
        DIB_RGB_COLORS,
    );
    let _ = DeleteObject(bitmap);
    let _ = DeleteDC(to);
    ReleaseDC(None, from);
    (taken.is_ok() && read == h).then_some(px)
}

/// Where the pointer is while a button is held.
fn carried_at() -> Option<(f32, f32)> {
    let mut p = POINT::default();
    unsafe {
        let down = |key: VIRTUAL_KEY| GetAsyncKeyState(i32::from(key.0)) < 0;
        // Either button: they may be swapped.
        ((down(VK_LBUTTON) || down(VK_RBUTTON)) && GetCursorPos(&mut p).is_ok())
            .then_some((p.x as f32, p.y as f32))
    }
}

/// The picture and label of what is dragged: a topmost window of the source's.
unsafe fn drag_image() -> Option<HWND> {
    let mut after = HWND::default();
    while let Ok(found) = FindWindowExW(None, after, w!("SysDragImage"), None) {
        if found.0.is_null() {
            break;
        }
        if IsWindowVisible(found).as_bool() {
            return Some(found);
        }
        after = found;
    }
    None
}

/// Put it back over our windows, only where one of them has got above it:
/// moving it each time makes it flicker.
unsafe fn raise_drag_image() {
    let Some(image) = drag_image() else {
        return;
    };
    let own = std::process::id();
    let mut above = image;
    while let Ok(next) = GetWindow(above, GW_HWNDPREV) {
        if next.0.is_null() {
            return;
        }
        above = next;
        let mut process = 0;
        GetWindowThreadProcessId(above, Some(&mut process));
        if process == own && IsWindowVisible(above).as_bool() {
            let _ = SetWindowPos(
                image,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
            return;
        }
    }
}

/// A layer shown for the first time: on top, but under a dragged picture, so
/// that it never covers it for a frame. One already shown keeps its place.
pub(crate) unsafe fn appear(window: HWND) {
    if !IsWindowVisible(window).as_bool() {
        let _ = SetWindowPos(
            window,
            drag_image().unwrap_or(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

/// A block ending where `room` does: a window is cut above the card's foot,
/// and its ring with it.
fn above_foot(block: Rect, room: Rect) -> Rect {
    Rect::new(
        block.x,
        block.y,
        block.w,
        block.h.min(room.y + room.h - block.y).max(0.0),
    )
}

/// `from` on its way to `to`.
fn between(from: Rect, to: Rect, part: f32) -> Rect {
    let mix = |a: f32, b: f32| a + (b - a) * part;
    Rect::new(
        mix(from.x, to.x),
        mix(from.y, to.y),
        mix(from.w, to.w),
        mix(from.h, to.h),
    )
}

/// A badge's width for its layout's name, in logical units.
fn badge_width(layout: &str) -> f32 {
    model::layout_name(layout).len() as f32 * 6.5 + 34.0
}

/// The plate to `row`: gliding from the last one, straight there from none.
fn glide_plate(menu: &mut Menu, row: Option<usize>, animations: bool) {
    if let Some(at) = row {
        let ms = if animations && menu.current.is_some() {
            90.0
        } else {
            0.0
        };
        menu.plate.towards(at as f32, ms, Instant::now());
    }
    menu.current = row;
}

/// A card's thumbnails, registered bottom first as each lies over those before
/// it: by last use, `top` above them all.
unsafe fn register(hwnd: HWND, windows: &[model::Window], top: Option<usize>) -> Vec<Option<Live>> {
    let mut out: Vec<Option<Live>> = windows.iter().map(|_| None).collect();
    let mut order = model::levels(windows);
    order.sort_by_key(|i| Some(*i) == top);
    for i in order {
        let source = HWND(windows[i].handle as *mut core::ffi::c_void);
        out[i] = live(hwnd, source);
    }
    out
}

unsafe fn live(hwnd: HWND, source: HWND) -> Option<Live> {
    let thumb = DwmRegisterThumbnail(hwnd, source).ok()?;
    let size = DwmQueryThumbnailSourceSize(thumb).unwrap_or_default();
    let entry = Live { thumb, size };
    (size.cx > 0 && size.cy > 0).then_some(entry)
}

/// The chosen window of a card, none when the workspace itself is.
/// Whether another window of the card lies over part of this one in use order.
fn overlaps(v: &View, space: usize, window: usize) -> bool {
    let windows = &v.spaces[space].1.windows;
    let Some(own) = windows[window].rect else {
        return false;
    };
    let order = model::levels(windows);
    let at = order.iter().position(|i| *i == window).unwrap_or(0);
    order[at + 1..]
        .iter()
        .filter_map(|i| windows[*i].rect)
        .any(|r| {
            let both = r.shared(&own);
            both.w > 8.0 && both.h > 8.0
        })
}

/// The next item from what is chosen: from a workspace itself, forward is its
/// first window.
fn advance(v: &mut View, by: isize) {
    if !(v.whole && by > 0) {
        v.chosen = model::step(v.list.len(), v.chosen, by);
    }
    v.whole = false;
}

fn picked(v: &View, space: usize) -> Option<usize> {
    let item = v.list[v.chosen];
    item.window.filter(|_| !v.whole && item.space == space)
}

/// What stands for an item while the view is made again.
fn key_of(v: &View, at: usize) -> String {
    let item = v.list[at];
    let space = &v.spaces[item.space].1;
    match item.window {
        Some(w) => space.windows[w].id.clone(),
        None => format!("space:{}", space.name),
    }
}

fn command_for(space: &Workspace, window: Option<usize>) -> String {
    match window {
        Some(w) => format!("command focus --container-id {}", space.windows[w].id),
        None => format!("command focus --workspace {}", space.name),
    }
}

/// The keyboard for a view opened by another program's keys: the foreground
/// thread's input joined for the time of asking, as Astur does.
unsafe fn take_focus(h: HWND) -> bool {
    let front = GetForegroundWindow();
    let own = GetCurrentThreadId();
    let other = GetWindowThreadProcessId(front, None);
    let attach = other != 0 && other != own && !IsHungAppWindow(front).as_bool();
    if attach {
        let _ = AttachThreadInput(own, other, TRUE);
    }
    let mut took = SetForegroundWindow(h).as_bool();
    let _ = BringWindowToTop(h);
    let _ = SetFocus(h);
    if attach {
        let _ = AttachThreadInput(own, other, FALSE);
    }
    if !took {
        // An empty input event: the last one to send input may take the front.
        let nudge = INPUT {
            r#type: INPUT_MOUSE,
            ..Default::default()
        };
        SendInput(&[nudge], std::mem::size_of::<INPUT>() as i32);
        took = SetForegroundWindow(h).as_bool();
        let _ = SetFocus(h);
    }
    took
}

/// The thumbnail drawn at `block`, cut to `visible` by taking less of it.
unsafe fn show(live: &Live, block: Rect, visible: Rect, alpha: f32) {
    if visible.w < 1.0 || visible.h < 1.0 || block.w < 1.0 || block.h < 1.0 {
        hide(live);
        return;
    }
    // As it is now: Astur may have resized the window since, and a part asked
    // for past its new edge shows the background.
    let size = DwmQueryThumbnailSourceSize(live.thumb)
        .ok()
        .filter(|s| s.cx > 0 && s.cy > 0)
        .unwrap_or(live.size);
    let (fx, fy) = (size.cx as f32 / block.w, size.cy as f32 / block.h);
    let source = Rect::new(
        (visible.x - block.x) * fx,
        (visible.y - block.y) * fy,
        visible.w * fx,
        visible.h * fy,
    );
    let props = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
        rcDestination: win_rect(visible),
        rcSource: win_rect(source),
        opacity: (alpha.clamp(0.0, 1.0) * 255.0) as u8,
        fVisible: TRUE,
        ..Default::default()
    };
    let _ = DwmUpdateThumbnailProperties(live.thumb, &props);
}

unsafe fn hide(live: &Live) {
    let props = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_VISIBLE,
        fVisible: FALSE,
        ..Default::default()
    };
    let _ = DwmUpdateThumbnailProperties(live.thumb, &props);
}

/// The bar's accent for a mode, from Windows' palette.
fn accent(dark: bool) -> D2D1_COLOR_F {
    let mut palette = [0u8; 32];
    let mut size = 32u32;
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
            w!("AccentPalette"),
            RRF_RT_REG_BINARY,
            None,
            Some(palette.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        );
    }
    let (r, g, b) = model::bar_accent(&palette, dark)
        .filter(|c| *c != (0.0, 0.0, 0.0))
        .unwrap_or((0.38, 0.8, 1.0));
    rgb(r, g, b, 1.0)
}

unsafe fn cloak(h: HWND, on: bool) {
    let value = BOOL::from(on);
    let _ = DwmSetWindowAttribute(
        h,
        DWMWA_CLOAK,
        std::ptr::addr_of!(value).cast(),
        std::mem::size_of::<BOOL>() as u32,
    );
}

/// A layout's symbol, ten by ten at (x, y).
unsafe fn symbol(
    target: &ID2D1RenderTarget,
    path: &ID2D1PathGeometry,
    brush: &ID2D1SolidColorBrush,
    x: f32,
    y: f32,
    scale: f32,
) {
    target.SetTransform(&Matrix3x2 {
        M11: scale,
        M12: 0.0,
        M21: 0.0,
        M22: scale,
        M31: x,
        M32: y,
    });
    target.FillGeometry(path, brush, None);
    target.SetTransform(&Matrix3x2::identity());
}

fn symbols(factory: &ID2D1Factory) -> std::collections::HashMap<&'static str, ID2D1PathGeometry> {
    let point = |x: f32, y: f32| D2D_POINT_2F { x, y };
    let build = |text: &str| -> windows::core::Result<ID2D1PathGeometry> {
        unsafe {
            let path = factory.CreatePathGeometry()?;
            let sink = path.Open()?;
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            for segment in model::path(text) {
                match segment {
                    model::Segment::Move(x, y) => {
                        sink.BeginFigure(point(x, y), D2D1_FIGURE_BEGIN_FILLED)
                    }
                    model::Segment::Line(x, y) => sink.AddLine(point(x, y)),
                    model::Segment::Cubic(n) => sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                        point1: point(n[0], n[1]),
                        point2: point(n[2], n[3]),
                        point3: point(n[4], n[5]),
                    }),
                    model::Segment::Close => sink.EndFigure(D2D1_FIGURE_END_CLOSED),
                }
            }
            sink.Close()?;
            Ok(path)
        }
    };
    [
        "dwindle",
        "master",
        "columns",
        "rows",
        "grid",
        "monocle",
        "scrolling",
        "scrolling_vertical",
        "mosaic",
        "floating",
        "drawer",
    ]
    .into_iter()
    .filter_map(|name| Some((name, build(model::glyph(name)?).ok()?)))
    .collect()
}

unsafe fn text_format(
    write: &IDWriteFactory,
    scale: f32,
    centred: bool,
) -> windows::core::Result<IDWriteTextFormat> {
    let f = write.CreateTextFormat(
        w!("Segoe UI Variable Text"),
        None,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        12.0 * scale,
        w!(""),
    )?;
    f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    if centred {
        f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
    }
    Ok(f)
}

/// The picture Windows shows on the desktop now.
fn desktop_picture() -> String {
    let mut path = [0u16; 520];
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            path.len() as u32,
            Some(path.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if read.is_err() {
        return String::new();
    }
    let end = path.iter().position(|c| *c == 0).unwrap_or(0);
    String::from_utf16_lossy(&path[..end])
}

fn picture_of<'a>(space: &'a Workspace, desktop: &'a str) -> &'a str {
    if space.wallpaper.is_empty() {
        desktop
    } else {
        &space.wallpaper
    }
}

fn connect(url: &str) -> Option<WebSocket<TcpStream>> {
    let address = url.strip_prefix("ws://")?.trim_end_matches('/');
    let stream = TcpStream::connect(address).ok()?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    tungstenite::client(url, stream).ok().map(|(s, _)| s)
}

/// Windows' own light or dark mode for apps.
fn windows_dark() -> bool {
    let (mut value, mut size) = (0u32, 4u32);
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::addr_of_mut!(value).cast()),
            Some(&mut size),
        )
    };
    read.is_err() || value == 0
}

/// (private bytes, working set), in MB.
fn memory() -> (f32, f32) {
    let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
    unsafe {
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            std::ptr::addr_of_mut!(c).cast(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        );
    }
    (
        c.PrivateUsage as f32 / 1_048_576.0,
        c.WorkingSetSize as f32 / 1_048_576.0,
    )
}

fn summary(name: &str, mut values: Vec<f32>) -> String {
    if values.is_empty() {
        return format!("{name}: none\n");
    }
    values.sort_by(f32::total_cmp);
    let at = |q: f32| values[((values.len() - 1) as f32 * q) as usize];
    format!(
        "{name}: n={} median={:.1} p95={:.1} max={:.1} ms\n",
        values.len(),
        at(0.5),
        at(0.95),
        at(1.0)
    )
}

/// The window's part of the screen, as a BMP.
unsafe fn shot(screen: Rect, path: &str) -> std::io::Result<()> {
    let (w, h) = (screen.w as i32, screen.h as i32);
    let from = GetDC(None);
    let to = CreateCompatibleDC(from);
    let bitmap = CreateCompatibleBitmap(from, w, h);
    let old = SelectObject(to, bitmap);
    let _ = BitBlt(
        to,
        0,
        0,
        w,
        h,
        from,
        screen.x as i32,
        screen.y as i32,
        SRCCOPY | CAPTUREBLT,
    );
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    GetDIBits(
        to,
        bitmap,
        0,
        h as u32,
        Some(pixels.as_mut_ptr().cast()),
        &mut info,
        DIB_RGB_COLORS,
    );
    SelectObject(to, old);
    let _ = DeleteObject(bitmap);
    let _ = DeleteDC(to);
    ReleaseDC(None, from);
    let mut f = std::fs::File::create(path)?;
    let size = 54 + pixels.len() as u32;
    f.write_all(b"BM")?;
    f.write_all(&size.to_le_bytes())?;
    f.write_all(&0u32.to_le_bytes())?;
    f.write_all(&54u32.to_le_bytes())?;
    f.write_all(&40u32.to_le_bytes())?;
    f.write_all(&w.to_le_bytes())?;
    f.write_all(&(-h).to_le_bytes())?;
    f.write_all(&1u16.to_le_bytes())?;
    f.write_all(&32u16.to_le_bytes())?;
    f.write_all(&[0u8; 24])?;
    f.write_all(&pixels)
}

unsafe fn save_png(
    wic: &IWICImagingFactory,
    picture: &IWICBitmap,
    path: &str,
) -> windows::core::Result<()> {
    let stream = wic.CreateStream()?;
    stream.InitializeFromFilename(&HSTRING::from(path), GENERIC_WRITE.0)?;
    let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
    encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
    let mut frame = None;
    encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
    let Some(frame) = frame else {
        return Ok(());
    };
    frame.Initialize(None)?;
    frame.WriteSource(picture, std::ptr::null())?;
    frame.Commit()?;
    encoder.Commit()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let flag = |name: &str| args.iter().any(|a| a == name);
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if let Some(port) = value("--fake-server").and_then(|p| p.parse().ok()) {
        fake::run(port, value("--out"), flag("--many"), flag("--two"));
        return;
    }
    // Kept running by Astur (`--parent`): it leaves when Astur does.
    if let Some(pid) = value("--parent").and_then(|p| p.parse().ok()) {
        leave_with(pid);
    }
    // One resident view at a time; 2 tells Astur another one has the place.
    if flag("--resident") && !flag("--away") && !unsafe { only_one() } {
        std::process::exit(2);
    }
    if let Err(e) = unsafe { start(&value, &flag) } {
        if let Some(path) = value("--log") {
            let _ = std::fs::write(path, format!("failed: {e}\n"));
        }
    }
}

/// False when another resident view runs. The mutex lasts as the process.
unsafe fn only_one() -> bool {
    let made = CreateMutexW(None, true, w!("Local\\astur_overview_resident"));
    made.is_ok() && GetLastError() != ERROR_ALREADY_EXISTS
}

/// Ends this process when process `pid` ends.
fn leave_with(pid: u32) {
    std::thread::spawn(move || unsafe {
        let Ok(parent) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            // Gone before we looked, or not ours to watch.
            return;
        };
        WaitForSingleObject(parent, INFINITE);
        std::process::exit(0);
    });
}

unsafe fn start(
    value: &dyn Fn(&str) -> Option<String>,
    flag: &dyn Fn(&str) -> bool,
) -> windows::core::Result<()> {
    // Drag and drop needs OLE, which sets the apartment too.
    OleInitialize(None)?;
    let instance = GetModuleHandleW(None)?;
    let class = w!("astur_overview_trial");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        ..Default::default()
    };
    RegisterClassW(&wc);
    // A tool window: Astur and the taskbar leave it alone.
    let hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        class,
        &HSTRING::from("Workspace overview (trial)"),
        WS_POPUP,
        0,
        0,
        1,
        1,
        None,
        None,
        instance,
        None,
    )?;
    let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
    let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
    let wic: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let dpi = GetDpiForSystem().max(96) as f32;
    let away = flag("--away");
    let dock = value("--dock").unwrap_or_else(|| {
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        format!("{local}\\YASB\\dock.json")
    });
    let (sender, events) = std::sync::mpsc::channel();
    let writer = signals::Writer::default();
    if away {
        let _ = SetWindowTextW(hwnd, w!("astur-overview-away"));
    }
    let labels = layer::Layer::new(hwnd, instance.into(), &factory, "Workspace overview labels");
    let above =
        |under: &windows::core::Result<layer::Layer>| under.as_ref().map_or(hwnd, |l| l.window());
    let rings = layer::Layer::new(
        above(&labels),
        instance.into(),
        &factory,
        "Workspace overview rings",
    );
    let over = layer::Layer::new(
        above(&rings),
        instance.into(),
        &factory,
        "Workspace overview list",
    );
    let edge = layer::Layer::new(hwnd, instance.into(), &factory, "Workspace overview edge");
    let dropping = files::register(hwnd);
    let mut app = App {
        hwnd,
        url: value("--url").unwrap_or_else(|| "ws://127.0.0.1:6123".into()),
        socket: None,
        factory,
        target: None,
        offscreen: None,
        render: false,
        bar_wanted: flag("--bar"),
        brush: None,
        text: text_format(&write, dpi / 96.0, false)?,
        centred: text_format(&write, dpi / 96.0, true)?,
        wic,
        wallpaper: None,
        wallpaper_path: String::new(),
        pictures: Default::default(),
        bitmaps: Default::default(),
        screen: Rect::default(),
        scale: dpi / 96.0,
        view: None,
        phase: Phase::Open,
        last_frame: None,
        rest_pointer: None,
        timing: Timing::default(),
        log: value("--log"),
        layer: labels.ok(),
        over: over.ok(),
        edge: edge.ok(),
        files_seen: false,
        stretch: None,
        stretched: 0.0,
        ground: None,
        bar_shape: None,
        to_drawer: false,
        ring_layer: rings.ok(),
        ringed: Vec::new(),
        glows: Vec::new(),
        fresh: false,
        badges: Default::default(),
        morph: None,
        frozen: None,
        plate: None,
        aim: None,
        lifted: Instant::now(),
        dropped: None,
        tray_in: model::Tween::still(0.0),
        wallpaper_source: None,
        spare: Default::default(),
        full: Vec::new(),
        apps: Default::default(),
        closing_menu: None,
        asked: None,
        panel: None,
        left_at: None,
        write,
        away,
        dock,
        settings: model::settings(""),
        keep_cursor: false,
        events,
        writer: writer.clone(),
        held: false,
        presses: 0,
        pending: None,
        leading: false,
        grab: None,
        server: model::Server::default(),
        menu: None,
        badge_held: None,
        dwell: None,
        rest: None,
        zoom: None,
        leaving: false,
        files: (0.0, 0.0),
        held_at: value("--held").and_then(|at| {
            let (x, y) = at.split_once(',')?;
            Some((x.parse().ok()?, y.parse().ok()?))
        }),
        bar: None,
        bar_height: 0.0,
        dark: true,
        pointer: None,
        on_cross: false,
        glyphs: Default::default(),
        text_scale: dpi / 96.0,
        wanted: None,
        gone: Vec::new(),
        labelled: None,
        generation: 0,
    };
    if let Err(e) = &dropping {
        app.note(&format!("files cannot be dragged over the view: {e}"));
    }
    app.glyphs = symbols(&app.factory);
    let keep = flag("--keep");
    if let Some(path) = value("--render") {
        // Nothing on screen, and no focus taken.
        app.away = true;
        app.render = true;
        app.asked = value("--anchor").and_then(|a| {
            let n: Vec<f32> = a.split(',').filter_map(|n| n.parse().ok()).collect();
            let button = Rect::new(*n.first()?, *n.get(1)?, *n.get(2)?, *n.get(3)?);
            Some(flyout::Ask {
                button,
                bar: button,
                edge: flyout::Edge::Top,
            })
        });
        app.open(1, 0);
        app.note(&format!(
            "bar: {} px, picture {}",
            app.bar_height,
            app.bar.is_some()
        ));
        let tabs = value("--tab").and_then(|n| n.parse::<isize>().ok());
        if let Some(v) = app.view.as_mut() {
            v.chosen = model::step(v.list.len(), v.chosen, tabs.unwrap_or(0));
        }
        app.reveal_step(true, 0.0);
        // A card grown, as files resting on it leave it.
        if let Some(card) = value("--zoom").and_then(|n| n.parse::<usize>().ok()) {
            app.zoom_in(card);
            std::thread::sleep(std::time::Duration::from_millis(250));
            app.zoom_step();
        }
        let at = value("--at").and_then(|a| a.parse::<f32>().ok());
        app.draw(at.unwrap_or(100.0) / 100.0);
        if let Some(picture) = &app.offscreen {
            save_png(&app.wic, picture, &path)?;
        }
        app.note(&format!(
            "drawn: {} of {} windows have a thumbnail",
            app.timing.thumbs.0, app.timing.thumbs.1
        ));
        return Ok(());
    }
    if let Some(n) = value("--bench").and_then(|n| n.parse::<usize>().ok()) {
        bench(&mut app, n, value("--out"));
        return Ok(());
    }
    if let Some(path) = value("--shot") {
        app.open(1, 0);
        let at = value("--at").and_then(|a| a.parse::<u64>().ok());
        app.wait(at.unwrap_or(900));
        if app.view.is_some() {
            if let Err(e) = shot(app.screen, &path) {
                app.note(&format!("no picture: {e}"));
            }
        }
        return Ok(());
    }
    if flag("--resident") {
        if !away
            && RegisterHotKey(
                hwnd,
                HOTKEY,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                u32::from(b'O'),
            )
            .is_err()
        {
            app.note("Ctrl+Alt+O is taken by another program");
        }
        if !away {
            app.take_chord();
        }
        signals::listen(app.url.clone(), hwnd.0 as isize, sender, writer);
        if flag("--open") {
            app.open(1, 0);
        } else {
            // The graphics and the wallpaper ready, so the first press is as
            // quick as the next ones.
            app.place(Rect::new(
                0.0,
                0.0,
                GetSystemMetrics(SM_CXSCREEN) as f32,
                GetSystemMetrics(SM_CYSCREEN) as f32,
            ));
            app.render_target();
        }
        app.run(keep, false);
    } else {
        app.open(1, 0);
        app.run(keep, true);
    }
    Ok(())
}

unsafe fn bench(app: &mut App, n: usize, out: Option<String>) {
    let before = memory();
    let mut open_memory = (0.0, 0.0);
    for _ in 0..n {
        app.open(1, 0);
        app.wait(700);
        open_memory = memory();
        app.send_away(None, None);
        app.wait(600);
    }
    let after = memory();
    let mut info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    let refresh = if DwmGetCompositionTimingInfo(None, &mut info).is_ok() {
        let rate = info.rateRefresh;
        rate.uiNumerator as f32 / rate.uiDenominator.max(1) as f32
    } else {
        0.0
    };
    let t = std::mem::take(&mut app.timing);
    let first = t.open_ms.first().copied().unwrap_or(0.0);
    let report = format!(
        "openings: {n}, window {}x{} at {:.0}%, refresh {refresh:.0} Hz\n\
         live thumbnails: {} of {} windows\n\
         first opening: {first:.1} ms\n{}{}{}\
         memory private/working set MB: idle before {:.1}/{:.1}, open {:.1}/{:.1}, closed after {:.1}/{:.1}\n",
        app.screen.w,
        app.screen.h,
        app.scale * 100.0,
        t.thumbs.0,
        t.thumbs.1,
        summary("query", t.query_ms),
        summary("request to first picture", t.open_ms),
        summary("time between frames while gliding", t.frames_ms)
            + &summary("  of which drawing", t.draw_ms)
            + &summary("  of which present", t.present_ms)
            + &summary("labels, drawn once still", t.labels_ms),
        before.0,
        before.1,
        open_memory.0,
        open_memory.1,
        after.0,
        after.1,
    );
    if let Some(path) = out {
        let _ = std::fs::write(path, report);
    }
}
