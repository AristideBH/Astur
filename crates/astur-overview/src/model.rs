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
    pub focused: bool,
    /// 0 = used last.
    pub recent: Option<i64>,
    /// On its screen, in pixels; None = minimised.
    pub rect: Option<Rect>,
}

#[derive(Clone, Debug, Default)]
pub struct Workspace {
    pub name: String,
    pub layout: String,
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
            focused: child["hasFocus"] == true,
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
    }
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
                            layout: n["layout"].as_str().unwrap_or("").to_string(),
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
    monitors.sort_by(|a, b| a.area.x.total_cmp(&b.area.x));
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

/// Whether the server has a drawer a window can be dropped into.
pub fn has_drawer(text: &str) -> bool {
    serde_json::from_str::<Value>(text).is_ok_and(|v| v["data"]["drawer"] == true)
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

/// The row of cards, in pixels, the first at x = 0 and every card at y = 0.
/// `scale`: pixels per logical unit. Returns the cards and the row's width.
pub fn row(spaces: &[(Rect, Workspace)], screen: Rect, scale: f32) -> (Vec<Card>, f32, f32) {
    let (pad, header, gap, bleed) = (6.0 * scale, 22.0 * scale, 6.0 * scale, 24.0 * scale);
    let shapes: f32 = spaces.iter().map(|(a, _)| a.w / a.h.max(1.0)).sum();
    let count = spaces.len() as f32;
    let (least, most) = (screen.h * 0.26, screen.h * 0.5);
    let fixed = count * (2.0 * pad + gap);
    let mut side = (screen.w - 2.0 * bleed - fixed + gap) / shapes.max(0.01);
    if side < least && count > 0.0 {
        // The row scrolls: whole cards and a quarter of the next in sight.
        let card = 2.0 * pad + least * shapes / count;
        let whole = ((screen.w - 2.0 * bleed) / (card + gap) - 0.25)
            .floor()
            .max(1.0);
        side = (screen.w - 2.0 * bleed - whole * (2.0 * pad + gap))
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

/// What is left of the way `t` (0..1) along, on the bar's spring: past the end
/// by a share of the way, then back.
pub fn left(t: f32) -> f32 {
    const PART: f32 = 0.08;
    const OVER: f32 = 0.02;
    if t >= 1.0 {
        return 0.0;
    }
    let log = PART.ln();
    let damping = (-log / (std::f32::consts::PI.powi(2) + log * log).sqrt()).min(0.95);
    let speed = 4.5 / damping;
    let swing = speed * (1.0 - damping * damping).sqrt();
    let at = |t: f32| {
        (-damping * speed * t).exp()
            * ((swing * t).cos() + damping * speed / swing * (swing * t).sin())
    };
    let v = at(t) - at(1.0) * t * t * t;
    if v < 0.0 {
        v / PART * OVER
    } else {
        v
    }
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
        assert!(has_drawer(r#"{"data":{"drawer":true}}"#) && !has_drawer(REPLY));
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
        assert!((left(0.0) - 1.0).abs() < 0.001);
        assert_eq!(left(1.0), 0.0);
        let least = (0..100).map(|i| left(i as f32 / 100.0)).fold(1.0, f32::min);
        assert!(least < 0.0 && least > -0.03, "{least}");
    }
}
