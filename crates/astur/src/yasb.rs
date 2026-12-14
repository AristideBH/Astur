//! Workspace subset of GlazeWM's WebSocket protocol, for unmodified YASB.
//! All sockets and JSON stay on this worker. The manager only publishes model
//! copies when changed and consumes focus commands through its existing queue.

use std::io;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::handshake::server::{ErrorResponse, Request, Response, ServerHandshake};
use tungstenite::handshake::MidHandshake;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{accept_hdr_with_config, Error, HandshakeError, Message, WebSocket};

use super::{Cmd, Manager};

const MAX_CLIENTS: usize = 16;
const IO_TICK: Duration = Duration::from_millis(16);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

const KEEP_CURSOR: &str = "--keep-cursor";
/// Astur's own option too: the switch without its animation, for a view that
/// has just played its own.
const INSTANT: &str = "--instant";
/// A client's bar keeps this much of one screen edge: tiling and the
/// workspace slide stop before it. Maximized windows still take the screen,
/// unless the client declared `--maximized on` for the strip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Reservation {
    pub monitor: isize,
    /// Index into EDGES, in outer-gap order.
    pub edge: usize,
    /// Physical px from the screen's edge. Zero releases it.
    pub size: i32,
    /// Maximized windows stop before the strip too (`--maximized on`).
    pub maximized: bool,
}

pub(super) const EDGES: [&str; 4] = ["top", "right", "bottom", "left"];

/// How long a reservation outlives its client's connection: a bar that
/// reloads or restarts declares it again, and no window moves.
const RELEASE_GRACE: Duration = Duration::from_secs(10);

/// What the clients hold between them.
#[derive(Default)]
struct Held {
    /// Reservations whose client went, with the time they lapse.
    orphans: Vec<(Reservation, Instant)>,
    /// The last set handed to the manager.
    applied: Vec<Reservation>,
}

fn same_strip(a: &Reservation, b: &Reservation) -> bool {
    (a.monitor, a.edge) == (b.monitor, b.edge)
}

/// Put `new` in a client's list, in place of what it had for that strip. A
/// release stays listed, so that it also ends an orphan of the strip.
fn declare(own: &mut Vec<Reservation>, new: Reservation) {
    own.retain(|r| !same_strip(r, &new));
    own.push(new);
}

impl Held {
    fn orphan(&mut self, lost: &[Reservation], now: Instant) {
        for new in lost.iter().filter(|r| r.size > 0) {
            self.orphans.retain(|(r, _)| !same_strip(r, new));
            self.orphans.push((*new, now + RELEASE_GRACE));
        }
    }

    /// The set to apply, given what connected clients declare, when it differs
    /// from the last one. A declaration ends the orphan of its strip.
    fn settle(&mut self, live: &[Reservation], now: Instant) -> Option<Vec<Reservation>> {
        self.orphans
            .retain(|(r, until)| now < *until && !live.iter().any(|l| same_strip(l, r)));
        let mut all: Vec<Reservation> = Vec::new();
        for new in live
            .iter()
            .chain(self.orphans.iter().map(|(r, _)| r))
            .filter(|r| r.size > 0)
        {
            match all.iter_mut().find(|r| same_strip(r, new)) {
                Some(r) => {
                    r.size = r.size.max(new.size);
                    r.maximized |= new.maximized;
                }
                None => all.push(*new),
            }
        }
        all.sort_by_key(|r| (r.monitor, r.edge));
        (all != self.applied).then(|| {
            self.applied.clone_from(&all);
            all
        })
    }
}

/// Whether the view that claimed Win+Tab is on screen.
static OVERVIEW_OPEN: AtomicBool = AtomicBool::new(false);

/// The bar's button a panel comes out of: rectangles as x, y, w, h in
/// physical pixels of the desktop, and the screen edge the bar is on.
#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    button: [i32; 4],
    bar: Option<[i32; 4]>,
    edge: &'static str,
}

