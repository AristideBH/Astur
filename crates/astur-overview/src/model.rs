//! What `query monitors` says, where the cards and their blocks go, and how
//! the choice moves. No Windows calls: all of it is tested.

use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn lerp(a: Rect, b: Rect, t: f32) -> Rect {
        let l = |a: f32, b: f32| a + (b - a) * t;
        Rect::new(l(a.x, b.x), l(a.y, b.y), l(a.w, b.w), l(a.h, b.h))
    }
    pub fn moved(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }
    pub fn shared(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = (self.x + self.w).min(o.x + o.w);
        let b = (self.y + self.h).min(o.y + o.h);
        Rect::new(x, y, (r - x).max(0.0), (b - y).max(0.0))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Window {
    pub id: String,
    pub handle: isize,
    pub title: String,
    /// Its program's name, "" when the server gives none.
    pub process: String,
    pub focused: bool,
    /// Put away in the drawer.
    pub drawer: bool,
    /// 0 = used last.
    pub recent: Option<i64>,
    /// On its screen, in pixels; None = minimised.
    pub rect: Option<Rect>,
}

#[derive(Clone, Debug, Default)]
pub struct Workspace {
    pub name: String,
    /// What the bar writes for it: Astur's label, else the number.
    pub label: String,
    pub layout: String,
    /// Its own picture, "" for the desktop's.
    pub wallpaper: String,
    pub displayed: bool,
    pub focused: bool,
    pub windows: Vec<Window>,
}

#[derive(Clone, Debug, Default)]
pub struct Monitor {
    pub area: Rect,
    pub spaces: Vec<Workspace>,
}

fn rect_of(v: &Value) -> Rect {
    let n = |k: &str| v[k].as_f64().unwrap_or(0.0) as f32;
    Rect::new(n("x"), n("y"), n("width"), n("height"))
}

fn windows_of(node: &Value, out: &mut Vec<Window>) {
    for child in node["children"].as_array().into_iter().flatten() {
        if child["type"] == "split" {
            windows_of(child, out);
            continue;
        }
        let text = |k: &str| child[k].as_str().unwrap_or("").to_string();
        let title = text("title");
        let rect = rect_of(&child["rect"]);
        out.push(Window {
            id: text("id"),
            handle: child["handle"].as_i64().unwrap_or(0) as isize,
            title: if title.is_empty() {
                text("processName")
            } else {
                title
            },
            process: child["processName"].as_str().unwrap_or("").to_string(),
            focused: child["hasFocus"] == true,
            drawer: child["drawer"] == true,
            recent: child["focusOrder"].as_i64(),
            rect: (rect.w > 0.0 && rect.h > 0.0).then_some(rect),
        });
    }
}

/// The bar's settings the view follows, from its `dock.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// What letting go of Win does: "hybrid", "open" or "switch".
    pub release: String,
    /// `overviewScope` "all": workspaces with no window too.
    pub empty: bool,
    /// `themeMode`; None: as Windows is.
    pub dark: Option<bool>,
    /// `accentCustom`; None: Windows' colour.
    pub accent: Option<(f32, f32, f32)>,
    /// How strong the tint over the wallpaper is.
    pub backdrop: f32,
    pub animations: bool,
    /// The layout badge on each card.
    pub badge: bool,
    /// The badge's list has every layout, not only the server's cycle.
    pub every_layout: bool,
    /// The bar stays where it is, the view beside it.
    pub keep_bar: bool,
    /// Four fingers up or down open and close the view.
    pub swipe: bool,
    pub swipe_down: bool,
    /// `overviewRadius`, the view's corner; cards and boxes follow it.
    pub radius: f32,
    /// A cross on the chosen window.
    pub close_buttons: bool,
    /// The bar's keys for the view, "" for none.
    pub hotkey: String,
    /// `workspaceNumbers`: a label that is only a number is written.
    pub numbers: bool,
    /// `flyoutSpring`: how far past its end a glide goes, logical pixels.
    pub spring: f32,
    /// `overviewHiddenCount`, `overviewMinimized`; None: Astur's say.
    pub hidden_count: Option<bool>,
    pub minimized: Option<bool>,
    /// The bar's flyouts, for a panel.
    pub look: crate::flyout::Look,
}

/// The bar's defaults for what the file does not say.
pub fn settings(text: &str) -> Settings {
    let v = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).unwrap_or_default();
    Settings {
        release: match v["overviewRelease"].as_str() {
            Some(mode @ ("open" | "switch")) => mode.into(),
            _ => "hybrid".into(),
        },
        empty: v["overviewScope"] == "all",
        dark: match v["themeMode"].as_str() {
            Some("dark") => Some(true),
            Some("light") => Some(false),
            _ => None,
        },
        accent: v["accentCustom"].as_str().and_then(colour),
        backdrop: v["overviewBackdrop"]
            .as_f64()
            .map_or(0.7, |b| b as f32)
            .clamp(0.0, 1.0),
        animations: v["animations"] != false,
        badge: v["workspaceLayoutBadge"] != false,
        every_layout: v["overviewLayouts"] == "all",
        keep_bar: v["overviewFullBar"] == true,
        swipe: v["overviewSwipe"] != false,
        swipe_down: v["overviewSwipeDirection"] != "up",
        radius: match v["overviewRadius"].as_f64() {
            Some(r) if r >= 0.0 => r as f32,
            _ => 23.0,
        },
        close_buttons: v["workspaceCloseButtons"] == true,
        hotkey: v["overviewHotkey"]
            .as_str()
            .unwrap_or("ctrl+win+tab")
            .to_string(),
        numbers: v["workspaceNumbers"] != false,
        spring: v["flyoutSpring"]
            .as_f64()
            .map_or(2.0, |n| n.clamp(0.0, 30.0)) as f32,
        hidden_count: v["overviewHiddenCount"].as_bool(),
        minimized: v["overviewMinimized"].as_bool(),
        look: crate::flyout::Look::read(&v),
    }
}

