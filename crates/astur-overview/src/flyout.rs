//! A panel out of a bar's button, as the bar's own flyouts are (`BarFlyout`,
//! `flyout.js`): where it goes, how it arrives and leaves, how it looks. The
//! view of the workspaces is the first to use it; nothing here knows of it.
//!
//! All in physical pixels. The window is the panel and its shadow's room; what
//! was behind it is taken as it opens and drawn blurred under the glass, so
//! the corners can be of any radius. The blur is therefore still: what moves
//! behind the panel is not seen through it.

use crate::model::{self, Rect};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Edge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    pub fn named(name: &str) -> Edge {
        match name {
            "bottom" => Edge::Bottom,
            "left" => Edge::Left,
            "right" => Edge::Right,
            _ => Edge::Top,
        }
    }
}

/// What a bar says of the button a panel comes out of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ask {
    pub button: Rect,
    /// The bar as drawn (its island), which the panel stands off from.
    pub bar: Rect,
    pub edge: Edge,
}

/// The bar's look for flyouts, from its `dock.json`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// `tint`: how dense the glass is.
    pub tint: f32,
    /// `flyoutGap` and `thickness`, in logical units.
    pub gap: f32,
    pub thickness: f32,
    pub shadow: bool,
    /// `flyoutRadius`, logical.
    pub radius: f32,
    pub open_ms: f32,
    pub close_ms: f32,
}

impl Look {
    pub fn read(v: &serde_json::Value) -> Look {
        let number = |key: &str, least: f64, most: f64, otherwise: f64| {
            v[key].as_f64().map_or(otherwise, |n| n.clamp(least, most)) as f32
        };
        // "windows" has the times of the movement it copies.
        let windows = v["flyoutDepth"] == "windows";
        Look {
            tint: number("tint", 0.4, 1.0, 0.8),
            gap: number("flyoutGap", 0.0, 24.0, 3.0),
            thickness: number("thickness", 16.0, 200.0, 48.0),
            shadow: v["flyoutShadow"] != false,
            radius: number("flyoutRadius", 0.0, 20.0, 12.0),
            open_ms: if windows {
                300.0
            } else {
                number("flyoutOpenDuration", 0.0, 2000.0, 260.0)
            },
            close_ms: if windows {
                170.0
            } else {
                number("flyoutCloseDuration", 0.0, 2000.0, 150.0)
            },
        }
    }
}

/// The glass's own colour, before its tint.
pub fn glass(dark: bool) -> (f32, f32, f32) {
    let v = if dark { 16.0 } else { 243.0 } / 255.0;
    (v, v, v)
}

/// The panel of `size` centred on its button, `gap` off the bar, kept along the
/// bar's length and 8 px inside the screen.
pub fn place(ask: &Ask, size: (f32, f32), gap: f32, screen: Rect, margin: f32) -> Rect {
    let upright = matches!(ask.edge, Edge::Left | Edge::Right);
    let axis = |r: Rect| if upright { (r.y, r.h) } else { (r.x, r.w) };
    let (button, button_long) = axis(ask.button);
    let (bar, bar_long) = axis(ask.bar);
    let (from, long) = axis(screen);
    let size_long = if upright { size.1 } else { size.0 };
    let mut along = button + (button_long - size_long) / 2.0;
    along = if size_long <= bar_long {
        along.clamp(bar, bar + bar_long - size_long)
    } else {
        bar + (bar_long - size_long) / 2.0
    };
    let along = along
        .min(from + long - size_long - margin)
        .max(from + margin)
        .round();
    let (x, y) = match ask.edge {
        Edge::Top => (along, ask.bar.y + ask.bar.h + gap),
        Edge::Bottom => (along, ask.bar.y - gap - size.1),
        Edge::Left => (ask.bar.x + ask.bar.w + gap, along),
        Edge::Right => (ask.bar.x - gap - size.0, along),
    };
    Rect::new(x.round(), y.round(), size.0, size.1)
}

/// The window for a panel: `pad` round it for the shadow, but towards the bar
/// only the gap, so that the panel comes out from under its edge. Kept a row
/// short of the whole screen, which Windows would take for a game.
pub fn window(panel: Rect, edge: Edge, gap: f32, pad: f32, screen: Rect) -> Rect {
    let near = |e: Edge| if e == edge { gap } else { pad };
    let (l, t) = (panel.x - near(Edge::Left), panel.y - near(Edge::Top));
    let r = panel.x + panel.w + near(Edge::Right);
    let b = panel.y + panel.h + near(Edge::Bottom);
    Rect::new(l, t, r - l, b - t).shared(&Rect::new(screen.x, screen.y, screen.w, screen.h - 1.0))
}