/// What follows `command overview open|toggle`.
fn overview_options<'a>(
    mut rest: &[&'a str],
) -> Result<(Option<&'a str>, Option<Anchor>), &'static str> {
    let rect = |text: &str| {
        let mut parts = text.split(',').map(|n| n.parse::<i32>().ok());
        let mut r = [0; 4];
        for n in &mut r {
            *n = parts.next()??;
        }
        (parts.next().is_none() && r[2] > 0 && r[3] > 0).then_some(r)
    };
    let (mut workspace, mut button, mut bar, mut edge, mut size) = (None, None, None, None, None);
    while let [option, value, more @ ..] = rest {
        match *option {
            "--workspace" if workspace.is_none() => workspace = Some(*value),
            "--anchor" if button.is_none() => button = Some(rect(value).ok_or("bad anchor")?),
            "--bar" if bar.is_none() => bar = Some(rect(value).ok_or("bad bar")?),
            "--edge" if edge.is_none() => {
                edge = Some(
                    ["top", "bottom", "left", "right"]
                        .into_iter()
                        .find(|e| e == value)
                        .ok_or("bad edge")?,
                )
            }
            "--size" if size.is_none() && matches!(*value, "panel" | "full") => size = Some(*value),
            _ => return Err("unknown option"),
        }
        rest = more;
    }
    if !rest.is_empty() {
        return Err("unknown option");
    }
    let panel = match (size, button) {
        (Some("full"), _) | (None, None) => None,
        (_, None) => return Err("missing anchor"),
        (_, Some(button)) => Some(Anchor {
            button,
            bar,
            edge: edge.unwrap_or("top"),
        }),
    };
    Ok((workspace, panel))
}

#[derive(Debug, PartialEq)]
pub(super) enum Focus {
    Workspace {
        monitor: isize,
        index: usize,
    },
    Cycle {
        delta: i32,
        on_monitor: bool,
    },
    /// Set the layout of `target` (monitor handle, workspace index), or of the
    /// focused monitor's active workspace: a name, `next` or `previous`
    /// (config::layout_step). Moves no focus and shows no workspace.
    Layout {
        target: Option<(isize, usize)>,
        layout: String,
    },
    /// A focus action asked with `--keep-cursor`: cursor_follows_focus does
    /// not move the pointer for it. For clicks and wheels on an external bar.
    KeepCursor(Box<Focus>),
    /// A focus action asked with `--instant`.
    Instant(Box<Focus>),
    /// `command overview open|toggle`. The server hands it to the view that
    /// claimed Win+Tab; the manager never sees it.
    Overview {
        toggle: bool,
        workspace: Option<String>,
        /// The button the view comes out of as a panel; None: full screen.
        panel: Option<Anchor>,
    },
    /// Open or close the drawer (`command drawer open` / `close`).
    DrawerShow(bool),
    /// Put a window in the drawer (`add`) or take it out.
    Drawer {
        window: isize,
        add: bool,
    },
    /// One client's declaration. The server keeps it; the manager sees only
    /// `Reserved`.
    Reserve(Reservation),
    /// Everything the clients hold now.
    Reserved(Vec<Reservation>),
    /// Send one tracked window to a workspace (monitor handle, index) without
    /// going there.
    Move {
        window: isize,
        monitor: isize,
        index: usize,
    },
    /// Focus one tracked window, showing its workspace first.
    Window(isize),
}

#[derive(Default)]
struct Snapshot {
    monitors: Vec<MonitorState>,
    primary: usize,
    focused: usize,
    per_monitor: bool,
    labels: Vec<String>,
    icons: Vec<String>,
    wallpapers: Vec<String>,
    layout_cycle: Vec<String>,
    tiling: bool,
    drawer: DrawerState,
}

/// What a bar needs to show the drawer, open or not.
#[derive(Default, PartialEq)]
struct DrawerState {
    /// The monitor it is shown on, 0 while closed.
    monitor: isize,
    windows: Vec<isize>,
    /// `drawer_apps`, to tell which windows went there by themselves.
    apps: String,
}

impl DrawerState {
    fn from_manager(mgr: &Manager) -> Self {
        Self {
            monitor: super::drawer::open_on(),
            windows: super::drawer::contents(mgr),
            apps: mgr.cfg.drawer_apps.clone(),
        }
    }

    fn json(&self) -> Value {
        let windows: Vec<_> = self
            .windows
            .iter()
            .map(|h| {
                json!({"type": "window", "id": format!("window-{h}"), "handle": h,
                    "title": "", "className": "", "processName": "", "auto": false})
            })
            .collect();
        json!({
            "open": self.monitor != 0,
            "monitor": (self.monitor != 0).then_some(self.monitor),
            "windows": windows,
        })
    }
}

struct MonitorState {
    handle: isize,
    /// x, y, width, height of the whole monitor, physical pixels.
    rect: [i32; 4],
    active: usize,
    /// A maximized window is shown on it (`maximized_changed` follows this).
    maximized: bool,
    workspaces: Vec<WorkspaceState>,
}

struct WorkspaceState {
    /// Where the layout puts each tiled window, shown or not.
    tiles: Vec<(isize, [i32; 4])>,
    windows: Vec<isize>,
    floating: Vec<isize>,
    /// Listed windows that belong to the drawer (on screen while it is open).
    drawer: Vec<isize>,
    focused: isize,
    layout: String,
}

fn rect_of(r: &super::RECT) -> [i32; 4] {
    [r.left, r.top, r.right - r.left, r.bottom - r.top]
}

/// workspace_layout as x, y, width, height; nothing with tiling off, when
/// windows stay wherever they are.
fn tiles_of(mgr: &Manager, mi: usize, wi: usize) -> Vec<(isize, [i32; 4])> {
    if !mgr.tiling {
        return Vec::new();
    }
    unsafe { super::workspace_layout(mgr, mi, wi) }
        .into_iter()
        .map(|(h, r)| (h, rect_of(&r)))
        .collect()
}

fn drawer_of(ws: &super::Workspace) -> Vec<isize> {
    super::shown_windows(ws)
        .filter(|&h| super::drawer::is_member(h))
        .collect()
}

fn rect_json([x, y, width, height]: [i32; 4]) -> Value {
    json!({"x": x, "y": y, "width": width, "height": height})
}

impl Snapshot {
    fn matches(&self, mgr: &Manager) -> bool {
        self.primary == mgr.primary
            && self.focused == mgr.focused_mon
            && self.per_monitor == mgr.cfg.per_monitor
            && self.labels == mgr.cfg.workspace_names
            && self.icons == mgr.cfg.workspace_icons
            && self.wallpapers == mgr.cfg.workspace_wallpapers
            && self.layout_cycle == mgr.cfg.layout_cycle
            && self.tiling == mgr.tiling
            && self.drawer == DrawerState::from_manager(mgr)
            && self.monitors.len() == mgr.monitors.len()
            && self
                .monitors
                .iter()
                .zip(&mgr.monitors)
                .enumerate()
                .all(|(mi, (a, b))| {
                    a.handle == b.hmon
                        && a.rect == rect_of(&b.full)
                        && a.active == b.active
                        && a.maximized == unsafe { super::monitor_maximized(b) }
                        && a.workspaces.len() == b.workspaces.len()
                        && a.workspaces
                            .iter()
                            .zip(&b.workspaces)
                            .enumerate()
                            .all(|(wi, (a, b))| {
                                a.windows.iter().copied().eq(super::shown_windows(b))
                                    && a.floating == b.floating
                                    && a.drawer == drawer_of(b)
                                    && a.focused == b.focused
                                    && a.layout == mgr.layout(mi, wi)
                                    && a.tiles == tiles_of(mgr, mi, wi)
                            })
                })
    }

    fn from_manager(mgr: &Manager) -> Self {
        Self {
            primary: mgr.primary,
            focused: mgr.focused_mon,
            per_monitor: mgr.cfg.per_monitor,
            labels: mgr.cfg.workspace_names.clone(),
            icons: mgr.cfg.workspace_icons.clone(),
            wallpapers: mgr.cfg.workspace_wallpapers.clone(),
            layout_cycle: mgr.cfg.layout_cycle.clone(),
            tiling: mgr.tiling,
            drawer: DrawerState::from_manager(mgr),
            monitors: mgr
                .monitors
                .iter()
                .enumerate()
                .map(|(mi, m)| MonitorState {
                    handle: m.hmon,
                    rect: rect_of(&m.full),
                    active: m.active,
                    maximized: unsafe { super::monitor_maximized(m) },
                    workspaces: m
                        .workspaces
                        .iter()
                        .enumerate()
                        .map(|(wi, w)| WorkspaceState {
                            tiles: tiles_of(mgr, mi, wi),
                            // The toggled-away scratchpad is not shown (#22).
                            windows: super::shown_windows(w).collect(),
                            floating: w.floating.clone(),
                            drawer: drawer_of(w),
                            focused: w.focused,
                            layout: mgr.layout(mi, wi).to_string(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    fn number(&self, mi: usize, wi: usize) -> usize {
        if self.per_monitor {
            wi + 1
        } else {
            let n = self.monitors.len();
            wi * n + (mi + n - self.primary % n) % n + 1
        }
    }

    fn name(&self, mi: usize, wi: usize) -> String {
        if self.per_monitor {
            // YASB keys buttons by name across ALL monitors. Local "1" alone
            // would merge unrelated workspaces. Display names remain friendly.
            format!("m{}-w{}", self.monitors[mi].handle, wi + 1)
        } else {
            self.number(mi, wi).to_string()
        }
    }

    fn workspace(&self, name: &str) -> Option<Focus> {
        self.monitors.iter().enumerate().find_map(|(mi, m)| {
            (0..m.workspaces.len()).find_map(|wi| {
                (self.name(mi, wi) == name).then_some(Focus::Workspace {
                    monitor: m.handle,
                    index: wi,
                })
            })
        })
    }

    /// The tracked window a `window-<handle>` id names.
    fn window(&self, id: &str) -> Option<isize> {
        let h: isize = id.strip_prefix("window-")?.parse().ok()?;
        self.monitors
            .iter()
            .flat_map(|m| &m.workspaces)
            .any(|w| w.windows.contains(&h))
            .then_some(h)
    }

    /// Workspace `number`'s `workspace_icons` entry, "" when it has none.
    /// The picture Astur sets when workspace `number` is shown.
    fn wallpaper(&self, number: usize) -> Option<&str> {
        let path = self.wallpapers.get(number - 1)?.trim();
        (!path.is_empty()).then_some(path)
    }

    fn icon(&self, number: usize) -> &str {
        self.icons.get(number - 1).map_or("", String::as_str)
    }

    /// The layouts next / previous step through, in order.
    fn cycle(&self) -> Vec<&'static str> {
        super::config::cycle_list(&self.layout_cycle)
    }

    /// The pipe's `layouts` reply: one line, `ok {json}`.
    fn layouts_line(&self) -> String {
        if self.monitors.is_empty() {
            return "error layouts not ready\n".to_string();
        }
        let monitors: Vec<_> = self
            .monitors
            .iter()
            .enumerate()
            .map(|(mi, m)| {
                let workspaces: Vec<_> = m
                    .workspaces
                    .iter()
                    .enumerate()
                    .map(|(wi, w)| {
                        let number = self.number(mi, wi);
                        json!({
                            "workspace": number, "layout": w.layout, "icon": self.icon(number),
                            "windows": w.windows.len(), "empty": w.windows.is_empty(),
                        })
                    })
                    .collect();
                let active = m.workspaces.get(m.active);
                let [x, y, width, height] = m.rect;
                json!({
                    "monitor": mi + 1, "handle": m.handle,
                    "x": x, "y": y, "width": width, "height": height,
                    "focused": mi == self.focused,
                    "active_workspace": self.number(mi, m.active),
                    "layout": active.map_or("", |w| w.layout.as_str()),
                    "empty": active.is_none_or(|w| w.windows.is_empty()),
                    "workspaces": workspaces,
                })
            })
            .collect();
        format!(
            "ok {}\n",
            json!({"tiling": self.tiling, "layout_cycle": self.cycle(), "monitors": monitors})
        )
    }

    /// `command reserve`'s arguments, for a monitor of this model. A strip is
    /// at most half the screen across it.
    fn reservation(&self, monitor: &str, edge: &str, size: &str) -> Option<Reservation> {
        let monitor: isize = monitor.parse().ok()?;
        let [_, _, width, height] = self.monitors.iter().find(|m| m.handle == monitor)?.rect;
        let edge = EDGES.iter().position(|e| *e == edge)?;
        let across = if edge % 2 == 0 { height } else { width };
        let size: i32 = size.parse().ok()?;
        (0..=across / 2).contains(&size).then_some(Reservation {
            monitor,
            edge,
            size,
            maximized: false,
        })
    }

    fn monitors_json(&self) -> Value {
        let monitors: Vec<_> = self
            .monitors
            .iter()
            .enumerate()
            .map(|(mi, m)| {
                let workspaces: Vec<_> = m
                    .workspaces
                    .iter()
                    .enumerate()
                    .map(|(wi, w)| {
                        let number = self.number(mi, wi);
                        let name = self.name(mi, wi);
                        let label = self
                            .labels
                            .get(number - 1)
                            .filter(|s| !s.is_empty())
                            .cloned()
                            .unwrap_or_else(|| number.to_string());
                        let windows: Vec<_> = w.windows.iter().map(|h| json!({
                    "type": "window", "id": format!("window-{h}"), "handle": h,
                    "title": "", "className": "", "processName": "",
                    "hasFocus": mi == self.focused && wi == m.active && w.focused == *h,
                    "rect": w.tiles.iter().find(|(t, _)| t == h).map(|&(_, r)| rect_json(r)),
                    "displayState": if wi == m.active { "shown" } else { "hidden" },
                    "state": {"type": if w.floating.contains(h) { "floating" } else { "tiling" }},
                    "drawer": w.drawer.contains(h),
                })).collect();
                        json!({
                            "type": "workspace", "id": name, "name": name, "displayName": label,
                            "isDisplayed": wi == m.active,
                            "hasFocus": mi == self.focused && wi == m.active,
                            "children": windows,
                            // Astur's own fields; YASB's GlazeWM client ignores them.
                            "layout": w.layout, "icon": self.icon(number),
                            "wallpaper": self.wallpaper(number),
                            "windows": w.windows.len(), "empty": w.windows.is_empty(),
                        })
                    })
                    .collect();
                let [x, y, width, height] = m.rect;
                json!({"type": "monitor", "handle": m.handle,
                "hardwareId": format!("astur-{}", m.handle),
                "x": x, "y": y, "width": width, "height": height,
                "tiling": self.tiling, "maximized": m.maximized, "children": workspaces})
            })
            .collect();
        // Astur's own fields, like the ones on monitors and workspaces.
        // `focus_flags` and `reserve_edges`: what this build takes, so that a
        // widget sends neither to GlazeWM or to an older Astur, which refuse.
        json!({"monitors": monitors, "layout_cycle": self.cycle(), "drawer_state": self.drawer.json(),
            "focus_flags": [KEEP_CURSOR, INSTANT], "reserve_edges": EDGES, "reserve_maximized": true, "maximized_events": true, "window_focus": true, "window_move": true})
    }
}

/// `monitors` with what only a client that asks needs: each window's title,
/// class, process name and place in the recently used order (0 = latest, null
/// = not focused since Astur started), plus the frame of a window the layout
/// does not place. Read on this worker at query time, so it is current and
/// costs the manager nothing.
fn describe_windows(
    monitors: &Value,
    recent: &[isize],
    describe: impl Fn(isize) -> (String, String, String, Option<[i32; 4]>),
) -> Value {
    let mut data = monitors.clone();
    fn each(v: &mut Value) -> impl Iterator<Item = &mut Value> {
        v.as_array_mut().into_iter().flatten()
    }
    for monitor in each(&mut data["monitors"]) {
        for workspace in each(&mut monitor["children"]) {
            for window in each(&mut workspace["children"]) {
                let Some(h) = window["handle"].as_i64().map(|h| h as isize) else {
                    continue;
                };
                let frame = label(window, h, recent, &describe);
                if window["rect"].is_null() {
                    window["rect"] = frame.map(rect_json).unwrap_or(Value::Null);
                }
            }
        }
    }
    // Put-away drawer windows are in no workspace, and have no frame to give.
    for window in each(&mut data["drawer_state"]["windows"]) {
        if let Some(h) = window["handle"].as_i64().map(|h| h as isize) {
            label(window, h, recent, &describe);
        }
    }
    data
}

/// Name one window of a reply; returns its frame.
fn label(
    window: &mut Value,
    h: isize,
    recent: &[isize],
    describe: &impl Fn(isize) -> (String, String, String, Option<[i32; 4]>),
) -> Option<[i32; 4]> {
    let (title, class, process, frame) = describe(h);
    window["title"] = title.into();
    window["className"] = class.into();
    window["processName"] = process.into();
    window["focusOrder"] = json!(recent.iter().position(|w| *w == h));
    frame
}

/// What the keyboard hook saw of Win+Tab, for a bar's own switcher
/// (`yasb_win_tab`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Switcher {
    /// Tab while Win is down. `first` opens the switcher, `repeat` is the
    /// keyboard's auto-repeat of a held Tab.
    Press {
        shift: bool,
        first: bool,
        repeat: bool,
    },
    /// Win came up: take the selection.
    Release,
    /// Win + the close-window key with the view up: close the selected window.
    Close,
    /// Escape, or a release Astur never saw: close without acting.
    Cancel,
    /// A four-finger swipe taken by `swipe_capture`: +1 next, -1 previous.
    Swipe(i32),
    /// A vertical four-finger swipe (+1 down, -1 up): the client opens or
    /// closes its view.
    SwipeVertical(i32),
    /// Where the fingers are in that swipe, in percent: the view follows them.
    SwipeProgress(i32, u8),
    /// That swipe was let go short of committing: the view goes back.
    SwipeCancel(i32),
    /// The layout shortcut with the view up: `next`, `previous` or a name,
    /// for the workspace the view has in hand.
    Layout(&'static str),
    /// The drawer's shortcut with the view up: the view leaves, then asks.
    Drawer,
}

/// A client's view is on screen: Astur's own strip scroll, active border and
/// layout shortcut stand aside.
pub(super) fn overview_open() -> bool {
    OVERVIEW_OPEN.load(Ordering::Relaxed)
}

fn set_overview_open(open: bool) {
    if OVERVIEW_OPEN.swap(open, Ordering::Relaxed) != open {
        super::push_cmd(super::Cmd::OverviewShown);
    }
}

/// A client's view takes the four-finger swipes (`command swipe_capture on`).
static SWIPE_CAPTURED: AtomicBool = AtomicBool::new(false);
/// Direction of the swipe in progress that was taken, 0 = Astur's own.
static SWIPE_TAKEN: AtomicI32 = AtomicI32::new(0);

/// A client's view is up and takes the swipes.
pub(super) fn swipe_captured() -> bool {
    SWIPE_CAPTURED.load(Ordering::Relaxed)
}

/// Whether the touchpad's event belongs to the client, not to the
/// workspaces. Decided when a swipe starts, so its end follows it; the step
/// is sent when the fingers lift on a swipe that would have switched.
pub(super) fn take_swipe(event: &super::touchpad::Event) -> bool {
    match *event {
        // Captured or not: it is how the client's view opens.
        super::touchpad::Event::Vertical(dir) => {
            switcher_key(Switcher::SwipeVertical(dir));
            true
        }
        super::touchpad::Event::VerticalMove(dir, percent) => {
            switcher_key(Switcher::SwipeProgress(dir, percent));
            true
        }
        super::touchpad::Event::VerticalCancel(dir) => {
            switcher_key(Switcher::SwipeCancel(dir));
            true
        }
        super::touchpad::Event::Start(dir) => {
            let taken = if SWIPE_CAPTURED.load(Ordering::Relaxed) {
                dir
            } else {
                0
            };
            SWIPE_TAKEN.store(taken, Ordering::Relaxed);
            taken != 0
        }
        super::touchpad::Event::End(commit) => {
            let dir = SWIPE_TAKEN.swap(0, Ordering::Relaxed);
            if dir != 0 && commit {
                switcher_key(Switcher::Swipe(dir));
            }
            dir != 0
        }
    }
}

/// The option is on and the server wanted.
pub(super) static SWITCHER_WANTED: AtomicBool = AtomicBool::new(false);
/// Clients that asked for `task_switcher`.
static SWITCHER_LISTENERS: AtomicUsize = AtomicUsize::new(0);
/// Hook to server thread; held only to push or take.
static SWITCHER_KEYS: Mutex<Vec<Switcher>> = Mutex::new(Vec::new());

/// The drawer's head start on the bar's view: it is well on its way out, and
/// the view opens over the rest of the slide, with no still frame between.
const HOLD: Duration = Duration::from_millis(90);

/// Win+Tab with the drawer open: the drawer starts to slide away, then the
/// bar hears of the keys and opens its view.
#[derive(Default)]
struct HeldKeys {
    keys: Vec<Switcher>,
    since: Option<Instant>,
}

impl HeldKeys {
    /// The keys to send now, and whether the drawer is to be closed.
    fn pass(
        &mut self,
        new: Vec<Switcher>,
        drawer_open: bool,
        now: Instant,
    ) -> (Vec<Switcher>, bool) {
        let opens = new
            .iter()
            .any(|k| matches!(k, Switcher::Press { first: true, .. }));
        let close = self.since.is_none() && drawer_open && opens;
        if close {
            self.since = Some(now);
        }
        self.keys.extend(new);
        match self.since {
            Some(at) if drawer_open && now.duration_since(at) < HOLD => (Vec::new(), close),
            _ => {
                self.since = None;
                (std::mem::take(&mut self.keys), close)
            }
        }
    }
}

/// May the hook take Win+Tab from Windows: only while a bar listens, so Task
/// View keeps working when it is closed or has no switcher.
pub(super) fn switcher_ready() -> bool {
    SWITCHER_WANTED.load(Ordering::Relaxed) && SWITCHER_LISTENERS.load(Ordering::Relaxed) > 0
}

pub(super) fn switcher_key(key: Switcher) {
    SWITCHER_KEYS.lock().unwrap().push(key);
    STATE.1.notify_one();
}

fn vertical_name(dir: i32) -> &'static str {
    if dir > 0 {
        "down"
    } else {
        "up"
    }
}

fn switcher_message(key: Switcher) -> Message {
    let data = match key {
        Switcher::Press {
            shift,
            first,
            repeat,
        } => json!({"eventType": "task_switcher", "action": "press",
            "shift": shift, "first": first, "repeat": repeat}),
        Switcher::Release => json!({"eventType": "task_switcher", "action": "release"}),
        Switcher::Close => json!({"eventType": "task_switcher", "action": "close"}),
        Switcher::Cancel => json!({"eventType": "task_switcher", "action": "cancel"}),
        Switcher::Swipe(direction) => {
            json!({"eventType": "task_switcher", "action": "swipe", "direction": direction})
        }
        Switcher::SwipeVertical(dir) => {
            let action = if dir > 0 { "swipe_down" } else { "swipe_up" };
            json!({"eventType": "task_switcher", "action": action})
        }
        Switcher::SwipeProgress(dir, percent) => {
            json!({"eventType": "task_switcher", "action": "swipe_progress",
                "direction": vertical_name(dir), "progress": f64::from(percent) / 100.0})
        }
        Switcher::Drawer => json!({"eventType": "task_switcher", "action": "drawer"}),
        Switcher::Layout(layout) => {
            json!({"eventType": "task_switcher", "action": "layout", "layout": layout})
        }
        Switcher::SwipeCancel(dir) => {
            json!({"eventType": "task_switcher", "action": "swipe_cancel",
                "direction": vertical_name(dir)})
        }
    };
    Message::Text(
        json!({
            "messageType": "event_subscription", "subscriptionId": "astur-workspaces",
            "success": true, "error": null, "data": data,
        })
        .to_string()
        .into(),
    )
}

#[derive(Default)]
struct Published {
    port: u16, // zero = disabled
    revision: u64,
    snapshot: Arc<Snapshot>,
}

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether the server is wanted: the window hook queues its maximized probe only then.
pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}
static STATE: LazyLock<(Mutex<Published>, Condvar)> =
    LazyLock::new(|| (Mutex::new(Published::default()), Condvar::new()));

pub(super) fn publish(mgr: &Manager) {
    // No lock, model copy or wakeup on the default (disabled) path.
    let wanted = mgr.cfg.workspace_server() || mgr.cfg.ipc_enabled;
    if !wanted && !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    ENABLED.store(wanted, Ordering::Relaxed);
    let mut state = STATE.0.lock().unwrap();
    let port = if mgr.cfg.workspace_server() {
        mgr.cfg.yasb_port
    } else {
        0
    };
    if state.port == port && state.snapshot.matches(mgr) {
        return;
    }
    state.port = port;
    state.snapshot = Arc::new(Snapshot::from_manager(mgr));
    state.revision = state.revision.wrapping_add(1);
    STATE.1.notify_one();
}

/// The pipe's `layouts` reply, from the manager's last published model. It
/// can trail a command sent in the same message by that command's run time.
pub(super) fn layouts_reply() -> String {
    let snapshot = Arc::clone(&STATE.0.lock().unwrap().snapshot);
    snapshot.layouts_line()
}

/// Runs only on the manager. Relative commands resolve here so rapid scroll
/// commands accumulate, instead of all targeting the same stale snapshot.
pub(super) unsafe fn focus_workspace(mgr: &mut Manager, focus: Focus) {
    // Before the gate: an emptied set must reach a manager that just turned
    // the server off.
    let focus = match focus {
        Focus::Reserved(all) => return super::set_reserved(mgr, all),
        Focus::Drawer { window, add: true } => return super::drawer::put_in(mgr, window),
        Focus::Drawer { window, add: false } => return super::drawer::take_out(mgr, window),
        // The pointer stays: the bar may be asking in the middle of a drag.
        Focus::DrawerShow(true) => return keeping_cursor(mgr, |mgr| super::drawer::open(mgr)),
        Focus::DrawerShow(false) => {
            return keeping_cursor(mgr, |mgr| super::drawer::close(mgr, true))
        }
        other => other,
    };
    if !mgr.cfg.workspace_server() || mgr.monitors.is_empty() {
        return;
    }
    let target = match focus {
        Focus::KeepCursor(inner) => return keeping_cursor(mgr, |mgr| focus_workspace(mgr, *inner)),
        Focus::Instant(inner) => {
            let animations = std::mem::replace(&mut mgr.cfg.animations, false);
            focus_workspace(mgr, *inner);
            mgr.cfg.animations = animations;
            return;
        }
        Focus::Reserve(_)
        | Focus::Reserved(_)
        | Focus::Drawer { .. }
        | Focus::DrawerShow(_)
        | Focus::Overview { .. } => None,
        Focus::Layout { target, layout } => return change_layout(mgr, target, &layout),
        Focus::Move {
            window,
            monitor,
            index,
        } => {
            if let Some(mi) = mgr.mon_by_hmon(monitor) {
                super::send_window(mgr, window, mi, index);
            }
            return;
        }
        // Switches to its workspace, restores it if minimised, focuses it.
        Focus::Window(h) => return super::process(mgr, Cmd::ActivateWindow(h)),
        Focus::Workspace { monitor, index } => mgr
            .mon_by_hmon(monitor)
            .filter(|&mi| index < mgr.monitors[mi].workspaces.len())
            .map(|mi| (mi, index)),
        Focus::Cycle { delta, on_monitor } => {
            let mut mi = mgr.focused_mon;
            if on_monitor {
                let mut point = super::POINT::default();
                if super::GetCursorPos(&mut point).is_ok() {
                    let hmon = super::MonitorFromPoint(point, super::MONITOR_DEFAULTTONEAREST);
                    mi = mgr.mon_by_hmon(hmon.0 as isize).unwrap_or(mi);
                }
            }
            cycle_target(mgr, mi, delta, on_monitor)
        }
    };
    if let Some((mi, wi)) = target {
        super::show_workspace(mgr, mi, wi);
    }
}

/// Run `action` with cursor_follows_focus off, as the scroll wheel does: the
/// pointer stays where the hand put it.
fn keeping_cursor<T>(mgr: &mut Manager, action: impl FnOnce(&mut Manager) -> T) -> T {
    let follow = std::mem::replace(&mut mgr.cfg.cursor_follows_focus, false);
    let result = action(mgr);
    mgr.cfg.cursor_follows_focus = follow;
    result
}

unsafe fn change_layout(mgr: &mut Manager, target: Option<(isize, usize)>, layout: &str) {
    let at = match target {
        Some((monitor, index)) => mgr.mon_by_hmon(monitor).map(|mi| (mi, index)),
        None => mgr
            .monitors
            .get(mgr.focused_mon)
            .map(|m| (mgr.focused_mon, m.active)),
    };
    if let Some((mi, wi)) = at {
        // Under the view nothing is seen to glide, and the view asks for the
        // new places at once.
        let animations = mgr.cfg.animations;
        mgr.cfg.animations = animations && !overview_open();
        super::set_layout_of(mgr, mi, wi, layout);
        mgr.cfg.animations = animations;
    }
}

fn cycle_target(mgr: &Manager, mi: usize, delta: i32, on_monitor: bool) -> Option<(usize, usize)> {
    let monitor = mgr.monitors.get(mi)?;
    let mut slots: Vec<_> = mgr
        .monitors
        .iter()
        .enumerate()
        .filter(|(i, _)| !on_monitor || *i == mi)
        .flat_map(|(i, m)| (0..m.workspaces.len()).map(move |w| (i, w)))
        .collect();
    if !mgr.cfg.per_monitor {
        slots.sort_by_key(|&(i, w)| mgr.ml_to_global(i, w));
    }
    let current = slots
        .iter()
        .position(|&slot| slot == (mi, monitor.active))?;
    let next = (current as i64 + i64::from(delta)).rem_euclid(slots.len() as i64) as usize;
    Some(slots[next])
}

fn response(command: &str, result: Result<Value, &str>) -> Message {
    let (data, error) = match result {
        Ok(data) => (data, None),
        Err(error) => (json!({}), Some(error)),
    };
    Message::Text(
        json!({
            "messageType": "client_response", "clientMessage": command,
            "success": error.is_none(), "error": error, "data": data,
        })
        .to_string()
        .into(),
    )
}

fn dispatch(
    command: &str,
    snapshot: &Snapshot,
    monitors: &Value,
    subscribed: &mut bool,
    claimed: bool,
    enqueue: &mut impl FnMut(Focus),
) -> Message {
    let mut parts: Vec<_> = command.split_whitespace().collect();
    // Astur's own options, last on any `command focus` form, each once.
    let (mut keep, mut instant) = (false, false);
    loop {
        match parts[..] {
            ["command", "focus", .., KEEP_CURSOR] if !keep => keep = true,
            ["command", "focus", .., INSTANT] if !instant => instant = true,
            _ => break,
        }
        parts.pop();
    }
    let mut focus = |mut f: Focus| {
        if instant {
            f = Focus::Instant(Box::new(f));
        }
        if keep {
            f = Focus::KeepCursor(Box::new(f));
        }
        enqueue(f)
    };
    let result = match parts.as_slice() {
        ["query", "monitors"] => Ok(describe_windows(
            monitors,
            &super::recent_windows(),
            super::window_labels,
        ))
        .map(|mut data| {
            data["task_switcher"] = SWITCHER_WANTED.load(Ordering::Relaxed).into();
            data["swipe_capture"] = super::touchpad::enabled().into();
            data["drawer"] = super::drawer::enabled().into();
            // Whether what is dragged now was taken from a drawer window.
            data["drawer_state"]["drag_from_drawer"] = super::drawer::drag_from().into();
            // Up and down swipes go to the claimant of Win+Tab alone.
            data["claim_swipes"] = true.into();
            // Whether `command overview` has a view to open, and what that
            // view shows.
            data["overview"] = json!({"ready": claimed, "flyout": true,
                "open": OVERVIEW_OPEN.load(Ordering::Relaxed),
                "hidden_count": super::overview::HIDDEN_COUNT.load(Ordering::Relaxed),
                "minimized": super::overview::MINIMIZED.load(Ordering::Relaxed),
                // `overview_program`: "on", "off", or null with none set.
                "program": super::overview::switched()
                    .map(|on| if on { "on" } else { "off" })});
            let apps = &snapshot.drawer.apps;
            for window in data["drawer_state"]["windows"]
                .as_array_mut()
                .into_iter()
                .flatten()
            {
                if let Some(h) = window["handle"].as_i64() {
                    window["auto"] = super::drawer::listed(apps, h as isize).into();
                }
            }
            data
        }),
        // Other names (YASB 3 adds window_managed, monitor_added and more) are
        // fine: those events just never come.
        ["sub", "-e", events @ ..]
            if events.contains(&"workspace_updated")
                || events.contains(&"all")
                || events.contains(&"maximized_changed")
                || events.contains(&"task_switcher") =>
        {
            *subscribed = true;
            Ok(json!({"subscriptionId": "astur-workspaces"}))
        }
        // A bar's choice between the program's view and its own.
        ["command", "overview", "program", verb @ ("on" | "off")] => {
            if super::overview::switched().is_none() {
                Err("no overview_program is set")
            } else {
                super::overview::switch(*verb == "on");
                Ok(json!({}))
            }
        }
        ["command", "overview", verb @ ("open" | "toggle"), rest @ ..] => overview_options(rest)
            .and_then(|(workspace, panel)| {
                if workspace.is_some_and(|name| snapshot.workspace(name).is_none()) {
                    return Err("unknown workspace");
                }
                if !claimed {
                    return Err("the overview is off");
                }
                enqueue(Focus::Overview {
                    toggle: *verb == "toggle",
                    workspace: workspace.map(str::to_string),
                    panel,
                });
                Ok(json!({}))
            }),
        ["command", "overview_swipe", way @ ("up" | "down" | "off")] => {
            super::drawer::set_view_swipe(match *way {
                "down" => 1,
                "up" => -1,
                _ => 0,
            });
            Ok(json!({}))
        }
        // Kept on the peer by `Peer::tick`, so it ends with the connection.
        ["command", "swipe_capture", "on" | "off"]
        | ["command", "task_switcher", "claim" | "release"] => Ok(json!({})),
        ["unsub", "astur-workspaces"] => {
            *subscribed = false;
            Ok(json!({}))
        }
        ["command", "focus", "--workspace", name] => match snapshot.workspace(name) {
            Some(target) => {
                focus(target);
                Ok(json!({}))
            }
            None => Err("unknown workspace"),
        },
        ["command", "move", "--container-id", id, "--workspace", name] => {
            match (snapshot.window(id), snapshot.workspace(name)) {
                (None, _) => Err("unknown window"),
                (Some(window), Some(Focus::Workspace { monitor, index })) => {
                    if snapshot.tiling {
                        enqueue(Focus::Move {
                            window,
                            monitor,
                            index,
                        });
                        Ok(json!({}))
                    } else {
                        Err("tiling is off")
                    }
                }
                _ => Err("unknown workspace"),
            }
        }
        ["command", "drawer", verb @ ("open" | "close")] => {
            if super::drawer::enabled() {
                enqueue(Focus::DrawerShow(*verb == "open"));
                Ok(json!({}))
            } else {
                Err("the drawer is off")
            }
        }
        ["command", "drawer", verb @ ("add" | "remove"), "--container-id", id] => {
            match snapshot.window(id) {
                Some(window) => {
                    enqueue(Focus::Drawer {
                        window,
                        add: *verb == "add",
                    });
                    Ok(json!({}))
                }
                None => Err("unknown window"),
            }
        }
        // GlazeWM's form, with the window `id` from `query monitors`.
        ["command", "focus", "--container-id", id] => match snapshot.window(id) {
            Some(h) => {
                focus(Focus::Window(h));
                Ok(json!({}))
            }
            None => Err("unknown window"),
        },
        ["command", "focus", flag] => {
            let cycle = match *flag {
                "--next-active-workspace-on-monitor" => Some((1, true)),
                "--prev-active-workspace-on-monitor" => Some((-1, true)),
                "--next-active-workspace" => Some((1, false)),
                "--prev-active-workspace" => Some((-1, false)),
                _ => None,
            };
            match cycle {
                Some((delta, on_monitor)) => {
                    focus(Focus::Cycle { delta, on_monitor });
                    Ok(json!({}))
                }
                None => Err("unsupported focus command"),
            }
        }
        // A layout name, `next` or `previous`: what the pipe's `layout` takes.
        ["command", "layout", layout, target @ ..]
            if super::config::layout_step(&[], "", layout).is_some() =>
        {
            let target = match target {
                [] => Ok(None),
                ["--workspace", name] => match snapshot.workspace(name) {
                    Some(Focus::Workspace { monitor, index }) => Ok(Some((monitor, index))),
                    _ => Err("unknown workspace"),
                },
                _ => Err("unsupported layout command"),
            };
            target.map(|target| {
                let layout = layout.to_string();
                enqueue(Focus::Layout { target, layout });
                json!({})
            })
        }
        ["command", "reserve", "--monitor", monitor, "--edge", edge, "--size", size] => {
            match snapshot.reservation(monitor, edge, size) {
                Some(reservation) => {
                    enqueue(Focus::Reserve(reservation));
                    Ok(json!({}))
                }
                None => Err("unsupported reservation"),
            }
        }
        // The same, with the strip also kept from maximized windows (`on`) or
        // not (`off`, what the short form does).
        ["command", "reserve", "--monitor", monitor, "--edge", edge, "--size", size, "--maximized", flag] =>
        {
            let maximized = match *flag {
                "on" | "true" => Some(true),
                "off" | "false" => Some(false),
                _ => None,
            };
            match (snapshot.reservation(monitor, edge, size), maximized) {
                (Some(reservation), Some(maximized)) => {
                    enqueue(Focus::Reserve(Reservation {
                        maximized,
                        ..reservation
                    }));
                    Ok(json!({}))
                }
                _ => Err("unsupported reservation"),
            }
        }
        // YASB sends these after every event even for a workspace-only widget.
        ["query", "binding-modes"] => Ok(json!({"bindingModes": []})),
        _ => Err("Astur supports workspace queries, subscriptions, focus and layout commands only"),
    };
    response(command, result)
}

type HeaderCheck = fn(&Request, Response) -> Result<Response, ErrorResponse>;
type Pending = MidHandshake<ServerHandshake<TcpStream, HeaderCheck>>;

// Qt's native QWebSocket sends no Origin by default. Browsers always do: reject
// them, including localhost pages, so visiting a site cannot control the WM.
#[allow(clippy::result_large_err)]
fn check_origin(request: &Request, response: Response) -> Result<Response, ErrorResponse> {
    if request.headers().contains_key("origin") {
        let mut denied = ErrorResponse::new(Some("Browser origins are not allowed".into()));
        *denied.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
        Err(denied)
    } else {
        Ok(response)
    }
}

enum Connection {
    Handshake(Pending),
    Open {
        socket: WebSocket<TcpStream>,
        subscribed: bool,
        /// `maximized_changed` asked for: what the client was last told, per monitor.
        max_seen: Option<Vec<(isize, bool)>>,
        revision: u64,
    },
}

struct Peer {
    connection: Option<Connection>,
    connected: Instant,
    reserved: Vec<Reservation>,
    /// Asked for `task_switcher` by name (`all` does not take Win+Tab).
    switcher: bool,
    /// Sent `command swipe_capture on`.
    capture: bool,
    /// Sent `command task_switcher claim`: Win+Tab is this client's alone.
    claim: bool,
}

fn handshake_result(
    result: Result<WebSocket<TcpStream>, HandshakeError<ServerHandshake<TcpStream, HeaderCheck>>>,
) -> Option<Connection> {
    match result {
        Ok(socket) => Some(Connection::Open {
            socket,
            subscribed: false,
            max_seen: None,
            revision: 0,
        }),
        Err(HandshakeError::Interrupted(pending)) => Some(Connection::Handshake(pending)),
        Err(HandshakeError::Failure(_)) => None,
    }
}

fn pending_io(result: Result<(), Error>) -> bool {
    match result {
        Ok(()) => true,
        Err(Error::Io(e)) => e.kind() == io::ErrorKind::WouldBlock,
        Err(_) => false,
    }
}

impl Peer {
    fn tick(
        &mut self,
        revision: u64,
        snapshot: &Snapshot,
        monitors: &Value,
        claimed: bool,
        enqueue: &mut impl FnMut(Focus),
    ) -> bool {
        let Some(connection) = self.connection.take() else {
            return false;
        };
        self.connection = match connection {
            Connection::Handshake(pending) => {
                if self.connected.elapsed() >= HANDSHAKE_TIMEOUT {
                    return false;
                }
                handshake_result(pending.handshake())
            }
            Connection::Open {
                mut socket,
                mut subscribed,
                mut max_seen,
                revision: old_revision,
            } => {
                let was_subscribed = subscribed;
                if !pending_io(socket.flush()) {
                    return false;
                }
                // Bounded work per peer: a chatty client cannot starve others.
                for _ in 0..16 {
                    match socket.read() {
                        Ok(Message::Text(text)) => {
                            let own = &mut self.reserved;
                            let words: Vec<&str> = text.split_whitespace().collect();
                            let reply = dispatch(
                                &text,
                                snapshot,
                                monitors,
                                &mut subscribed,
                                claimed,
                                &mut |f| match f {
                                    Focus::Reserve(r) => declare(own, r),
                                    other => enqueue(other),
                                },
                            );
                            // `maximized_changed` and `task_switcher` ride their own
                            // flags: asking only for them must not turn
                            // workspace_updated on.
                            match words.as_slice() {
                                ["sub", "-e", events @ ..] => {
                                    let maximized = events.contains(&"maximized_changed");
                                    let switcher = events.contains(&"task_switcher");
                                    if (maximized || switcher)
                                        && !events.contains(&"workspace_updated")
                                        && !events.contains(&"all")
                                    {
                                        subscribed = was_subscribed;
                                    }
                                    if maximized {
                                        max_seen = Some(
                                            snapshot
                                                .monitors
                                                .iter()
                                                .map(|m| (m.handle, m.maximized))
                                                .collect(),
                                        );
                                    }
                                    self.switcher |= switcher;
                                }
                                ["unsub", ..] => {
                                    max_seen = None;
                                    self.switcher = false;
                                }
                                ["command", "swipe_capture", "on"] => self.capture = true,
                                ["command", "swipe_capture", "off"] => self.capture = false,
                                ["command", "task_switcher", "claim"] => self.claim = true,
                                ["command", "task_switcher", "release"] => self.claim = false,
                                _ => {}
                            }
                            if !pending_io(socket.send(reply)) {
                                return false;
                            }
                        }
                        Ok(Message::Close(_)) => {
                            let _ = socket.flush();
                            return false;
                        }
                        Ok(Message::Ping(_) | Message::Pong(_)) => {}
                        Ok(_) => return false,
                        Err(Error::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => return false,
                    }
                }
                if was_subscribed && subscribed && revision != old_revision {
                    let event = Message::Text(json!({
                        "messageType": "event_subscription", "subscriptionId": "astur-workspaces",
                        "success": true, "error": null, "data": {"eventType": "workspace_updated"},
                    }).to_string().into());
                    if !pending_io(socket.send(event)) {
                        return false;
                    }
                }
                if let Some(seen) = max_seen.as_mut() {
                    for m in &snapshot.monitors {
                        let known = seen.iter_mut().find(|(h, _)| *h == m.handle);
                        let changed = match known {
                            Some(e) => std::mem::replace(&mut e.1, m.maximized) != m.maximized,
                            None => {
                                seen.push((m.handle, m.maximized));
                                m.maximized
                            }
                        };
                        if changed {
                            let event = Message::Text(
                                json!({
                                    "messageType": "event_subscription",
                                    "subscriptionId": "astur-workspaces",
                                    "success": true, "error": null,
                                    "data": {"eventType": "maximized_changed",
                                        "monitor": m.handle, "maximized": m.maximized},
                                })
                                .to_string()
                                .into(),
                            );
                            if !pending_io(socket.send(event)) {
                                return false;
                            }
                        }
                    }
                    seen.retain(|(h, _)| snapshot.monitors.iter().any(|m| m.handle == *h));
                }
                self.connection = Some(Connection::Open {
                    socket,
                    subscribed,
                    max_seen,
                    revision,
                });
                return true;
            }
        };
        self.connection.is_some()
    }
}

struct Server {
    listener: TcpListener,
    peers: Vec<Peer>,
    held: Held,
}

impl Server {
    fn bind(port: u16) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            peers: Vec::new(),
            held: Held::default(),
        })
    }

    fn tick(
        &mut self,
        revision: u64,
        snapshot: &Snapshot,
        monitors: &Value,
        mut enqueue: impl FnMut(Focus),
    ) {
        for _ in 0..MAX_CLIENTS {
            let Ok((stream, _)) = self.listener.accept() else {
                break;
            };
            if self.peers.len() >= MAX_CLIENTS || stream.set_nonblocking(true).is_err() {
                continue;
            }
            let _ = stream.set_nodelay(true);
            let config = WebSocketConfig::default()
                .read_buffer_size(4096)
                .write_buffer_size(0)
                .max_write_buffer_size(1024 * 1024)
                .max_message_size(Some(4096))
                .max_frame_size(Some(4096));
            let connection = handshake_result(accept_hdr_with_config(
                stream,
                check_origin as HeaderCheck,
                Some(config),
            ));
            if connection.is_some() {
                self.peers.push(Peer {
                    connection,
                    connected: Instant::now(),
                    reserved: Vec::new(),
                    switcher: false,
                    capture: false,
                    claim: false,
                });
            }
        }
        let (held, now) = (&mut self.held, Instant::now());
        let claimed = self.peers.iter().any(|p| p.switcher && p.claim);
        // A view that claimed the keys takes the swipes while it is on screen.
        let open = self
            .peers
            .iter()
            .any(|p| p.switcher && p.claim && p.capture);
        set_overview_open(open);
        let mut opens = Vec::new();
        self.peers.retain_mut(|p| {
            let alive = p.tick(revision, snapshot, monitors, claimed, &mut |f| match f {
                Focus::Overview {
                    toggle,
                    workspace,
                    panel,
                } => opens.push((toggle, workspace, panel)),
                other => enqueue(other),
            });
            if !alive {
                held.orphan(&p.reserved, now);
            }
            alive
        });
        for (toggle, workspace, panel) in opens {
            self.send_open(toggle, workspace.as_deref(), panel.as_ref());
        }
        let live: Vec<_> = self
            .peers
            .iter()
            .flat_map(|p| p.reserved.iter().copied())
            .collect();
        if let Some(all) = self.held.settle(&live, now) {
            enqueue(Focus::Reserved(all));
        }
    }
}

impl Server {
    /// Hand the hook's Win+Tab keys to the clients that asked; how many did.
    /// While one of them has claimed them it gets them alone, so two views do
    /// not open at once, the swipes up and down that open one included; the
    /// swipes sideways only while its view is up.
    fn send_switcher(&mut self, keys: &[Switcher]) -> usize {
        let claims = |p: &Peer| p.switcher && p.claim;
        let claimed = self.peers.iter().any(claims);
        let shown = self.peers.iter().any(|p| claims(p) && p.capture);
        self.peers.retain_mut(|p| {
            if !p.switcher {
                return true;
            }
            let Some(Connection::Open { socket, .. }) = p.connection.as_mut() else {
                return true;
            };
            let claim = p.claim;
            keys.iter()
                .filter(|key| {
                    let sideways = matches!(key, Switcher::Swipe(_));
                    claim || !if sideways { shown } else { claimed }
                })
                .all(|key| pending_io(socket.send(switcher_message(*key))))
        });
        self.peers.iter().filter(|p| p.switcher).count()
    }

    /// `command overview`, to the views that claimed Win+Tab alone.
    fn send_open(&mut self, toggle: bool, workspace: Option<&str>, panel: Option<&Anchor>) {
        let action = if toggle { "toggle" } else { "open" };
        let mut data =
            json!({"eventType": "task_switcher", "action": action, "workspace": workspace});
        if let Some(panel) = panel {
            data["size"] = "panel".into();
            data["anchor"] = json!(panel.button);
            data["bar"] = json!(panel.bar);
            data["edge"] = panel.edge.into();
        }
        let message = Message::Text(
            json!({
                "messageType": "event_subscription", "subscriptionId": "astur-workspaces",
                "success": true, "error": null, "data": data,
            })
            .to_string()
            .into(),
        );
        for p in self.peers.iter_mut().filter(|p| p.switcher && p.claim) {
            if let Some(Connection::Open { socket, .. }) = p.connection.as_mut() {
                // A dead connection is dropped at its next tick.
                let _ = pending_io(socket.send(message.clone()));
            }
        }
    }

    /// Swipes are taken only while a client asks and another, or the same,
    /// listens: never swallowed with nobody to hand them to.
    fn captures_swipes(&self) -> bool {
        self.peers.iter().any(|p| p.capture) && self.peers.iter().any(|p| p.switcher)
    }
}

/// Drop the server and its clients, and what they reserved, without grace:
/// nobody can come back to it.
fn close(server: &mut Option<Server>) {
    SWITCHER_LISTENERS.store(0, Ordering::Relaxed);
    SWIPE_CAPTURED.store(false, Ordering::Relaxed);
    set_overview_open(false);
    if server.take().is_some_and(|s| !s.held.applied.is_empty()) {
        super::push_cmd(Cmd::YasbFocus(Focus::Reserved(Vec::new())));
    }
}

pub(super) fn worker() {
    let mut server: Option<Server> = None;
    let mut bound_port = 0;
    let mut cached_revision = 0;
    let mut monitors = json!({"monitors": []});
    let mut held = HeldKeys::default();
    let mut failed_port = None;
    loop {
        let (port, revision, snapshot) = {
            let mut state = STATE.0.lock().unwrap();
            if state.port == 0 {
                if server.is_some() {
                    drop(state);
                    close(&mut server); // Listener and clients, on hot disable.
                    continue;
                }
                bound_port = 0;
                state = STATE.1.wait_while(state, |s| s.port == 0).unwrap();
            }
            (state.port, state.revision, Arc::clone(&state.snapshot))
        };
        if bound_port != port {
            close(&mut server);
            bound_port = 0;
            match Server::bind(port) {
                Ok(new) => {
                    server = Some(new);
                    bound_port = port;
                    failed_port = None;
                }
                Err(error) => {
                    if failed_port != Some(port) {
                        if super::log_on(super::LOG_ERROR) {
                            super::log_push(
                                super::LOG_ERROR,
                                &format!("YASB cannot bind 127.0.0.1:{port}: {error}"),
                            );
                        }
                        failed_port = Some(port);
                    }
                    let state = STATE.0.lock().unwrap();
                    let _ = STATE
                        .1
                        .wait_timeout_while(state, Duration::from_secs(2), |s| s.port == port);
                    continue;
                }
            }
        }
        if revision != cached_revision {
            monitors = snapshot.monitors_json();
            cached_revision = revision;
        }
        if let Some(server) = server.as_mut() {
            server.tick(revision, &snapshot, &monitors, |focus| {
                super::push_cmd(Cmd::YasbFocus(focus))
            });
            let keys = std::mem::take(&mut *SWITCHER_KEYS.lock().unwrap());
            let drawer_open = super::drawer::OPEN.load(Ordering::Relaxed);
            let (keys, close) = held.pass(keys, drawer_open, Instant::now());
            if close {
                super::push_cmd(Cmd::DrawerDismiss);
            }
            SWITCHER_LISTENERS.store(server.send_switcher(&keys), Ordering::Relaxed);
            let captured = server.captures_swipes();
            // The view and the drawer never show together.
            if !SWIPE_CAPTURED.swap(captured, Ordering::Relaxed) && captured {
                super::push_cmd(Cmd::DrawerClose);
            }
        }
        let state = STATE.0.lock().unwrap();
        // Model changes wake immediately. The short timeout services sockets;
        // no manager polling, processes spawned, or socket work on input paths.
        let wait = if server.as_ref().is_some_and(|s| s.peers.is_empty()) {
            Duration::from_millis(100)
        } else {
            IO_TICK
        };
        let _ = STATE
            .1
            .wait_timeout_while(state, wait, |s| s.revision == revision);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use tungstenite::client::IntoClientRequest;

    fn manager(per_monitor: bool) -> Manager {
        let mut mgr = Manager {
            monitors: (0..2)
                .map(|i| super::super::Monitor::new(0x1000 + i, super::super::RECT::default(), 3))
                .collect(),
            primary: 1,
            focused_mon: 1,
            tiling: true,
            cfg: super::super::Config::defaults(),
            pending_launch_mon: 0,
            natural: Default::default(),
            reserved: Vec::new(),
            drawer: Default::default(),
        };
        mgr.cfg.per_monitor = per_monitor;
        mgr.cfg.workspace_names = vec!["Code \"main\"".into(), "Chat".into()];
        mgr.monitors[1].active = 1;
        mgr.monitors[1].workspaces[1].windows = vec![123, 456];
        mgr.monitors[1].workspaces[1].floating = vec![456];
        mgr
    }

    #[test]
    fn win_tab_waits_for_the_drawer_to_leave() {
        let press = Switcher::Press {
            shift: false,
            first: true,
            repeat: false,
        };
        let now = Instant::now();
        let mut held = HeldKeys::default();
        assert_eq!(held.pass(vec![press], false, now), (vec![press], false));
        assert_eq!(held.pass(vec![press], true, now), (vec![], true));
        assert_eq!(
            held.pass(vec![Switcher::Release], true, now),
            (vec![], false)
        );
        assert_eq!(
            held.pass(vec![], false, now),
            (vec![press, Switcher::Release], false)
        );
        // Still sliding once its head start is over: the view opens anyway.
        assert_eq!(held.pass(vec![press], true, now), (vec![], true));
        assert_eq!(held.pass(vec![], true, now + HOLD), (vec![press], false));
    }

    #[test]
    fn model_matches_yasb_names_handles_occupancy_and_focus() {
        let mut mgr = manager(true);
        let state = Snapshot::from_manager(&mgr);
        let data = state.monitors_json();
        let monitors = data["monitors"].as_array().unwrap();
        let first = &monitors[0]["children"][0];
        let second = &monitors[1]["children"][0];
        assert_ne!(
            first["name"], second["name"],
            "YASB uses globally unique keys"
        );
        assert_eq!(first["displayName"], "Code \"main\"");
        assert_eq!(first["displayName"], second["displayName"]);
        assert_eq!(monitors[1]["handle"], 0x1001);
        let focused = &monitors[1]["children"][1];
        assert_eq!(focused["hasFocus"], true);
        assert_eq!(focused["isDisplayed"], true);
        assert_eq!(focused["children"].as_array().unwrap().len(), 2);
        assert_eq!(focused["children"][0]["handle"], 123);
        assert_eq!(focused["children"][1]["state"]["type"], "floating");
        assert_eq!(
            state.workspace(focused["name"].as_str().unwrap()),
            Some(Focus::Workspace {
                monitor: 0x1001,
                index: 1
            })
        );
        assert!(state.matches(&mgr));
        mgr.monitors[1].workspaces[1].windows.pop();
        assert!(!state.matches(&mgr));
        let shared = Snapshot::from_manager(&manager(false));
        assert_eq!(shared.name(1, 0), "1", "primary owns workspace 1");
        assert_eq!(shared.name(0, 0), "2");
        assert_eq!(shared.name(1, 1), "3");
        assert_eq!(cycle_target(&manager(false), 1, 1, false), Some((0, 1)));
        assert_eq!(cycle_target(&manager(false), 1, -1, false), Some((0, 0)));
        assert_eq!(cycle_target(&manager(true), 0, -1, true), Some((0, 2)));
        assert_eq!(cycle_target(&manager(true), 1, 1, true), Some((1, 2)));
    }

    #[test]
    fn commands_are_strict_and_only_enqueue_workspace_actions() {
        let state = Snapshot::from_manager(&manager(false));
        let monitors = state.monitors_json();
        let mut subscribed = false;
        let mut commands = Vec::new();
        for bad in [
            "command focus --workspace 0",
            "command focus --workspace 999",
            "command focus --workspace 1 extra",
            "command shell calc.exe",
            "launch calc.exe",
            "command toggle-tiling-direction",
            "sub -e unsupported",
            "query monitors extra",
        ] {
            let reply = dispatch(bad, &state, &monitors, &mut subscribed, false, &mut |f| {
                commands.push(f)
            });
            let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
            assert_eq!(reply["success"], false, "{bad}");
        }
        assert!(commands.is_empty());
        assert!(!subscribed);
        for command in [
            "command focus --workspace 1",
            "command focus --next-active-workspace-on-monitor",
            "command focus --prev-active-workspace",
        ] {
            let reply = dispatch(
                command,
                &state,
                &monitors,
                &mut subscribed,
                false,
                &mut |f| commands.push(f),
            );
            let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
            assert_eq!(reply["success"], true);
        }
        assert_eq!(
            commands,
            vec![
                Focus::Workspace {
                    monitor: 0x1001,
                    index: 0
                },
                Focus::Cycle {
                    delta: 1,
                    on_monitor: true
                },
                Focus::Cycle {
                    delta: -1,
                    on_monitor: false
                }
            ]
        );
        // YASB 3's GlazewmWorkspaceList line, word for word.
        let yasb3 = "sub -e workspace_activated workspace_deactivated workspace_updated focus_changed focused_container_moved window_managed window_unmanaged monitor_added monitor_removed monitor_updated user_config_changed";
        let reply = dispatch(yasb3, &state, &monitors, &mut subscribed, false, &mut |f| {
            commands.push(f)
        });
        let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
        assert_eq!(reply["success"], true);
        assert!(subscribed);
    }

    #[test]
    fn windows_are_described_on_query_and_focused_by_id() {
        let mut mgr = manager(false);
        mgr.monitors[1].workspaces[1].focused = 456;
        let state = Snapshot::from_manager(&mgr);
        let data = describe_windows(&state.monitors_json(), &[456, 999, 123], |h| {
            let frame = (h == 123).then_some([1, 2, 3, 4]);
            (format!("t{h}"), "c".to_string(), "p".to_string(), frame)
        });
        let windows = &data["monitors"][1]["children"][1]["children"];
        assert_eq!(windows[0]["title"], "t123");
        assert_eq!(windows[0]["processName"], "p");
        assert_eq!(windows[0]["className"], "c");
        assert_eq!(windows[0]["focusOrder"], 2);
        assert_eq!(windows[0]["hasFocus"], false);
        assert_eq!(windows[1]["focusOrder"], 0);
        assert_eq!(windows[1]["hasFocus"], true);
        assert_eq!(data["window_focus"], true);
        // No tile (fake handles are not windows): the live frame, or null.
        assert_eq!(windows[0]["rect"], rect_json([1, 2, 3, 4]));
        assert_eq!(windows[1]["rect"], Value::Null);
        // A tile wins over the live frame.
        let mut tiled = Snapshot::from_manager(&mgr);
        tiled.monitors[1].workspaces[1].tiles = vec![(123, [9, 8, 7, 6])];
        let data = describe_windows(&tiled.monitors_json(), &[], |_| {
            (
                String::new(),
                String::new(),
                String::new(),
                Some([1, 2, 3, 4]),
            )
        });
        let windows = &data["monitors"][1]["children"][1]["children"];
        assert_eq!(windows[0]["rect"], rect_json([9, 8, 7, 6]));
        assert_eq!(windows[1]["rect"], rect_json([1, 2, 3, 4]));
        let monitors = state.monitors_json();
        let mut commands = Vec::new();
        for (id, ok) in [("window-456", true), ("window-999", false), ("456", false)] {
            let command = format!("command focus --container-id {id}");
            let reply = dispatch(&command, &state, &monitors, &mut false, false, &mut |f| {
                commands.push(f)
            });
            let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
            assert_eq!(reply["success"], ok, "{id}");
        }
        assert_eq!(commands, vec![Focus::Window(456)]);
    }

    #[test]
    fn task_switcher_keys_reach_only_clients_that_asked() {
        let mut server = Server::bind(0).unwrap();
        let port = server.listener.local_addr().unwrap().port();
        let client = std::thread::spawn(move || {
            let (mut socket, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}")).unwrap();
            socket.send(Message::text("sub -e task_switcher")).unwrap();
            let reply: Value =
                serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(reply["success"], true);
            let mut events = Vec::new();
            for _ in 0..3 {
                let event: Value =
                    serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
                events.push(event["data"].clone());
            }
            events
        });
        let snapshot = Snapshot::from_manager(&manager(false));
        let monitors = snapshot.monitors_json();
        let start = Instant::now();
        while server.send_switcher(&[]) == 0 {
            assert!(start.elapsed() < Duration::from_secs(5), "never subscribed");
            server.tick(1, &snapshot, &monitors, |_| {});
            std::thread::sleep(Duration::from_millis(2));
        }
        server.send_switcher(&[
            Switcher::Press {
                shift: true,
                first: true,
                repeat: false,
            },
            Switcher::Release,
            Switcher::Cancel,
        ]);
        let events = client.join().unwrap();
        assert_eq!(events[0]["eventType"], "task_switcher");
        assert_eq!(events[0]["action"], "press");
        assert_eq!(events[0]["shift"], true);
        assert_eq!(events[0]["first"], true);
        assert_eq!(events[1]["action"], "release");
        assert_eq!(events[2]["action"], "cancel");
    }

    #[test]
    fn the_drawer_is_listed_while_it_is_closed() {
        let mut state = Snapshot::from_manager(&manager(false));
        state.drawer = DrawerState {
            monitor: 0,
            windows: vec![77],
            apps: String::new(),
        };
        let data = describe_windows(&state.monitors_json(), &[5, 77], |_| {
            ("Notes".into(), "Edit".into(), "notepad".into(), None)
        });
        let drawer = &data["drawer_state"];
        assert_eq!(drawer["open"], false);
        assert!(drawer["monitor"].is_null());
        assert_eq!(drawer["windows"][0]["id"], "window-77");
        assert_eq!(drawer["windows"][0]["processName"], "notepad");
        assert_eq!(drawer["windows"][0]["focusOrder"], 1);
    }

    #[test]
    fn the_overview_command_needs_a_claimant_and_knows_its_workspaces() {
        let state = Snapshot::from_manager(&manager(false));
        let monitors = state.monitors_json();
        let send = |command: &str, claimed| {
            let mut commands = Vec::new();
            let reply = dispatch(command, &state, &monitors, &mut false, claimed, &mut |f| {
                commands.push(f)
            });
            let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
            (reply["error"].as_str().map(str::to_string), commands.len())
        };
        assert_eq!(send("command overview open", true), (None, 1));
        assert_eq!(
            send("command overview toggle --workspace 1", true),
            (None, 1)
        );
        let off = Some("the overview is off".to_string());
        assert_eq!(send("command overview toggle", false), (off, 0));
        assert_eq!(send("command overview open --workspace 999", true).1, 0);
        assert_eq!(send("command overview open now", true).1, 0);
        let panel = "command overview toggle --anchor -1920,8,40,40 --edge bottom --size panel";
        assert_eq!(send(panel, true), (None, 1));
        let lacking = Some("missing anchor".to_string());
        assert_eq!(
            send("command overview open --size panel", true),
            (lacking, 0)
        );
        assert_eq!(send("command overview open --anchor 1,2,3", true).1, 0);
        let (_, anchor) = overview_options(&["--anchor", "1,2,3,4"]).unwrap();
        assert_eq!(anchor.unwrap().edge, "top");
        let full = overview_options(&["--anchor", "1,2,3,4", "--size", "full"]).unwrap();
        assert_eq!(full.1, None);
        assert_eq!(
            send("command focus --workspace 1 --instant --keep-cursor", false),
            (None, 1)
        );
        assert!(
            send("command focus --workspace 1 --instant --instant", false)
                .0
                .is_some()
        );
    }

    #[test]
    fn a_claimed_win_tab_goes_to_the_claimant_alone_until_it_leaves() {
        let mut server = Server::bind(0).unwrap();
        let port = server.listener.local_addr().unwrap().port();
        let (ready, ran) = mpsc::channel::<()>();
        let client = move |claim: bool, ready: mpsc::Sender<()>| {
            std::thread::spawn(move || {
                let (mut socket, _) =
                    tungstenite::connect(format!("ws://127.0.0.1:{port}")).unwrap();
                let mut say = |command: &str| {
                    socket.send(Message::text(command)).unwrap();
                    let reply = socket.read().unwrap();
                    let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
                    assert_eq!(reply["success"], true, "{command}");
                };
                if claim {
                    say("command task_switcher claim");
                }
                say("sub -e task_switcher");
                ready.send(()).unwrap();
                let event = socket.read().unwrap();
                let event: Value = serde_json::from_str(event.to_text().unwrap()).unwrap();
                event["data"]["action"].as_str().unwrap().to_string()
            })
        };
        let snapshot = Snapshot::from_manager(&manager(false));
        let monitors = snapshot.monitors_json();
        let start = Instant::now();
        let pump = |server: &mut Server| {
            assert!(start.elapsed() < Duration::from_secs(10), "stuck");
            server.tick(1, &snapshot, &monitors, |_| {});
            std::thread::sleep(Duration::from_millis(2));
        };
        let bar = client(false, ready.clone());
        let view = client(true, ready);
        let mut subscribed = 0;
        while subscribed < 2 {
            pump(&mut server);
            subscribed += ran.try_iter().count();
        }
        server.send_switcher(&[Switcher::SwipeVertical(1)]);
        assert_eq!(view.join().unwrap(), "swipe_down");
        // The claimant gone, the bar has Win+Tab again: its first event.
        while server.peers.len() > 1 {
            pump(&mut server);
        }
        server.send_switcher(&[Switcher::Cancel]);
        assert_eq!(bar.join().unwrap(), "cancel");
    }

    #[test]
    fn a_captured_swipe_goes_to_the_client_until_it_lets_go_or_leaves() {
        use super::super::touchpad::Event;
        let mut server = Server::bind(0).unwrap();
        let port = server.listener.local_addr().unwrap().port();
        let (step, steps) = mpsc::channel::<()>();
        let (done, replies) = mpsc::channel::<Value>();
        let client = std::thread::spawn(move || {
            let (mut socket, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}")).unwrap();
            for command in [
                "sub -e task_switcher",
                "command swipe_capture on",
                "command swipe_capture off",
                "command swipe_capture on",
            ] {
                socket.send(Message::text(command)).unwrap();
                let reply = socket.read().unwrap();
                done.send(serde_json::from_str(reply.to_text().unwrap()).unwrap())
                    .unwrap();
                steps.recv().unwrap();
            }
            for _ in 0..4 {
                let event = socket.read().unwrap();
                done.send(serde_json::from_str(event.to_text().unwrap()).unwrap())
                    .unwrap();
            }
            // Gone without "off", as a crashed bar.
        });
        let snapshot = Snapshot::from_manager(&manager(false));
        let monitors = snapshot.monitors_json();
        let wait = |server: &mut Server| {
            let start = Instant::now();
            loop {
                if let Ok(reply) = replies.try_recv() {
                    return reply;
                }
                assert!(start.elapsed() < Duration::from_secs(5), "no reply");
                server.tick(1, &snapshot, &monitors, |_| {});
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        for captured in [false, true, false, true] {
            assert_eq!(wait(&mut server)["success"], true);
            assert_eq!(server.captures_swipes(), captured);
            if step.send(()).is_err() {
                panic!("client gone");
            }
        }
        server.send_switcher(&[Switcher::Swipe(-1), Switcher::SwipeVertical(1)]);
        server.send_switcher(&[Switcher::SwipeProgress(-1, 42), Switcher::SwipeCancel(-1)]);
        let event = wait(&mut server);
        assert_eq!(event["data"]["eventType"], "task_switcher");
        assert_eq!(event["data"]["action"], "swipe");
        assert_eq!(event["data"]["direction"], -1);
        assert_eq!(wait(&mut server)["data"]["action"], "swipe_down");
        let moved = wait(&mut server);
        assert_eq!(moved["data"]["action"], "swipe_progress");
        assert_eq!(moved["data"]["direction"], "up");
        assert_eq!(moved["data"]["progress"], 0.42);
        assert_eq!(wait(&mut server)["data"]["action"], "swipe_cancel");
        client.join().unwrap();
        let start = Instant::now();
        while server.captures_swipes() {
            assert!(start.elapsed() < Duration::from_secs(5), "still captured");
            server.tick(1, &snapshot, &monitors, |_| {});
            std::thread::sleep(Duration::from_millis(2));
        }

        // The swipe's end follows its start, whatever changes between.
        SWIPE_CAPTURED.store(false, Ordering::Relaxed);
        assert!(!take_swipe(&Event::Start(1)));
        SWIPE_CAPTURED.store(true, Ordering::Relaxed);
        assert!(!take_swipe(&Event::End(true)));
        assert!(take_swipe(&Event::Start(1)));
        SWIPE_CAPTURED.store(false, Ordering::Relaxed);
        assert!(take_swipe(&Event::End(false)));
    }

    #[test]
    fn a_move_command_names_a_window_and_a_workspace() {
        let mut mgr = manager(false);
        let send = |mgr: &Manager, command: &str| {
            let state = Snapshot::from_manager(mgr);
            let monitors = state.monitors_json();
            assert_eq!(monitors["window_move"], true);
            let mut commands = Vec::new();
            let reply = dispatch(command, &state, &monitors, &mut false, false, &mut |f| {
                commands.push(f)
            });
            let reply: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
            (reply["error"].as_str().map(str::to_string), commands)
        };
        let ok = "command move --container-id window-123 --workspace 1";
        assert_eq!(
            send(&mgr, ok),
            (
                None,
                vec![Focus::Move {
                    window: 123,
                    monitor: 0x1001,
                    index: 0
                }]
            )
        );
        for (command, error) in [
            (
                "command move --container-id window-9 --workspace 1",
                "unknown window",
            ),
            (
                "command move --container-id window-123 --workspace 99",
                "unknown workspace",
            ),
        ] {
            assert_eq!(send(&mgr, command), (Some(error.into()), vec![]));
        }
        mgr.tiling = false;
        assert_eq!(send(&mgr, ok), (Some("tiling is off".into()), vec![]));
    }

    #[test]
    fn each_workspace_carries_its_wallpaper_and_a_change_publishes() {
        let mut mgr = manager(false);
        mgr.cfg.workspace_wallpapers = vec![r"C:\a.jpg".into(), "".into()];
        let state = Snapshot::from_manager(&mgr);
        let data = state.monitors_json();
        // Primary is monitor 1: it owns workspaces 1, 3, 5.
        let primary = &data["monitors"][1]["children"];
        assert_eq!(primary[0]["wallpaper"], r"C:\a.jpg");
        assert_eq!(primary[1]["wallpaper"], Value::Null, "past the list");
        assert_eq!(
            data["monitors"][0]["children"][0]["wallpaper"],
            Value::Null,
            "blank"
        );
        assert!(state.matches(&mgr));
        mgr.cfg.workspace_wallpapers[1] = r"C:\b.jpg".into();
        assert!(!state.matches(&mgr));
    }

    #[test]
    fn layout_commands_take_a_direction_and_an_optional_workspace() {
        let state = Snapshot::from_manager(&manager(false));
        let monitors = state.monitors_json();
        let mut commands = Vec::new();
        let mut send = |command: &str| {
            let reply = dispatch(command, &state, &monitors, &mut false, false, &mut |f| {
                commands.push(f)
            });
            serde_json::from_str::<Value>(reply.to_text().unwrap()).unwrap()["success"] == true
        };
        for bad in [
            "command layout",
            "command layout nope",
            "command layout next --workspace",
            "command layout next --workspace 999",
            "command layout next --workspace 1 extra",
            "command layout next 1",
        ] {
            assert!(!send(bad), "{bad}");
        }
        assert!(send("command layout next"));
        assert!(send("command layout previous --workspace 1"));
        assert!(send("command layout mosaic --workspace 1"));
        assert_eq!(
            commands,
            vec![
                Focus::Layout {
                    target: None,
                    layout: "next".into()
                },
                Focus::Layout {
                    target: Some((0x1001, 0)),
                    layout: "previous".into()
                },
                Focus::Layout {
                    target: Some((0x1001, 0)),
                    layout: "mosaic".into()
                }
            ]
        );
    }

    #[test]
    fn a_layout_command_changes_its_workspace_and_leaves_the_focus() {
        let mut mgr = manager(false);
        mgr.cfg.yasb_enabled = true;
        mgr.cfg.layout_cycle = vec!["mosaic".into(), "grid".into()];
        let before = Snapshot::from_manager(&mgr);
        let (focused, active) = (mgr.focused_mon, mgr.monitors[0].active);
        let hidden = (active + 1) % mgr.monitors[0].workspaces.len();
        let monitor = mgr.monitors[0].hmon;
        let target = Some((monitor, hidden));
        let send = |mgr: &mut Manager, layout: &str| {
            let layout = layout.to_string();
            unsafe { focus_workspace(mgr, Focus::Layout { target, layout }) };
        };
        send(&mut mgr, "next");
        assert_eq!(mgr.layout(0, hidden), "mosaic");
        send(&mut mgr, "previous");
        assert_eq!(mgr.layout(0, hidden), "grid");
        send(&mut mgr, "columns");
        assert_eq!(mgr.layout(0, hidden), "columns", "named: even if skipped");
        assert_eq!((mgr.focused_mon, mgr.monitors[0].active), (focused, active));
        assert_eq!(mgr.layout(0, active), "dwindle", "only the target");
        assert!(!before.matches(&mgr), "published: workspace_updated");
    }

    fn screens() -> Manager {
        let mut mgr = manager(false);
        for (i, m) in mgr.monitors.iter_mut().enumerate() {
            let left = i as i32 * 2000;
            let full = super::super::RECT {
                left,
                top: 0,
                right: left + 2000,
                bottom: 1000,
            };
            (m.full, m.base_work, m.work_area) = (full, full, full);
        }
        mgr.cfg.status_bar = super::super::config::StatusBar::from_name("yasb");
        mgr
    }

    fn bar(edge: usize, size: i32) -> Reservation {
        Reservation {
            monitor: 0x1001,
            edge,
            size,
            maximized: false,
        }
    }

    #[test]
    fn reserve_commands_name_a_monitor_an_edge_and_a_size() {
        let state = Snapshot::from_manager(&screens());
        let monitors = state.monitors_json();
        assert_eq!(
            monitors["reserve_edges"],
            json!(["top", "right", "bottom", "left"])
        );
        let mut commands = Vec::new();
        let mut send = |command: &str| {
            let reply = dispatch(command, &state, &monitors, &mut false, false, &mut |f| {
                commands.push(f)
            });
            serde_json::from_str::<Value>(reply.to_text().unwrap()).unwrap()["success"] == true
        };
        for bad in [
            "command reserve",
            "command reserve --monitor 4097 --edge bottom",
            "command reserve --monitor 9 --edge bottom --size 100",
            "command reserve --monitor 4097 --edge middle --size 100",
            "command reserve --monitor 4097 --edge bottom --size -1",
            "command reserve --monitor 4097 --edge bottom --size 501",
            "command reserve --monitor 4097 --edge left --size 1001",
            "command reserve --monitor 4097 --edge bottom --size 100 extra",
        ] {
            assert!(!send(bad), "{bad}");
        }
        assert!(send(
            "command reserve --monitor 4097 --edge bottom --size 106"
        ));
        assert!(send("command reserve --monitor 4097 --edge left --size 0"));
        assert_eq!(
            commands,
            vec![Focus::Reserve(bar(2, 106)), Focus::Reserve(bar(3, 0))]
        );
    }

    #[test]
    fn a_lost_reservation_is_held_for_the_widget_to_come_back() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let grace = RELEASE_GRACE.as_millis() as u64;
        let mut held = Held::default();
        assert_eq!(held.settle(&[], at(0)), None, "nothing to say");
        let mine = [bar(2, 106)];
        assert_eq!(held.settle(&mine, at(0)), Some(mine.to_vec()));
        assert_eq!(held.settle(&mine, at(1)), None, "unchanged");
        // The widget goes and comes back in time: nothing moves.
        held.orphan(&mine, at(10));
        assert_eq!(held.settle(&[], at(11)), None);
        assert_eq!(held.settle(&mine, at(2000)), None);
        // It goes for good.
        held.orphan(&mine, at(3000));
        assert_eq!(held.settle(&[], at(2999 + grace)), None);
        assert_eq!(held.settle(&[], at(3000 + grace)), Some(vec![]));
        // Coming back with another size, or releasing, applies at once.
        held.settle(&mine, at(0));
        held.orphan(&mine, at(0));
        assert_eq!(held.settle(&[bar(2, 80)], at(1)), Some(vec![bar(2, 80)]));
        held.orphan(&[bar(2, 80)], at(2));
        assert_eq!(held.settle(&[bar(2, 0)], at(3)), Some(vec![]));
        // Two clients on one edge: the larger strip; other edges are separate.
        assert_eq!(
            held.settle(&[bar(2, 50), bar(0, 20), bar(2, 70)], at(4)),
            Some(vec![bar(0, 20), bar(2, 70)])
        );
    }

    #[test]
    fn a_reservation_shrinks_the_tiling_area_from_the_screen_edge() {
        let mut mgr = screens();
        // A Windows taskbar or an appbar already holds 40 px at the bottom.
        mgr.monitors[1].base_work.bottom = 960;
        let reserved = [bar(2, 106), bar(3, 30)];
        unsafe { super::super::reserve_bar(&mut mgr.monitors, &mgr.cfg, &reserved) };
        let m = &mgr.monitors[1];
        assert_eq!(
            (
                m.work_area.left,
                m.work_area.top,
                m.work_area.right,
                m.work_area.bottom
            ),
            (2030, 0, 4000, 894),
            "measured from the screen, not added to the taskbar"
        );
        assert_eq!((m.unreserved.left, m.unreserved.bottom), (2000, 960));
        assert_eq!(mgr.monitors[0].work_area.bottom, 1000, "that screen only");
        // A smaller strip than what Windows already keeps changes nothing.
        unsafe { super::super::reserve_bar(&mut mgr.monitors, &mgr.cfg, &[bar(2, 20)]) };
        assert_eq!(mgr.monitors[1].work_area.bottom, 960);
        // With the workspace server off there is no client to hold it.
        mgr.cfg.status_bar = super::super::config::StatusBar::from_name("none");
        assert!(!mgr.cfg.workspace_server());
        unsafe { super::super::reserve_bar(&mut mgr.monitors, &mgr.cfg, &reserved) };
        assert_eq!(mgr.monitors[1].work_area.bottom, 960);
    }

    #[test]
    fn a_switch_slides_the_whole_area_when_a_window_covers_the_bar() {
        let mut mgr = screens();
        unsafe { super::super::reserve_bar(&mut mgr.monitors, &mgr.cfg, &[bar(2, 106)]) };
        let m = &mgr.monitors[1];
        assert_eq!(
            super::super::slide_area(m, false, false).bottom,
            894,
            "bar stays"
        );
        assert_eq!(
            super::super::slide_area(m, true, false).bottom,
            1000,
            "maximized"
        );
    }

    #[test]
    fn a_wheel_over_a_reserved_strip_is_a_wheel_over_a_bar() {
        use super::super::{resv_publish, strip_rect, wheel_over_bar, POINT, RECT};
        let mgr = screens();
        let full = mgr.monitors[1].full; // 2000..4000 x 0..1000
        let rect = |edge, size| strip_rect(full, &bar(edge, size));
        let r = |l, t, rt, b| RECT {
            left: l,
            top: t,
            right: rt,
            bottom: b,
        };
        assert_eq!(rect(0, 53), r(2000, 0, 4000, 53));
        assert_eq!(rect(2, 53), r(2000, 947, 4000, 1000));
        assert_eq!(rect(1, 30), r(3970, 0, 4000, 1000));
        assert_eq!(rect(3, 30), r(2000, 0, 2030, 1000));

        let at = |x, y| POINT { x, y };
        resv_publish(&mgr.monitors, &[bar(0, 53)]);
        assert!(wheel_over_bar(at(3000, 10)), "on the bar");
        assert!(wheel_over_bar(at(2000, 52)), "its first pixels");
        assert!(!wheel_over_bar(at(3000, 53)), "just below it");
        assert!(!wheel_over_bar(at(500, 10)), "another screen");
        // Released, and a strip of an unknown monitor, hold nothing.
        resv_publish(&mgr.monitors, &[bar(0, 0)]);
        assert!(!wheel_over_bar(at(3000, 10)));
        let unknown = Reservation {
            monitor: 99,
            ..bar(0, 53)
        };
        resv_publish(&mgr.monitors, &[unknown]);
        assert!(!wheel_over_bar(at(3000, 10)));
    }

    #[test]
    fn a_maximized_strip_stops_maximized_windows_and_their_slide() {
        let mut mgr = screens();
        mgr.monitors[1].base_work.bottom = 960; // the taskbar's 40 px
        let held = Reservation {
            maximized: true,
            ..bar(2, 106)
        };
        let other = Reservation {
            maximized: false,
            ..bar(3, 30)
        };
        unsafe { super::super::reserve_bar(&mut mgr.monitors, &mgr.cfg, &[held, other]) };
        let m = &mgr.monitors[1];
        // Only the flagged strip, measured from the screen like the tiling one.
        assert_eq!((m.max_win.left, m.max_win.bottom), (2000, 894));
        assert_eq!(super::super::slide_area(m, true, false).bottom, 894);
        assert_eq!(super::super::slide_area(m, false, false).bottom, 894);
        assert_eq!(m.work_area.left, 2030, "tiles still keep both");
        // Without the flag nothing changes for maximized windows.
        unsafe { super::super::reserve_bar(&mut mgr.monitors, &mgr.cfg, &[bar(2, 106)]) };
        let m = &mgr.monitors[1];
        assert_eq!(
            m.max_win.bottom, 960,
            "the taskbar's area, as Windows has it"
        );
        assert_eq!(super::super::slide_area(m, true, false).bottom, 960);
    }

    #[test]
    fn a_maximized_window_is_moved_by_how_far_its_frame_is_off() {
        use super::super::{maximized_fit, RECT};
        let r = |l, t, rt, b| RECT {
            left: l,
            top: t,
            right: rt,
            bottom: b,
        };
        // Windows maximizes a frame onto the work area, borders 8 px outside.
        let frame = r(0, 0, 1920, 1040);
        let rect = r(-8, -8, 1928, 1048);
        assert_eq!(
            maximized_fit(rect, frame, frame, false),
            None,
            "already there"
        );
        assert_eq!(
            maximized_fit(rect, frame, r(0, 53, 1920, 1040), false),
            Some(r(-8, 45, 1928, 1048)),
            "top strip: the borders stay outside the area"
        );
        assert_eq!(
            maximized_fit(r(-8, 45, 1928, 1048), r(0, 53, 1920, 1040), frame, false),
            Some(rect),
            "released: back to where Windows had it"
        );
    }

    #[test]
    fn a_chromium_window_puts_the_top_of_its_rect_on_the_strip() {
        use super::super::{maximized_fit, paints_its_top_border, RECT};
        let r = |l, t, rt, b| RECT {
            left: l,
            top: t,
            right: rt,
            bottom: b,
        };
        assert!(
            paints_its_top_border("Chrome_WidgetWin_1", 40),
            "native caption"
        );
        assert!(
            !paints_its_top_border("Chrome_WidgetWin_1", 0),
            "own title bar (VS Code): its border is plain"
        );
        assert!(!paints_its_top_border("MozillaWindowClass", 40));
        assert!(!paints_its_top_border("CabinetWClass", 40));
        // OpenBot as measured at 175 %: 12 px of border around a frame that
        // Astur put on a 93 px strip.
        let area = r(0, 93, 3120, 2080);
        let rect = r(-12, 81, 3132, 2092);
        let frame = r(0, 93, 3120, 2080);
        assert_eq!(
            maximized_fit(rect, frame, area, true),
            Some(r(-12, 93, 3132, 2092)),
            "the top of the rect goes to 93; the bottom stays offscreen"
        );
        // Placed: the frame is now 12 px lower, and nothing moves again.
        let (rect, frame) = (r(-12, 93, 3132, 2092), r(0, 105, 3120, 2080));
        assert_eq!(maximized_fit(rect, frame, area, true), None, "stable");
        // The strip released: the frame goes back on the area, the border off
        // the screen, as Windows had it.
        let screen = r(0, 0, 3120, 2080);
        assert_eq!(
            maximized_fit(rect, frame, screen, false),
            Some(r(-12, -12, 3132, 2092))
        );
    }

    #[test]
    fn reserve_takes_a_maximized_flag_and_the_list_merges_it() {
        let state = Snapshot::from_manager(&screens());
        let monitors = state.monitors_json();
        assert_eq!(monitors["reserve_maximized"], json!(true));
        let mut commands = Vec::new();
        let mut send = |command: &str| {
            let reply = dispatch(command, &state, &monitors, &mut false, false, &mut |f| {
                commands.push(f)
            });
            serde_json::from_str::<Value>(reply.to_text().unwrap()).unwrap()["success"] == true
        };
        let long = "command reserve --monitor 4097 --edge top --size 53 --maximized";
        assert!(send(&format!("{long} on")));
        assert!(send(&format!("{long} off")));
        assert!(!send(&format!("{long} maybe")));
        assert!(!send(long), "a flag needs its value");
        assert_eq!(
            commands,
            vec![
                Focus::Reserve(Reservation {
                    maximized: true,
                    ..bar(0, 53)
                }),
                Focus::Reserve(bar(0, 53)),
            ]
        );
        // A strip flagged by one client stays flagged when two share an edge.
        let mut held = Held::default();
        let on = Reservation {
            maximized: true,
            ..bar(0, 53)
        };
        let at = Instant::now();
        assert_eq!(
            held.settle(&[bar(0, 60), on], at),
            Some(vec![Reservation {
                size: 60,
                maximized: true,
                ..bar(0, 53)
            }])
        );
    }

    #[test]
    fn keep_cursor_is_asked_per_focus_command_and_advertised() {
        let state = Snapshot::from_manager(&manager(false));
        let monitors = state.monitors_json();
        assert_eq!(
            monitors["focus_flags"],
            json!(["--keep-cursor", "--instant"])
        );
        let mut commands = Vec::new();
        let mut send = |command: &str| {
            let reply = dispatch(command, &state, &monitors, &mut false, false, &mut |f| {
                commands.push(f)
            });
            serde_json::from_str::<Value>(reply.to_text().unwrap()).unwrap()["success"] == true
        };
        for bad in [
            "command focus --keep-cursor",
            "command focus --keep-cursor --workspace 1",
            "command focus --workspace 999 --keep-cursor",
            "command focus --workspace 1 --keep-cursor --keep-cursor",
            "command layout next --keep-cursor",
        ] {
            assert!(!send(bad), "{bad}");
        }
        assert!(send("command focus --workspace 1 --keep-cursor"));
        assert!(send("command focus --next-active-workspace --keep-cursor"));
        assert_eq!(
            commands,
            vec![
                Focus::KeepCursor(Box::new(Focus::Workspace {
                    monitor: 0x1001,
                    index: 0
                })),
                Focus::KeepCursor(Box::new(Focus::Cycle {
                    delta: 1,
                    on_monitor: false
                })),
            ]
        );
    }

    #[test]
    fn keep_cursor_holds_the_follow_off_for_that_action_only() {
        let mut mgr = manager(false);
        for follow in [true, false] {
            mgr.cfg.cursor_follows_focus = follow;
            let seen = keeping_cursor(&mut mgr, |m| m.cfg.cursor_follows_focus);
            assert!(!seen);
            assert_eq!(mgr.cfg.cursor_follows_focus, follow, "restored");
        }
        // The wrapped action still runs.
        mgr.cfg.yasb_enabled = true;
        mgr.cfg.cursor_follows_focus = true;
        let layout = Focus::Layout {
            target: None,
            layout: "grid".into(),
        };
        unsafe { focus_workspace(&mut mgr, Focus::KeepCursor(Box::new(layout))) };
        let mi = mgr.focused_mon;
        assert_eq!(mgr.layout(mi, mgr.monitors[mi].active), "grid");
        assert!(mgr.cfg.cursor_follows_focus);
    }

    #[test]
    fn the_layout_cycle_is_served_as_it_steps_and_published() {
        let mut mgr = manager(false);
        let before = Snapshot::from_manager(&mgr);
        let all = json!(super::super::config::LAYOUTS);
        assert_eq!(before.monitors_json()["layout_cycle"], all, "empty: all");
        mgr.cfg.layout_cycle = vec!["mosaic".into(), "-grid".into(), "rows".into()];
        assert!(!before.matches(&mgr));
        let state = Snapshot::from_manager(&mgr);
        assert_eq!(
            state.monitors_json()["layout_cycle"],
            json!(["mosaic", "rows"])
        );
        let line = state.layouts_line();
        let data: Value = serde_json::from_str(line.strip_prefix("ok ").unwrap()).unwrap();
        assert_eq!(data["layout_cycle"], json!(["mosaic", "rows"]));
    }

    #[test]
    fn query_monitors_carries_layout_icon_emptiness_and_geometry() {
        let mut mgr = manager(false);
        mgr.cfg.layout = "columns".into();
        mgr.cfg.workspace_icons = vec!["A".into(), "B".into()];
        mgr.monitors[0].full = super::super::RECT {
            left: -1920,
            top: 40,
            right: 0,
            bottom: 1120,
        };
        mgr.monitors[1].workspaces[1].layout = Some("mosaic");
        let data = Snapshot::from_manager(&mgr).monitors_json();
        let left = &data["monitors"][0];
        assert_eq!(
            (&left["x"], &left["y"], &left["width"], &left["height"]),
            (&json!(-1920), &json!(40), &json!(1920), &json!(1080))
        );
        assert_eq!(left["tiling"], true);
        // Primary is monitor 1, so it owns workspace 1 and monitor 0 gets 2.
        assert_eq!(left["children"][0]["icon"], "B");
        assert_eq!(left["children"][0]["displayName"], "Chat");
        assert_eq!(left["children"][1]["icon"], "", "list shorter: no icon");
        assert_eq!(left["children"][0]["layout"], "columns");
        assert_eq!(left["children"][0]["empty"], true);
        assert_eq!(left["children"][0]["windows"], 0);
        let busy = &data["monitors"][1]["children"][1];
        assert_eq!(busy["layout"], "mosaic", "a runtime switch");
        assert_eq!(busy["empty"], false);
        assert_eq!(busy["windows"], 2);
    }

    #[test]
    fn layout_icon_tiling_and_geometry_changes_publish() {
        type Change = fn(&mut Manager);
        let changes: [Change; 5] = [
            |m| m.monitors[0].workspaces[2].layout = Some("grid"),
            |m| m.cfg.layout = "rows".into(),
            |m| m.cfg.workspace_icons = vec!["Z".into()],
            |m| m.tiling = false,
            |m| m.monitors[0].full.right = 800,
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut mgr = manager(false);
            let state = Snapshot::from_manager(&mgr);
            assert!(state.matches(&mgr));
            change(&mut mgr);
            assert!(!state.matches(&mgr), "change {i}");
        }
    }

    #[test]
    fn pipe_layouts_reply_lists_every_monitor_and_workspace() {
        let mut mgr = manager(false);
        mgr.cfg.workspace_icons = vec!["A".into()];
        mgr.monitors[1].workspaces[1].layout = Some("mosaic");
        let line = Snapshot::from_manager(&mgr).layouts_line();
        assert_eq!(line.lines().count(), 1);
        assert!(line.ends_with(char::from(10)));
        let data: Value = serde_json::from_str(line.strip_prefix("ok ").unwrap()).unwrap();
        assert_eq!(data["tiling"], true);
        let main = &data["monitors"][1];
        assert_eq!(main["monitor"], 2);
        assert_eq!(main["handle"], 0x1001);
        assert_eq!(main["focused"], true);
        assert_eq!(main["active_workspace"], 3);
        assert_eq!(main["layout"], "mosaic");
        assert_eq!(main["empty"], false);
        assert_eq!(
            main["workspaces"][0],
            json!({"workspace": 1, "layout": "dwindle", "icon": "A", "windows": 0, "empty": true})
        );
        assert_eq!(data["monitors"][0]["focused"], false);
        assert_eq!(
            Snapshot::default().layouts_line(),
            "error layouts not ready\n"
        );
    }

    struct TestServer {
        address: std::net::SocketAddr,
        stop: Arc<AtomicBool>,
        join: Option<std::thread::JoinHandle<()>>,
        update: mpsc::Sender<Snapshot>,
        commands: mpsc::Receiver<Focus>,
    }

    impl TestServer {
        fn start() -> Self {
            let mut server = Server::bind(0).unwrap();
            let address = server.listener.local_addr().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let running = Arc::clone(&stop);
            let (update, updates) = mpsc::channel();
            let (commands_tx, commands) = mpsc::channel();
            let join = std::thread::spawn(move || {
                let mut snapshot = Snapshot::from_manager(&manager(false));
                let mut monitors = snapshot.monitors_json();
                let mut revision = 1;
                while !running.load(Ordering::Relaxed) {
                    if let Ok(next) = updates.try_recv() {
                        snapshot = next;
                        monitors = snapshot.monitors_json();
                        revision += 1;
                    }
                    server.tick(revision, &snapshot, &monitors, |f| {
                        let _ = commands_tx.send(f);
                    });
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
            Self {
                address,
                stop,
                join: Some(join),
                update,
                commands,
            }
        }

        fn connect(&self) -> WebSocket<TcpStream> {
            let stream = TcpStream::connect(self.address).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            tungstenite::client(format!("ws://{}", self.address), stream)
                .unwrap()
                .0
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            self.join.take().unwrap().join().unwrap();
        }
    }

    fn read_json(socket: &mut WebSocket<TcpStream>) -> Value {
        serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap()
    }

    #[test]
    fn maximized_changed_follows_each_monitor_and_only_when_asked_for() {
        let server = TestServer::start();
        let mut socket = server.connect();
        socket
            .send(Message::text("sub -e maximized_changed"))
            .unwrap();
        assert_eq!(read_json(&mut socket)["success"], true);
        socket.send(Message::text("query monitors")).unwrap();
        let query = read_json(&mut socket);
        assert_eq!(query["data"]["maximized_events"], json!(true));
        let monitors = query["data"]["monitors"].as_array().unwrap();
        assert!(monitors.iter().all(|m| m["maximized"] == json!(false)));
        let handle = monitors[0]["handle"].as_i64().unwrap();
        // A layout-only change: nothing, since workspace_updated was not asked for.
        let mut next = Snapshot::from_manager(&manager(false));
        next.monitors[0].maximized = true;
        server.update.send(next).unwrap();
        let event = read_json(&mut socket);
        assert_eq!(event["messageType"], "event_subscription");
        assert_eq!(event["data"]["eventType"], "maximized_changed");
        assert_eq!(event["data"]["monitor"].as_i64().unwrap(), handle);
        assert_eq!(event["data"]["maximized"], json!(true));
        let mut back = Snapshot::from_manager(&manager(false));
        back.monitors[0].maximized = false;
        server.update.send(back).unwrap();
        let event = read_json(&mut socket);
        assert_eq!(event["data"]["maximized"], json!(false));
    }

    #[test]
    fn a_reservation_survives_its_client_reconnecting() {
        let server = TestServer::start();
        server
            .update
            .send(Snapshot::from_manager(&screens()))
            .unwrap();
        let reserve = "command reserve --monitor 4097 --edge bottom --size 106";
        let declare = |socket: &mut WebSocket<TcpStream>| loop {
            // Refused until the server has the model with real screens.
            socket.send(Message::text(reserve)).unwrap();
            if read_json(socket)["success"] == true {
                break;
            }
        };
        let quiet = Duration::from_millis(100);
        let mut socket = server.connect();
        declare(&mut socket);
        assert_eq!(
            server.commands.recv_timeout(Duration::from_secs(3)),
            Ok(Focus::Reserved(vec![bar(2, 106)])),
            "the manager hears the set, never the declaration"
        );
        drop(socket);
        assert!(server.commands.recv_timeout(quiet).is_err(), "held");
        let mut socket = server.connect();
        declare(&mut socket);
        assert!(server.commands.recv_timeout(quiet).is_err(), "unchanged");
        socket
            .send(Message::text(reserve.replace("106", "0")))
            .unwrap();
        assert_eq!(
            server.commands.recv_timeout(Duration::from_secs(3)),
            Ok(Focus::Reserved(vec![])),
            "released at once"
        );
    }

    #[test]
    fn real_websocket_yasb_queries_subscribes_switches_and_reconnects() {
        let server = TestServer::start();
        // An incomplete handshake must not hold up a real YASB connection.
        let _slow_handshake = TcpStream::connect(server.address).unwrap();
        let mut socket = server.connect();
        socket.send(Message::text("sub -e workspace_activated workspace_deactivated workspace_updated focus_changed focused_container_moved")).unwrap();
        socket.send(Message::text("query monitors")).unwrap();
        let ack = read_json(&mut socket);
        assert_eq!(ack["success"], true);
        assert_eq!(ack["data"]["subscriptionId"], "astur-workspaces");
        let query = read_json(&mut socket);
        assert_eq!(query["clientMessage"], "query monitors");
        assert_eq!(query["data"]["monitors"].as_array().unwrap().len(), 2);

        socket
            .send(Message::text("command focus --workspace 2"))
            .unwrap();
        assert_eq!(read_json(&mut socket)["success"], true);
        assert_eq!(
            server
                .commands
                .recv_timeout(Duration::from_secs(3))
                .unwrap(),
            Focus::Workspace {
                monitor: 0x1000,
                index: 0
            }
        );
        let mut changed = manager(false);
        changed.focused_mon = 0;
        server
            .update
            .send(Snapshot::from_manager(&changed))
            .unwrap();
        assert_eq!(read_json(&mut socket)["messageType"], "event_subscription");
        socket.send(Message::text("query monitors")).unwrap();
        assert_eq!(
            read_json(&mut socket)["data"]["monitors"][0]["children"][0]["hasFocus"],
            true
        );
        // No duplicate events when state is unchanged: next reply is the ping.
        socket.send(Message::Ping(vec![1, 2, 3].into())).unwrap();
        assert_eq!(socket.read().unwrap(), Message::Pong(vec![1, 2, 3].into()));
        socket.close(None).unwrap();
        let mut reconnected = server.connect();
        reconnected.send(Message::text("query monitors")).unwrap();
        assert_eq!(read_json(&mut reconnected)["success"], true);
    }

    #[test]
    fn browser_origin_rejected_and_port_conflicts_do_not_panic() {
        let server = TestServer::start();
        assert!(Server::bind(server.address.port()).is_err());
        let stream = TcpStream::connect(server.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = format!("ws://{}", server.address)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("origin", "http://localhost".parse().unwrap());
        match tungstenite::client(request, stream) {
            Err(HandshakeError::Failure(Error::Http(response))) => {
                assert_eq!(response.status(), 403)
            }
            _ => panic!("browser origin was not rejected"),
        }
        let mut socket = server.connect();
        socket.send(Message::text("query monitors")).unwrap();
        assert_eq!(read_json(&mut socket)["success"], true);
    }
}