/// A workspace's name in the view: with numbers off, a bare one is not written.
pub fn title(label: &str, numbers: bool) -> &str {
    if numbers || !label.chars().all(|c| c.is_ascii_digit()) {
        label
    } else {
        ""
    }
}

/// Less than a quarter of it on its screen, as a column scrolled away.
pub fn off(rect: Rect, screen: Rect) -> bool {
    let seen = rect.shared(&screen);
    seen.w * seen.h < 0.25 * rect.w * rect.h
}

/// The order windows lie in, bottom first: the one used last is on top.
pub fn levels(windows: &[Window]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..windows.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse(windows[*i].recent.unwrap_or(i64::MAX)));
    order
}

/// Wholly behind a window used since, both on the screen.
pub fn covered(windows: &[Window], screen: Rect) -> Vec<bool> {
    let order = levels(windows);
    let on = |i: usize| {
        windows[i]
            .rect
            .filter(|r| !off(*r, screen))
            .map(|r| r.shared(&screen))
    };
    let (dx, dy) = (screen.w * 0.01, screen.h * 0.01);
    let mut out = vec![false; windows.len()];
    for (level, &i) in order.iter().enumerate() {
        let Some(b) = on(i) else { continue };
        out[i] = order[level + 1..].iter().filter_map(|&j| on(j)).any(|a| {
            a.x <= b.x + dx
                && a.y <= b.y + dy
                && a.x + a.w >= b.x + b.w - dx
                && a.y + a.h >= b.y + b.h - dy
        });
    }
    out
}

/// "#rrggbb".
fn colour(text: &str) -> Option<(f32, f32, f32)> {
    let hex = text.strip_prefix('#').filter(|h| h.len() == 6)?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    let part = |shift: u32| ((n >> shift) & 0xff) as f32 / 255.0;
    Some((part(16), part(8), part(0)))
}

const LAYOUTS: [&str; 10] = [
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
];

/// A badge's list: the server's cycle or every layout, the workspace's own
/// first, under the badge.
pub fn layouts(cycle: &[String], every: bool, own: &str) -> Vec<String> {
    let mut list: Vec<String> = if every || cycle.is_empty() {
        LAYOUTS.iter().map(|l| l.to_string()).collect()
    } else {
        cycle.to_vec()
    };
    if let Some(at) = list.iter().position(|l| l == own) {
        list.rotate_left(at);
    }
    list
}

pub fn layout_name(layout: &str) -> String {
    let mut name = layout.replace('_', " ");
    if let Some(first) = name.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    name
}

/// What the server's reply says it can do, beside the workspaces.
#[derive(Clone, Debug, Default)]
pub struct Server {
    pub drawer: bool,
    pub cycle: Vec<String>,
    /// Four fingers up or down go to the claimant of Win+Tab alone.
    pub claim_swipes: bool,
    /// `command focus` takes `--instant`: no switch animation after ours.
    pub instant: bool,
    /// Astur's `overview_hidden_count` and `overview_minimized`.
    pub hidden_count: bool,
    pub minimized: bool,
}

pub fn server(text: &str) -> Server {
    let v = serde_json::from_str::<Value>(text).unwrap_or_default();
    let data = &v["data"];
    Server {
        drawer: data["drawer"] == true,
        claim_swipes: data["claim_swipes"] == true,
        instant: data["focus_flags"]
            .as_array()
            .is_some_and(|f| f.iter().any(|f| f == "--instant")),
        hidden_count: data["overview"]["hidden_count"] == true,
        minimized: data["overview"]["minimized"] == true,
        cycle: data["layout_cycle"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str().map(String::from))
            .collect(),
    }
}

/// A value on its way to another, as the bar's `Behavior`s take it.
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    from: f32,
    pub to: f32,
    since: std::time::Instant,
    ms: f32,
}

impl Tween {
    pub fn still(value: f32) -> Self {
        Tween {
            from: value,
            to: value,
            since: std::time::Instant::now(),
            ms: 0.0,
        }
    }

    /// From where it is now; `ms` 0: there at once.
    pub fn towards(&mut self, to: f32, ms: f32, now: std::time::Instant) {
        if to != self.to {
            self.from = self.at(now);
            (self.to, self.since, self.ms) = (to, now, ms);
        }
    }

    fn part(&self, now: std::time::Instant) -> f32 {
        if self.ms <= 0.0 {
            return 1.0;
        }
        (now.saturating_duration_since(self.since).as_secs_f32() * 1000.0 / self.ms).min(1.0)
    }

    /// Eased out on a cubic, as `Easing.OutCubic`.
    pub fn at(&self, now: std::time::Instant) -> f32 {
        let left = 1.0 - self.part(now);
        self.from + (self.to - self.from) * (1.0 - left * left * left)
    }

    pub fn done(&self, now: std::time::Instant) -> bool {
        self.part(now) >= 1.0
    }
}

/// The accent the bar draws with when `accentCustom` is empty, as its theme
/// (`themes/dock.qml`) has it: Qt's accent, Windows' light 2 in dark mode and
/// its own accent in light mode, 5 % lighter or 15 % darker. `palette` is the
/// registry's `AccentPalette`, four bytes a shade.
pub fn bar_accent(palette: &[u8], dark: bool) -> Option<(f32, f32, f32)> {
    let at = if dark { 4 } else { 12 };
    let c = palette.get(at..at + 3)?;
    let (r, g, b) = (c[0] as f32, c[1] as f32, c[2] as f32);
    let (r, g, b) = if dark {
        // `Qt.lighter`: HSV value up; what passes white comes off saturation.
        let (most, least) = (r.max(g).max(b), r.min(g).min(b));
        let value = most * 1.05;
        if value <= 255.0 {
            (r * 1.05, g * 1.05, b * 1.05)
        } else {
            let was = (most - least) / most;
            let now = (was - (value - 255.0) / 255.0).max(0.0);
            let part = |x: f32| 255.0 * (1.0 - now * (most - x) / (most - least).max(1.0));
            (part(r), part(g), part(b))
        }
    } else {
        (r / 1.15, g / 1.15, b / 1.15)
    };
    Some((r / 255.0, g / 255.0, b / 255.0))
}