/// How far from its place a panel is, and how strong, `reveal` of the way in
/// (1 in place): Windows 11's Start, in from two thicknesses behind the bar and
/// a tenth past, out in a dive.
pub fn motion(edge: Edge, reveal: f32, thickness: f32, entering: bool) -> (f32, f32, f32) {
    let t = reveal.clamp(0.0, 1.0);
    let away = thickness
        * if entering {
            2.0 * model::sprung(t, 0.1)
        } else {
            1.6 * (1.0 - t).powi(4)
        };
    let alpha = match (entering, t > 0.0) {
        (true, true) => 1.0,
        (true, false) => 0.0,
        (false, _) => (2.0 * t).min(1.0),
    };
    let (x, y) = match edge {
        Edge::Top => (0.0, -away),
        Edge::Bottom => (0.0, away),
        Edge::Left => (-away, 0.0),
        Edge::Right => (away, 0.0),
    };
    (x, y, alpha)
}

/// A picture of `w` x `h` BGRA pixels, shrunk by `by` and box-blurred: what a
/// glass shows of what lies behind it. Returns the small picture and its size.
pub fn blurred(px: &[u8], w: usize, h: usize, by: usize) -> (Vec<u8>, usize, usize) {
    let (sw, sh) = (w.div_ceil(by).max(1), h.div_ceil(by).max(1));
    let mut small = vec![0u8; sw * sh * 4];
    for y in 0..sh {
        for x in 0..sw {
            let (mut sum, mut n) = ([0u32; 3], 0u32);
            for yy in (y * by..((y + 1) * by).min(h)).step_by(2) {
                for xx in (x * by..((x + 1) * by).min(w)).step_by(2) {
                    let at = (yy * w + xx) * 4;
                    for c in 0..3 {
                        sum[c] += u32::from(px[at + c]);
                    }
                    n += 1;
                }
            }
            let at = (y * sw + x) * 4;
            for c in 0..3 {
                small[at + c] = (sum[c] / n.max(1)) as u8;
            }
            small[at + 3] = 255;
        }
    }
    // Three box passes each way come close to a gaussian.
    for _ in 0..3 {
        for (lines, length, stride, step) in [(sh, sw, sw * 4, 4), (sw, sh, 4, sw * 4)] {
            for line in 0..lines {
                let from = line * stride;
                let was: Vec<u8> = (0..length)
                    .flat_map(|i| small[from + i * step..from + i * step + 4].to_vec())
                    .collect();
                for i in 0..length {
                    let (a, b) = (i.saturating_sub(3), (i + 3).min(length - 1));
                    for c in 0..3 {
                        let sum: u32 = (a..=b).map(|k| u32::from(was[k * 4 + c])).sum();
                        small[from + i * step + c] = (sum / (b - a + 1) as u32) as u8;
                    }
                }
            }
        }
    }
    (small, sw, sh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panel_hangs_from_its_button_and_stays_by_the_bar() {
        let screen = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let ask = Ask {
            button: Rect::new(20.0, 8.0, 40.0, 40.0),
            bar: Rect::new(10.0, 4.0, 980.0, 48.0),
            edge: Edge::Top,
        };
        // Centred on the button would leave the bar: at its end instead.
        let panel = place(&ask, (400.0, 200.0), 5.0, screen, 8.0);
        assert_eq!(panel, Rect::new(10.0, 57.0, 400.0, 200.0));
        let room = window(panel, Edge::Top, 5.0, 40.0, screen);
        assert_eq!((room.y, room.x, room.h), (52.0, 0.0, 245.0));
        let low = Ask {
            bar: Rect::new(10.0, 748.0, 980.0, 48.0),
            button: Rect::new(600.0, 752.0, 40.0, 40.0),
            edge: Edge::Bottom,
        };
        assert_eq!(
            place(&low, (400.0, 200.0), 5.0, screen, 8.0),
            Rect::new(420.0, 543.0, 400.0, 200.0)
        );
    }

    #[test]
    fn it_comes_from_behind_the_bar_and_fades_only_as_it_leaves() {
        assert_eq!(motion(Edge::Top, 0.0, 48.0, true), (0.0, -96.0, 0.0));
        assert_eq!(motion(Edge::Top, 1.0, 48.0, true).1, 0.0);
        let (x, y, alpha) = motion(Edge::Bottom, 0.25, 48.0, false);
        assert!(x == 0.0 && y > 0.0 && alpha == 0.5);
        let flat = vec![100u8; 64 * 32 * 4];
        let (small, w, h) = blurred(&flat, 64, 32, 8);
        assert_eq!((w, h, small[0], small[3]), (8, 4, 100, 255));
    }
}