/// When along the spring only `y` of the way is left, first.
pub fn time_for(y: f32, over: f32) -> f32 {
    (0..=200)
        .map(|i| i as f32 / 200.0)
        .find(|t| left(*t, over) <= y)
        .unwrap_or(1.0)
}

/// Whether letting go goes to the choice, after `presses` of Tab.
pub fn releases(mode: &str, presses: usize) -> bool {
    mode == "switch" || (mode == "hybrid" && presses > 1)
}

/// The reply to `query monitors`. Empty workspaces are left out, but for the
/// one with the focus, unless `empty`. `gone`: windows being closed, left out.
pub fn parse(text: &str, empty: bool, gone: &[isize]) -> Vec<Monitor> {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let mut monitors: Vec<Monitor> = v["data"]["monitors"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| Monitor {
            area: rect_of(m),
            spaces: in_order(
                m["children"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|n| {
                        let mut windows = Vec::new();
                        windows_of(n, &mut windows);
                        windows.retain(|w| !gone.contains(&w.handle));
                        // Reading order, the minimised last.
                        windows.sort_by(|a, b| match (a.rect, b.rect) {
                            (Some(a), Some(b)) => a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)),
                            (a, b) => b.is_some().cmp(&a.is_some()),
                        });
                        Workspace {
                            name: n["name"].as_str().unwrap_or("").to_string(),
                            label: ["displayName", "name"]
                                .iter()
                                .find_map(|k| n[*k].as_str().filter(|t| !t.is_empty()))
                                .unwrap_or("")
                                .to_string(),
                            layout: n["layout"].as_str().unwrap_or("").to_string(),
                            wallpaper: n["wallpaper"].as_str().unwrap_or("").to_string(),
                            displayed: n["isDisplayed"] == true,
                            focused: n["hasFocus"] == true,
                            windows,
                        }
                    })
                    .filter(|s| empty || s.focused || !s.windows.is_empty())
                    .collect(),
            ),
        })
        .filter(|m| !m.spaces.is_empty())
        .collect();
    monitors.sort_by(|a, b| {
        a.area
            .x
            .total_cmp(&b.area.x)
            .then(a.area.y.total_cmp(&b.area.y))
    });
    monitors
}

/// Shared workspaces are named by their number and go in its order.
fn in_order(mut spaces: Vec<Workspace>) -> Vec<Workspace> {
    spaces.sort_by_key(|s| s.name.parse::<u32>().unwrap_or(u32::MAX));
    spaces
}

/// One thing that can be chosen: a window, or a workspace with none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Item {
    pub space: usize,
    pub window: Option<usize>,
}

/// Every workspace in one list, monitors left to right.
pub fn spaces(monitors: &[Monitor]) -> Vec<(Rect, Workspace)> {
    monitors
        .iter()
        .flat_map(|m| m.spaces.iter().map(|s| (m.area, s.clone())))
        .collect()
}

pub fn items(spaces: &[(Rect, Workspace)]) -> Vec<Item> {
    let mut out = Vec::new();
    for (space, (_, s)) in spaces.iter().enumerate() {
        if s.windows.is_empty() {
            out.push(Item {
                space,
                window: None,
            });
        }
        out.extend((0..s.windows.len()).map(|w| Item {
            space,
            window: Some(w),
        }));
    }
    out
}

/// On the window used before the one in front, so one more press switches back.
pub fn initial(spaces: &[(Rect, Workspace)], list: &[Item]) -> usize {
    list.iter()
        .enumerate()
        .filter_map(|(i, it)| {
            let w = &spaces[it.space].1.windows[it.window?];
            (!w.focused).then_some((w.recent.unwrap_or(i64::MAX), i))
        })
        .min()
        .map_or(0, |(_, i)| i)
}

pub fn step(len: usize, at: usize, by: isize) -> usize {
    if len == 0 {
        return 0;
    }
    (at as isize + by).rem_euclid(len as isize) as usize
}

/// The workspace beside the chosen one, on its window used last. No wrapping.
pub fn space_step(spaces: &[(Rect, Workspace)], list: &[Item], at: usize, by: isize) -> usize {
    let Some(item) = list.get(at) else { return at };
    let next = item.space as isize + by.signum();
    list.iter()
        .enumerate()
        .filter(|(_, it)| it.space as isize == next)
        .min_by_key(|(_, it)| {
            it.window
                .and_then(|w| spaces[it.space].1.windows[w].recent)
                .unwrap_or(i64::MAX)
        })
        .map_or(at, |(i, _)| i)
}

/// Where a dragged window lands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drop {
    Space(usize),
    Drawer,
}

/// The command for it, None when there is nothing to do.
pub fn drop_command(
    spaces: &[(Rect, Workspace)],
    from: usize,
    window: usize,
    to: Drop,
) -> Option<String> {
    let id = &spaces[from].1.windows[window].id;
    match to {
        Drop::Drawer => Some(format!("command drawer add --container-id {id}")),
        Drop::Space(s) if s != from => Some(format!(
            "command move --container-id {id} --workspace {}",
            spaces[s].1.name
        )),
        Drop::Space(_) => None,
    }
}

/// Up or down among a card's blocks: the nearest one lower or higher.
pub fn vertical(list: &[Item], blocks: &[Rect], at: usize, down: bool) -> usize {
    let own = blocks[at];
    list.iter()
        .enumerate()
        .filter(|(i, it)| {
            it.space == list[at].space
                && if down {
                    blocks[*i].y > own.y + 1.0
                } else {
                    blocks[*i].y < own.y - 1.0
                }
        })
        .min_by_key(|(i, _)| {
            let b = blocks[*i];
            ((b.y - own.y).abs() * 10.0 + (b.x + b.w / 2.0 - own.x - own.w / 2.0).abs()) as i64
        })
        .map_or(at, |(i, _)| i)
}

#[derive(Clone, Copy, Debug)]
pub struct Card {
    pub frame: Rect,
    /// The screen-shaped box of the windows.
    pub inner: Rect,
}

/// The row of cards on a full screen.
pub fn row(spaces: &[(Rect, Workspace)], screen: Rect, scale: f32) -> (Vec<Card>, f32, f32) {
    let room = Room {
        width: screen.w,
        least: screen.h * 0.26,
        most: screen.h * 0.5,
        bleed: 24.0 * scale,
    };
    row_in(spaces, room, scale)
}

/// What a row of cards may take: its width, the box's least and most height,
/// and the margin at each side.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    pub width: f32,
    pub least: f32,
    pub most: f32,
    pub bleed: f32,
}

/// The row of cards, in pixels, the first at x = 0 and every card at y = 0.
/// `scale`: pixels per logical unit. Returns the cards and the row's width.
pub fn row_in(spaces: &[(Rect, Workspace)], room: Room, scale: f32) -> (Vec<Card>, f32, f32) {
    let (pad, header, gap, bleed) = (6.0 * scale, 22.0 * scale, 6.0 * scale, room.bleed);
    let shapes: f32 = spaces.iter().map(|(a, _)| a.w / a.h.max(1.0)).sum();
    let count = spaces.len() as f32;
    let (least, most) = (room.least, room.most);
    let fixed = count * (2.0 * pad + gap);
    let mut side = (room.width - 2.0 * bleed - fixed + gap) / shapes.max(0.01);
    if side < least && count > 0.0 {
        // The row scrolls: whole cards and a quarter of the next in sight.
        let card = 2.0 * pad + least * shapes / count;
        let whole = ((room.width - 2.0 * bleed) / (card + gap) - 0.25)
            .floor()
            .max(1.0);
        side = (room.width - 2.0 * bleed - whole * (2.0 * pad + gap))
            / ((whole + 0.25) * shapes / count);
    }
    let side = side.clamp(least, most).floor();
    let height = side + header + 3.0 * pad;
    let mut x = 0.0;
    let cards = spaces
        .iter()
        .map(|(a, _)| {
            let inner_w = (side * a.w / a.h.max(1.0)).round();
            let frame = Rect::new(x, 0.0, inner_w + 2.0 * pad, height);
            let inner = Rect::new(x + pad, header + 2.0 * pad, inner_w, side);
            x += frame.w + gap;
            Card { frame, inner }
        })
        .collect();
    (cards, (x - gap).max(0.0), height)
}

/// Where a window's block is in its card's box, unclipped: a column scrolled
/// off its screen lands outside. None = minimised.
pub fn block(window: &Window, monitor: Rect, inner: Rect, scale: f32) -> Option<Rect> {
    let r = window.rect?;
    let gap = 2.0 * scale;
    let (fx, fy) = (inner.w / monitor.w.max(1.0), inner.h / monitor.h.max(1.0));
    Some(Rect::new(
        inner.x + (r.x - monitor.x) * fx + gap,
        inner.y + (r.y - monitor.y) * fy + gap,
        (r.w * fx - 2.0 * gap).max(8.0),
        (r.h * fy - 2.0 * gap).max(8.0),
    ))
}

/// The screen less the strips the bar takes at its edges: the work area's, and
/// any bar window lying along an edge.
pub fn cropped(screen: Rect, work: Rect, bars: &[Rect]) -> Rect {
    let (mut l, mut t) = (work.x.max(screen.x), work.y.max(screen.y));
    let mut r = (work.x + work.w).min(screen.x + screen.w);
    let mut b = (work.y + work.h).min(screen.y + screen.h);
    let near = |a: f32, b: f32| (a - b).abs() < 2.0;
    for bar in bars {
        if screen.shared(bar).w < 1.0 || screen.shared(bar).h < 1.0 {
            continue;
        }
        let across = bar.w >= screen.w * 0.5 && bar.h < screen.h * 0.25;
        let down = bar.h >= screen.h * 0.5 && bar.w < screen.w * 0.25;
        if across && near(bar.y, screen.y) {
            t = t.max(bar.y + bar.h);
        } else if across && near(bar.y + bar.h, screen.y + screen.h) {
            b = b.min(bar.y);
        } else if down && near(bar.x, screen.x) {
            l = l.max(bar.x + bar.w);
        } else if down && near(bar.x + bar.w, screen.x + screen.w) {
            r = r.min(bar.x);
        }
    }
    Rect::new(l, t, (r - l).max(1.0), (b - t).max(1.0))
}

/// How far a card's plan slides sideways to show `block` whole.
pub fn slide(block: Rect, inner: Rect) -> f32 {
    if block.x < inner.x {
        block.x - inner.x
    } else if block.x + block.w > inner.x + inner.w {
        (block.x - inner.x).min(block.x + block.w - inner.x - inner.w)
    } else {
        0.0
    }
}

/// Rows for columns, for a plan that slides up and down.
pub fn flip(r: Rect) -> Rect {
    Rect::new(r.y, r.x, r.h, r.w)
}

/// Where a plan sliding along x can rest: the screen as it is, and the place
/// that shows each of `blocks` (unslid).
pub fn stops(blocks: &[Rect], inner: Rect) -> Vec<f32> {
    let least = blocks.iter().fold(0.0f32, |a, b| a.min(b.x - inner.x));
    let most = blocks
        .iter()
        .fold(0.0f32, |a, b| a.max(b.x + b.w - inner.x - inner.w));
    let mut found: Vec<f32> = blocks
        .iter()
        .map(|b| slide(*b, inner).clamp(least, most))
        .chain([0.0, least, most])
        .collect();
    found.sort_by(f32::total_cmp);
    found.dedup_by(|a, b| (*a - *b).abs() <= 0.02 * inner.w);
    found
}

/// The stop the pointer asks for, `part` of the way across the box: equal
/// shares, the tenth at each side with the ends.
pub fn slide_at(part: f32, stops: &[f32]) -> f32 {
    let share = ((part - 0.1) / 0.8).clamp(0.0, 1.0);
    let at = (share * stops.len() as f32) as usize;
    stops
        .get(at.min(stops.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    Move(f32, f32),
    Line(f32, f32),
    Cubic([f32; 6]),
    Close,
}

/// Fluent's "drawer arrow download", in a box of twenty (MIT, Microsoft).
const DRAWER: &str = "M9 5.49988C9 3.1836 10.75 1.27607 13 1.02734V4.79277L12.3536 4.14633C12.1583 3.95106 11.8417 3.95106 11.6464 4.14633C11.4512 4.34159 11.4512 4.65817 11.6464 4.85343L13.1464 6.35343C13.3417 6.5487 13.6583 6.5487 13.8536 6.35343L15.3536 4.85343C15.5488 4.65817 15.5488 4.34159 15.3536 4.14633C15.1583 3.95106 14.8417 3.95106 14.6464 4.14633L14 4.79277V1.02734C16.25 1.27607 18 3.1836 18 5.49988C18 7.98516 15.9853 9.99988 13.5 9.99988C11.0147 9.99988 9 7.98516 9 5.49988ZM11 7.49988C11 7.77602 11.2239 7.99988 11.5 7.99988H15.5C15.7761 7.99988 16 7.77602 16 7.49988C16 7.22374 15.7761 6.99988 15.5 6.99988H11.5C11.2239 6.99988 11 7.22374 11 7.49988ZM17 9.74284C16.6929 9.99647 16.3578 10.2174 16 10.4003L16 11H12.5C12.2239 11 12 11.2239 12 11.5C12 12.6046 11.1046 13.5 10 13.5C8.89543 13.5 8 12.6046 8 11.5C8 11.2239 7.77614 11 7.5 11H4V8H8.59971C8.43777 7.68321 8.30564 7.34864 8.20703 7H4C4 5.89543 4.89543 5 6 5H8.02242C8.05337 4.65659 8.11588 4.32228 8.20703 4H6C4.34315 4 3 5.34315 3 7V15C3 16.6569 4.34315 18 6 18H14C15.6569 18 17 16.6569 17 15V9.74284ZM16 15C16 16.1046 15.1046 17 14 17H6C4.89543 17 4 16.1046 4 15V12H7.04148C7.27952 13.4189 8.5135 14.5 10 14.5C11.4865 14.5 12.7205 13.4189 12.9585 12H16V15Z";

/// A layout's symbol in a box of ten, as the bar draws it.
pub fn glyph(layout: &str) -> Option<&'static str> {
    Some(match layout {
        "drawer" => DRAWER,
        "dwindle" => "M5 1H8.5L4.5 9H1L5 1Z",
        "master" => "M1 8H9L5 1L1 8Z",
        "columns" => "M1 1H3V9H1V1ZM4 1H6V9H4V1ZM7 1H9V9H7V1Z",
        "rows" => "M1 1H9V3H1V1ZM1 4H9V6H1V4ZM1 7H9V9H1V7Z",
        "grid" => "M9 4.5H5.5V1H9V4.5Z M9 9H5.5V5.5H9V9Z M4.5 4.5H1V1H4.5V4.5Z M4.5 9H1V5.5H4.5V9Z",
        "mosaic" => "M5 0.5L9.5 5L5 9.5L0.5 5L5 0.5Z",
        "monocle" => "M2.5 7.5H7.5V2.5H2.5V7.5ZM9 7.85742L8.99512 7.99512C8.95355 8.6205 8.6205 8.95355 7.99512 8.99512L7.85742 9H2.14258C1.42833 8.99991 1.0494 8.66493 1.00488 7.99512L1 7.85742V2.14258C1.00009 1.38095 1.38095 1.00009 2.14258 1H7.85742L7.99512 1.00488C8.66493 1.0494 8.99991 1.42833 9 2.14258V7.85742Z",
        "scrolling" => "M7.5 3C8.03043 3 8.53914 3.21071 8.91421 3.58579C9.28929 3.96086 9.5 4.46957 9.5 5C9.5 5.53043 9.28929 6.03914 8.91421 6.41421C8.53914 6.78929 8.03043 7 7.5 7H2.5C1.96957 7 1.46086 6.78929 1.08579 6.41421C0.710714 6.03914 0.5 5.53043 0.5 5C0.5 4.46957 0.710714 3.96086 1.08579 3.58579C1.46086 3.21071 1.96957 3 2.5 3H7.5Z",
        "scrolling_vertical" => "M3 2.5C3 1.96957 3.21071 1.46086 3.58579 1.08579C3.96086 0.710714 4.46957 0.5 5 0.5C5.53043 0.5 6.03914 0.710714 6.41421 1.08579C6.78929 1.46086 7 1.96957 7 2.5V7.5C7 8.03043 6.78929 8.53914 6.41421 8.91421C6.03914 9.28929 5.53043 9.5 5 9.5C4.46957 9.5 3.96086 9.28929 3.58579 8.91421C3.21071 8.53914 3 8.03043 3 7.5V2.5Z",
        "floating" => "M1 8.5H9L5 1.5L1 8.5Z",
        _ => return None,
    })
}

/// The absolute commands M, H, V, L, C and Z, which are all those symbols use.
pub fn path(text: &str) -> Vec<Segment> {
    let spaced: String = text
        .chars()
        .map(|c| match c {
            'M' | 'H' | 'V' | 'L' | 'C' | 'Z' => format!(" {c} "),
            c => c.to_string(),
        })
        .collect();
    let mut words = spaced.split_whitespace().peekable();
    let (mut out, mut x, mut y) = (Vec::new(), 0.0, 0.0);
    while let Some(command) = words.next() {
        let mut n = [0.0f32; 6];
        let count = match command {
            "M" | "L" => 2,
            "H" | "V" => 1,
            "C" => 6,
            _ => 0,
        };
        for value in n.iter_mut().take(count) {
            *value = words.next().and_then(|w| w.parse().ok()).unwrap_or(0.0);
        }
        match command {
            "M" => (x, y) = (n[0], n[1]),
            "L" => (x, y) = (n[0], n[1]),
            "H" => x = n[0],
            "V" => y = n[0],
            "C" => (x, y) = (n[4], n[5]),
            _ => {}
        }
        out.push(match command {
            "M" => Segment::Move(x, y),
            "C" => Segment::Cubic(n),
            "Z" => Segment::Close,
            _ => Segment::Line(x, y),
        });
    }
    out
}

/// "ctrl+win+tab" as RegisterHotKey takes it: (MOD_ flags, virtual key).
pub fn chord(keys: &str) -> Option<(u32, u32)> {
    let (mut mods, mut key) = (0, None);
    for part in keys.to_ascii_lowercase().split('+') {
        match part.trim() {
            "alt" => mods |= 1,
            "ctrl" => mods |= 2,
            "shift" => mods |= 4,
            "win" => mods |= 8,
            "tab" => key = Some(9),
            "space" => key = Some(32),
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
                key = Some(u32::from(k.as_bytes()[0].to_ascii_uppercase()))
            }
            _ => return None,
        }
    }
    key.filter(|_| mods != 0).map(|k| (mods, k))
}

/// The layout a click on the badge goes to, from the list the badge shows.
pub fn next_layout<'a>(list: &'a [String], own: &str) -> Option<&'a str> {
    let at = list.iter().position(|l| l == own).map_or(0, |i| i + 1);
    list.get(at % list.len().max(1)).map(String::as_str)
}

/// Where a card's scrolled plan goes. `pointed`: what the pointer across it
/// asks for. `led`: the pointer is elsewhere and has the choice, so the plan
/// stays where it was left. Else it shows the keys' choice.
pub fn plan(pointed: Option<f32>, led: bool, chosen: Option<f32>, now: f32) -> f32 {
    match pointed {
        Some(stop) => stop,
        None if led => now,
        None => chosen.unwrap_or(0.0),
    }
}

/// What files can rest on: the item under them, if any, and its card.
pub type Zone = (Option<usize>, usize);

/// Whether files at `at` may start a wait. `rest`: where the pointer was as
/// the view changed under it (opened, a card grown or back); nothing counts
/// until it has gone `far` from there.
pub fn arms(rest: &mut Option<(f32, f32)>, at: (f32, f32), far: f32) -> bool {
    if rest.is_some_and(|r| (at.0 - r.0).hypot(at.1 - r.1) <= far) {
        return false;
    }
    *rest = None;
    true
}

/// The row with one card grown for its windows to be told apart: still one
/// row, in order, centred on the screen, the others small on both sides and all
/// in sight, so that any can be changed to. All in the screen's pixels; `pad`
/// and `header` are a card's own, which do not grow.
pub fn zoomed(cards: &[Card], grown: usize, screen: Rect, pad: f32, header: f32) -> Vec<Card> {
    let edge = header + 3.0 * pad;
    let gap = 2.0 * pad;
    let shape = |c: &Card| c.inner.w / c.inner.h.max(1.0);
    let high = (screen.h * 0.62)
        .min(screen.w * 0.52 / shape(&cards[grown]).max(0.01))
        .round();
    let wide = (high * shape(&cards[grown])).round();
    // The others share what is left of the width.
    let others = cards.len() as f32 - 1.0;
    let shapes: f32 = cards.iter().map(shape).sum::<f32>() - shape(&cards[grown]);
    let room = screen.w * 0.96 - wide - 2.0 * pad - others * (2.0 * pad + gap);
    let small = (room / shapes.max(0.01)).min(high * 0.45).max(1.0).floor();
    let sizes: Vec<(f32, f32)> = cards
        .iter()
        .enumerate()
        .map(|(i, c)| match i == grown {
            true => (wide, high),
            false => ((small * shape(c)).floor(), small),
        })
        .collect();
    let long: f32 = sizes.iter().map(|(w, _)| w + 2.0 * pad + gap).sum::<f32>() - gap;
    let mut x = ((screen.w - long) / 2.0).round();
    sizes
        .into_iter()
        .map(|(w, h)| {
            let y = ((screen.h - h - edge) / 2.0).round();
            let card = Card {
                frame: Rect::new(x, y, w + 2.0 * pad, h + edge),
                inner: Rect::new(x + pad, y + header + 2.0 * pad, w, h),
            };
            x += w + 2.0 * pad + gap;
            card
        })
        .collect()
}

/// What is left of the way `t` (0..1) along, on the bar's spring: past the end
/// by a share of the way, then back.
pub fn left(t: f32, over: f32) -> f32 {
    const PART: f32 = 0.08;
    if t >= 1.0 {
        return 0.0;
    }
    let v = sprung(t, PART);
    if v < 0.0 {
        v / PART * over
    } else {
        v
    }
}

/// `flyout.js`'s spring: 1 at 0, 0 at 1, past it by about `part` on the way.
pub fn sprung(t: f32, part: f32) -> f32 {
    let log = part.min(0.3).ln();
    let damping = (-log / (std::f32::consts::PI.powi(2) + log * log).sqrt()).min(0.95);
    let speed = 4.5 / damping;
    let swing = speed * (1.0 - damping * damping).sqrt();
    let at = |t: f32| {
        (-damping * speed * t).exp()
            * ((swing * t).cos() + damping * speed / swing * (swing * t).sin())
    };
    at(t) - at(1.0) * t * t * t
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: &str = r#"{"data":{"monitors":[{"x":0,"y":0,"width":3000,"height":2000,"children":[
      {"name":"1","layout":"scrolling","isDisplayed":true,"hasFocus":true,"children":[
        {"type":"window","id":"window-2","handle":2,"title":"b","hasFocus":false,"focusOrder":1,"rect":{"x":1500,"y":0,"width":1500,"height":2000}},
        {"type":"split","children":[{"type":"window","id":"window-1","handle":1,"title":"a","hasFocus":true,"focusOrder":0,"rect":{"x":0,"y":0,"width":1500,"height":2000}}]},
        {"type":"window","id":"window-3","handle":3,"processName":"min","rect":null}]},
      {"name":"2","children":[]},
      {"name":"3","children":[{"type":"window","id":"window-4","handle":4,"title":"d","focusOrder":2,"rect":{"x":0,"y":0,"width":100,"height":100}}]}
    ]}]}}"#;

    #[test]
    fn the_bars_strip_is_left_out_on_any_edge() {
        let screen = Rect::new(100.0, 0.0, 1000.0, 800.0);
        for (bar, left) in [
            (
                Rect::new(100.0, 0.0, 1000.0, 40.0),
                Rect::new(100.0, 40.0, 1000.0, 760.0),
            ),
            (
                Rect::new(100.0, 760.0, 1000.0, 40.0),
                Rect::new(100.0, 0.0, 1000.0, 760.0),
            ),
            (
                Rect::new(100.0, 0.0, 40.0, 800.0),
                Rect::new(140.0, 0.0, 960.0, 800.0),
            ),
            (
                Rect::new(1060.0, 0.0, 40.0, 800.0),
                Rect::new(100.0, 0.0, 960.0, 800.0),
            ),
            // Another screen's bar.
            (Rect::new(1100.0, 0.0, 1000.0, 40.0), screen),
        ] {
            assert_eq!(cropped(screen, screen, &[bar]), left);
            assert_eq!(cropped(screen, left, &[]), left);
        }
    }

    #[test]
    fn the_reply_is_read_in_reading_order_without_empty_spaces() {
        let m = parse(REPLY, false, &[]);
        let s = spaces(&m);
        assert_eq!(s.len(), 2);
        let ids: Vec<_> = s[0].1.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["window-1", "window-2", "window-3"]);
        assert_eq!(s[0].1.windows[2].title, "min");
        assert!(parse("nonsense", false, &[]).is_empty());
    }

    #[test]
    fn empty_spaces_show_when_asked_and_closing_windows_do_not() {
        let s = spaces(&parse(REPLY, true, &[4]));
        let names: Vec<_> = s.iter().map(|(_, s)| s.name.as_str()).collect();
        assert_eq!(names, ["1", "2", "3"]);
        assert!(s[2].1.windows.is_empty());
        assert_eq!(items(&s).len(), 5);
        assert_eq!(spaces(&parse(REPLY, false, &[4])).len(), 1);
    }

    #[test]
    fn the_bars_settings_say_what_letting_go_does() {
        let s = settings("{\"overviewRelease\":\"switch\",\"overviewScope\":\"all\"}");
        assert_eq!((s.release.as_str(), s.empty), ("switch", true));
        let s = settings("not there");
        assert_eq!((s.release.as_str(), s.empty), ("hybrid", false));
        assert!(releases("switch", 1) && !releases("open", 3));
        assert!(!releases("hybrid", 1) && releases("hybrid", 2));
    }

    #[test]
    fn it_opens_on_the_window_used_before() {
        let s = spaces(&parse(REPLY, false, &[]));
        let list = items(&s);
        assert_eq!(list.len(), 4);
        assert_eq!(initial(&s, &list), 1);
        assert_eq!(step(4, 3, 1), 0);
        assert_eq!(step(4, 0, -1), 3);
    }

    #[test]
    fn cards_fit_the_screen_and_blocks_follow_their_windows() {
        let s = spaces(&parse(REPLY, false, &[]));
        let screen = Rect::new(0.0, 0.0, 3000.0, 2000.0);
        let (cards, width, height) = row(&s, screen, 1.75);
        assert_eq!(cards.len(), 2);
        assert!(width <= screen.w && height < screen.h);
        let b = block(&s[0].1.windows[1], s[0].0, cards[0].inner, 1.0).unwrap();
        assert!(b.x > cards[0].inner.x + cards[0].inner.w / 2.0);
        assert!(block(&s[0].1.windows[2], s[0].0, cards[0].inner, 1.0).is_none());
        assert_eq!(slide(b, cards[0].inner), 0.0);
        assert!(slide(b.moved(cards[0].inner.w, 0.0), cards[0].inner) > 0.0);
    }

    #[test]
    fn a_swipe_goes_to_the_next_card_and_a_drop_moves_there() {
        let s = spaces(&parse(REPLY, true, &[]));
        let list = items(&s);
        assert_eq!(list[space_step(&s, &list, 0, 1)].space, 1);
        assert_eq!(space_step(&s, &list, 0, -1), 0);
        let back = space_step(&s, &list, list.len() - 1, -1);
        assert_eq!(list[back].space, 1);
        assert_eq!(
            drop_command(&s, 0, 0, Drop::Space(2)).as_deref(),
            Some("command move --container-id window-1 --workspace 3")
        );
        assert_eq!(drop_command(&s, 0, 0, Drop::Space(0)), None);
        assert_eq!(
            drop_command(&s, 0, 1, Drop::Drawer).as_deref(),
            Some("command drawer add --container-id window-2")
        );
        assert!(server(r#"{"data":{"drawer":true}}"#).drawer && !server(REPLY).drawer);
    }

    #[test]
    fn the_look_and_the_layouts_follow_the_bars_settings() {
        let s = settings(
            r##"{"themeMode":"light","accentCustom":"#ff0000","overviewBackdrop":1,
            "animations":false,"overviewSwipeDirection":"up"}"##,
        );
        assert_eq!((s.dark, s.accent), (Some(false), Some((1.0, 0.0, 0.0))));
        assert!(s.backdrop == 1.0 && !s.animations && !s.swipe_down && s.swipe && s.badge);
        assert_eq!(settings("{}").dark, None);
        let cycle = ["dwindle".to_string(), "scrolling".to_string()];
        assert_eq!(
            layouts(&cycle, false, "scrolling"),
            ["scrolling", "dwindle"]
        );
        assert_eq!(layouts(&cycle, true, "floating")[0], "floating");
        assert_eq!(layout_name("scrolling_vertical"), "Scrolling vertical");
        assert!(left(time_for(0.5, 0.02), 0.02) <= 0.5 && time_for(1.0, 0.02) == 0.0);
    }

    #[test]
    fn a_scrolled_plan_stops_on_each_window_and_symbols_and_keys_are_read() {
        let inner = Rect::new(100.0, 0.0, 200.0, 100.0);
        let blocks = [
            Rect::new(100.0, 0.0, 100.0, 100.0),
            Rect::new(200.0, 0.0, 100.0, 100.0),
            Rect::new(300.0, 0.0, 100.0, 100.0),
        ];
        let s = stops(&blocks, inner);
        assert_eq!(s, [0.0, 100.0]);
        assert_eq!((slide_at(0.0, &s), slide_at(1.0, &s)), (0.0, 100.0));
        assert_eq!(flip(flip(blocks[1])), blocks[1]);
        assert_eq!(
            path("M5 1H8V9Z"),
            [
                Segment::Move(5.0, 1.0),
                Segment::Line(8.0, 1.0),
                Segment::Line(8.0, 9.0),
                Segment::Close
            ]
        );
        for layout in LAYOUTS {
            assert_eq!(path(glyph(layout).unwrap()).last(), Some(&Segment::Close));
        }
        assert_eq!(chord("ctrl+win+tab"), Some((10, 9)));
        assert_eq!(chord(""), None);
        let s = settings(r#"{"overviewRadius":-1,"workspaceCloseButtons":true}"#);
        assert!(s.radius == 23.0 && s.close_buttons);
    }

    #[test]
    fn a_plan_stays_where_the_pointer_left_it_and_a_click_goes_to_the_next_layout() {
        assert_eq!(plan(Some(5.0), true, Some(2.0), 1.0), 5.0);
        assert_eq!(plan(None, true, None, 5.0), 5.0);
        assert_eq!(plan(None, false, Some(2.0), 5.0), 2.0);
        assert_eq!(plan(None, false, None, 5.0), 0.0);
        let list = ["scrolling".to_string(), "dwindle".to_string()];
        assert_eq!(next_layout(&list, "scrolling"), Some("dwindle"));
        assert_eq!(next_layout(&list, "dwindle"), Some("scrolling"));
        assert_eq!(next_layout(&list, "grid"), Some("scrolling"));
        assert_eq!(next_layout(&[], "grid"), None);
    }

    #[test]
    fn files_wait_for_a_move_and_a_grown_card_stays_under_them() {
        let mut rest = Some((10.0, 10.0));
        assert!(!arms(&mut rest, (20.0, 10.0), 24.0));
        assert!(arms(&mut rest, (60.0, 10.0), 24.0) && arms(&mut rest, (10.0, 10.0), 24.0));
        let screen = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let one = |x: f32| Card {
            frame: Rect::new(x, 300.0, 212.0, 156.0),
            inner: Rect::new(x + 6.0, 334.0, 200.0, 116.0),
        };
        let cards: Vec<Card> = (0..5).map(|i| one(i as f32 * 218.0)).collect();
        let grown = zoomed(&cards, 3, screen, 6.0, 22.0);
        let _big = grown[3].frame;
        // One row, in order, on the screen, the grown one much the largest.
        let big = grown[3].frame;
        assert!(big.w > 450.0 && grown[0].frame.w * 3.0 < big.w);
        for (i, c) in grown.iter().enumerate() {
            let f = c.frame;
            assert!(f.x >= 0.0 && f.x + f.w <= 1000.0);
            assert!((f.y + f.h / 2.0 - 400.0).abs() <= 1.0);
            assert!(i == 0 || grown[i - 1].frame.x + grown[i - 1].frame.w <= f.x);
        }
    }

    #[test]
    fn up_and_down_stay_on_the_card() {
        let list = [
            Item {
                space: 0,
                window: Some(0),
            },
            Item {
                space: 0,
                window: Some(1),
            },
            Item {
                space: 1,
                window: Some(0),
            },
        ];
        let blocks = [
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Rect::new(0.0, 20.0, 10.0, 10.0),
            Rect::new(0.0, 40.0, 10.0, 10.0),
        ];
        assert_eq!(vertical(&list, &blocks, 0, true), 1);
        assert_eq!(vertical(&list, &blocks, 1, true), 1);
        assert_eq!(vertical(&list, &blocks, 1, false), 0);
    }

    #[test]
    fn the_spring_starts_whole_overshoots_a_little_and_ends() {
        assert!((left(0.0, 0.02) - 1.0).abs() < 0.001);
        assert_eq!(left(1.0, 0.02), 0.0);
        let least = (0..100)
            .map(|i| left(i as f32 / 100.0, 0.02))
            .fold(1.0, f32::min);
        assert!(least < 0.0 && least > -0.03, "{least}");
    }

    #[test]
    fn a_window_behind_another_is_covered_and_bare_numbers_can_be_left_out() {
        let screen = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let window = |recent, x: f32, w: f32| Window {
            recent: Some(recent),
            rect: Some(Rect::new(x, 0.0, w, 800.0)),
            ..Window::default()
        };
        let list = [
            window(1, 0.0, 1000.0),
            window(0, 0.0, 1000.0),
            window(2, 990.0, 500.0),
        ];
        assert_eq!(covered(&list, screen), [true, false, false]);
        assert_eq!(levels(&list), [2, 0, 1]);
        assert!(off(list[2].rect.unwrap(), screen));
        assert_eq!(title("3", false), "");
        assert_eq!(title("3", true), "3");
        assert_eq!(title("web", false), "web");
    }

    #[test]
    fn the_accent_is_the_bars_and_a_tween_ends_where_it_was_sent() {
        let palette = [0, 0, 0, 0, 0x78, 0xca, 0xea, 0];
        let (r, g, b) = bar_accent(&palette, true).unwrap();
        let byte = |v: f32| (v * 255.0).round() as u8;
        // What the bar showed on screen with this palette: #7ED4F6.
        assert_eq!((byte(r), byte(g), byte(b)), (0x7e, 0xd4, 0xf6));
        let now = std::time::Instant::now();
        let mut t = Tween::still(0.0);
        t.towards(2.0, 180.0, now);
        assert!(t.at(now) < 0.01 && !t.done(now));
        let later = now + std::time::Duration::from_millis(200);
        assert!(t.at(later) == 2.0 && t.done(later));
    }
}
