//! The resize corner marker: colour and radius rules and the arc bitmap.
//! Pure data and arithmetic, no Win32, so it is unit-tested; main.rs owns the
//! window and the drag.
//!
//! The marker is a rounded arc with round caps drawn *inside* the dragged
//! window's visible corner, `gap` px in from its edge, concentric with the
//! window's own corner so it follows the rounding. Everything here is in
//! physical pixels: the caller scales the config values (`dpi_px`).

use crate::config::MarkerColor;

/// Light / dark marker colours (COLORREF 0x00BBGGRR).
pub const MARKER_LIGHT: u32 = 0x00F2_F2F2;
pub const MARKER_DARK: u32 = 0x001E_1E1E;

/// Corner radius of a Windows 11 window, px at 100 % scaling.
pub const WIN11_CORNER_RADIUS: i32 = 8;

/// The marker's colour (COLORREF): `accent` is whatever the accent resolves to
/// for the bar (Astur's or Windows', per `accent_source`).
pub fn marker_rgb(color: MarkerColor, accent: u32) -> u32 {
    match color {
        MarkerColor::Accent => accent,
        MarkerColor::Light => MARKER_LIGHT,
        MarkerColor::Dark => MARKER_DARK,
        MarkerColor::Custom(c) => c,
    }
}

/// The arc radius (px) at `scale_px(8)`-style scaling: a set value wins;
/// auto follows the window: Windows 11's 8 px, none on Windows 10 or for a
/// maximised window (square corners). `scale` maps a 100 %-px value to px.
pub fn marker_radius_px(
    setting: Option<i32>,
    win11: bool,
    maximized: bool,
    scale: impl Fn(i32) -> i32,
) -> i32 {
    match setting {
        Some(r) => scale(r),
        None if win11 && !maximized => scale(WIN11_CORNER_RADIUS),
        None => 0,
    }
}

/// Geometry of one marker, all in physical px.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct MarkerSpec {
    /// Arm length measured from the window corner along each edge.
    pub len: i32,
    pub thickness: i32,
    /// Distance from the visible edge to the stroke's outer side; negative
    /// puts the stroke outside the window.
    pub gap: i32,
    /// Radius of the window's own corner (0 = square).
    pub radius: i32,
}

impl MarkerSpec {
    /// Room the bitmap keeps outside the window's corner for an outside
    /// stroke (gap < 0), plus one px for the anti-aliased edge.
    pub fn pad(&self) -> i32 {
        if self.gap < 0 {
            -self.gap + 1
        } else {
            0
        }
    }

    /// Side of the square bitmap / window: the arms plus the round cap.
    pub fn size(&self) -> i32 {
        let cap = self.thickness / 2 + 1;
        // The arc's ends sit at `centre`, past the arms when the radius is big.
        let pad = self.pad();
        let centre = (pad + self.radius).max(pad + self.gap + self.thickness / 2);
        (pad + self.len + cap).max(centre + cap)
    }
}

/// Where the square window goes so its corner sits on the window's visible
/// corner (cx, cy): the bitmap's own corner is the window corner, `pad` px
/// further out (see `MarkerSpec::pad`).
pub fn marker_origin(cx: i32, cy: i32, size: i32, pad: i32, left: bool, top: bool) -> (i32, i32) {
    (
        if left { cx - pad } else { cx - size + pad },
        if top { cy - pad } else { cy - size + pad },
    )
}

/// Distance from (px, py) to the segment (ax, ay)-(bx, by).
fn dist_seg(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 {
        (((px - ax) * dx + (py - ay) * dy) / l2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (qx, qy) = (ax + t * dx, ay + t * dy);
    ((px - qx).powi(2) + (py - qy).powi(2)).sqrt()
}

/// The arc as a premultiplied ARGB bitmap (`size() * size()` pixels, row
/// major, top row first), anti-aliased, for the corner `left`/`top`. `rgb` is
/// a COLORREF. Alpha is the stroke's coverage; the window applies the global
/// opacity (fade) on top.
pub fn render_arc(spec: MarkerSpec, left: bool, top: bool, rgb: u32) -> Vec<u32> {
    let s = spec.size();
    let t = spec.thickness.max(1) as f32;
    let half = t / 2.0;
    // Stroke centreline sits half a stroke plus the gap in from the edge.
    let pad = spec.pad() as f32;
    let off = pad + spec.gap as f32 + half;
    // Arc centre: the window's corner centre, but never nearer than the stroke.
    let c = (pad + spec.radius as f32).max(off);
    let r = c - off;
    let arm_end = pad + spec.len as f32 - half; // where the straight arms stop
    let (r8, g8, b8) = (rgb & 0xFF, (rgb >> 8) & 0xFF, (rgb >> 16) & 0xFF);
    let mut px = vec![0u32; (s * s) as usize];
    for y in 0..s {
        for x in 0..s {
            // Mirror into the top-left case.
            let sx = if left { x } else { s - 1 - x };
            let sy = if top { y } else { s - 1 - y };
            let (fx, fy) = (sx as f32 + 0.5, sy as f32 + 0.5);
            let end = arm_end.max(c);
            // Vertical arm, horizontal arm, and the quarter arc between them.
            let mut d = dist_seg(fx, fy, off, c, off, end).min(dist_seg(fx, fy, c, off, end, off));
            if fx <= c && fy <= c {
                d = d.min((((fx - c).powi(2) + (fy - c).powi(2)).sqrt() - r).abs());
            }
            let cov = (half + 0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                let a = (cov * 255.0 + 0.5) as u32;
                let pm = |ch: u32| (ch * a + 127) / 255;
                px[(y * s + x) as usize] = (a << 24) | (pm(r8) << 16) | (pm(g8) << 8) | pm(b8);
            }
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(radius: i32) -> MarkerSpec {
        MarkerSpec {
            len: 28,
            thickness: 4,
            gap: 2,
            radius,
        }
    }

    fn alpha(px: &[u32], s: i32, x: i32, y: i32) -> u32 {
        px[(y * s + x) as usize] >> 24
    }

    #[test]
    fn colour_modes() {
        assert_eq!(marker_rgb(MarkerColor::Accent, 0x123456), 0x123456);
        assert_eq!(marker_rgb(MarkerColor::Light, 0x123456), MARKER_LIGHT);
        assert_eq!(marker_rgb(MarkerColor::Dark, 0x123456), MARKER_DARK);
        assert_eq!(
            marker_rgb(MarkerColor::Custom(0xABCDEF), 0x123456),
            0xABCDEF
        );
    }

    #[test]
    fn radius_rules() {
        let x2 = |v: i32| v * 2;
        assert_eq!(
            marker_radius_px(Some(5), false, true, x2),
            10,
            "manual wins"
        );
        assert_eq!(marker_radius_px(None, true, false, x2), 16, "Windows 11");
        assert_eq!(marker_radius_px(None, true, true, x2), 0, "maximised");
        assert_eq!(marker_radius_px(None, false, false, x2), 0, "Windows 10");
    }

    #[test]
    fn origin_puts_the_bitmap_corner_on_the_window_corner() {
        assert_eq!(marker_origin(100, 50, 30, 0, true, true), (100, 50));
        assert_eq!(marker_origin(100, 50, 30, 0, false, false), (70, 20));
        assert_eq!(marker_origin(100, 50, 30, 0, false, true), (70, 50));
    }

    #[test]
    fn stroke_is_opaque_on_the_arms_and_clear_elsewhere() {
        let sp = spec(8);
        let s = sp.size();
        let px = render_arc(sp, true, true, 0x0000_00FF);
        assert_eq!(px.len(), (s * s) as usize);
        // Stroke centre line: x = gap + t/2 = 4 on the vertical arm.
        assert_eq!(alpha(&px, s, 4, 20), 255);
        assert_eq!(alpha(&px, s, 20, 4), 255);
        // Inside the corner, past the stroke, and in the gap: clear.
        assert_eq!(alpha(&px, s, 14, 14), 0);
        assert_eq!(alpha(&px, s, 0, 20), 0, "gap");
        // The arc cuts the corner: the square corner point is clear.
        assert_eq!(alpha(&px, s, 2, 2), 0, "rounded, not square");
    }

    #[test]
    fn square_corner_when_radius_is_zero() {
        let sp = spec(0);
        let s = sp.size();
        let px = render_arc(sp, true, true, 0x0000_00FF);
        assert!(alpha(&px, s, 4, 4) > 0, "the corner is drawn");
    }

    #[test]
    fn caps_are_round() {
        let sp = spec(8);
        let s = sp.size();
        let px = render_arc(sp, true, true, 0x0000_00FF);
        // The arm ends at len - t/2 = 26; a round cap reaches 28 on the axis
        // and is only partly there off the axis (a butt end would be clear).
        assert!(alpha(&px, s, 4, 27) > 200);
        let off_axis = alpha(&px, s, 2, 27);
        assert!(off_axis > 0 && off_axis < 255, "round: {off_axis}");
        assert_eq!(alpha(&px, s, 4, 29), 0);
    }

    #[test]
    fn corners_mirror_each_other() {
        let sp = spec(8);
        let s = sp.size();
        let tl = render_arc(sp, true, true, 0x00FF_8040);
        let br = render_arc(sp, false, false, 0x00FF_8040);
        for y in 0..s {
            for x in 0..s {
                assert_eq!(
                    tl[(y * s + x) as usize],
                    br[((s - 1 - y) * s + (s - 1 - x)) as usize]
                );
            }
        }
    }

    #[test]
    fn colour_is_premultiplied_and_swapped_to_argb() {
        let sp = spec(8);
        let s = sp.size();
        // COLORREF 0x00BBGGRR: R=0x10 G=0x20 B=0x30.
        let px = render_arc(sp, true, true, 0x0030_2010);
        let v = px[(20 * s + 4) as usize];
        assert_eq!(v, 0xFF10_2030);
        let edge = px
            .iter()
            .copied()
            .find(|&p| (1..255).contains(&(p >> 24)))
            .expect("an anti-aliased pixel");
        let a = edge >> 24;
        assert!(
            ((edge >> 16) & 0xFF) <= a,
            "premultiplied: channel <= alpha"
        );
    }

    #[test]
    fn thickness_one_and_large_values_do_not_panic() {
        for t in [1, 12, 30] {
            for g in [0, 24] {
                for r in [0, 8, 64] {
                    let sp = MarkerSpec {
                        len: 28,
                        thickness: t,
                        gap: g,
                        radius: r,
                    };
                    let px = render_arc(sp, true, false, 0x00FF_FFFF);
                    assert_eq!(px.len(), (sp.size() * sp.size()) as usize);
                    assert!(px.iter().any(|&p| p >> 24 > 0), "t={t} g={g} r={r}");
                }
            }
        }
    }
}

#[cfg(test)]
mod outside_tests {
    use super::*;

    #[test]
    fn a_negative_gap_draws_outside_the_window_corner() {
        let sp = MarkerSpec {
            len: 28,
            thickness: 4,
            gap: -6,
            radius: 8,
        };
        let pad = sp.pad();
        assert_eq!(pad, 7);
        let s = sp.size();
        let px = render_arc(sp, true, true, 0x0000_00FF);
        assert_eq!(px.len(), (s * s) as usize);
        let a = |x: i32, y: i32| px[(y * s + x) as usize] >> 24;
        // The window corner is at (pad, pad); the stroke runs 6 px out from its
        // edge: centre line at pad - 6 + 2 = 3 on the vertical arm.
        assert_eq!(a(3, 20), 255, "outside the edge");
        assert_eq!(a(pad + 10, 20), 0, "the window's inside is clear");
        // The window origin shifts out by the pad so the corner stays put.
        assert_eq!(marker_origin(100, 50, s, pad, true, true), (93, 43));
        assert_eq!(
            marker_origin(100, 50, s, pad, false, false),
            (100 - s + pad, 50 - s + pad)
        );
    }
}

/// Not a check: writes a contact sheet of markers over a mock window corner
/// (scales 100 / 150 / 200 %, radii 0 / 8 / 16, gap +2 / -4) as a BMP, to look
/// at: `cargo test -p astur --bin astur marker_sheet -- --ignored`. The path is
/// ASTUR_MARKER_SHEET.
#[cfg(test)]
mod sheet {
    use super::*;

    #[test]
    #[ignore]
    fn marker_sheet() {
        let cell = 130i32;
        let scales = [1.0f32, 1.5, 2.0];
        let radii = [0, 8, 16];
        let gaps = [2, -4];
        let cols = (radii.len() * gaps.len()) as i32;
        let (w, h) = (cell * cols, cell * scales.len() as i32);
        let mut img = vec![0x0014_1418u32; (w * h) as usize];
        for (row, &sc) in scales.iter().enumerate() {
            let mut col = 0;
            for &r in &radii {
                for &g in &gaps {
                    let spec = MarkerSpec {
                        len: (28.0 * sc) as i32,
                        thickness: (3.0 * sc) as i32,
                        gap: (g as f32 * sc) as i32,
                        radius: (r as f32 * sc) as i32,
                    };
                    let (ox, oy) = (col * cell, row as i32 * cell);
                    // The mock window: its top-left corner at (40, 40) in the
                    // cell, rounded by the radius, a lighter grey.
                    let (wx, wy) = (40.0f32, 40.0f32);
                    let rr = spec.radius as f32;
                    for y in 0..cell {
                        for x in 0..cell {
                            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                            let inside = if fx >= wx && fy >= wy {
                                if fx < wx + rr && fy < wy + rr {
                                    (fx - wx - rr).hypot(fy - wy - rr) <= rr
                                } else {
                                    true
                                }
                            } else {
                                false
                            };
                            if inside {
                                img[((oy + y) * w + ox + x) as usize] = 0x003C_3C46;
                            }
                        }
                    }
                    // The marker over it, placed as marker_origin does.
                    let px = render_arc(spec, true, true, 0x0000_C8FF); // orange
                    let s = spec.size();
                    let (mx, my) = marker_origin(wx as i32, wy as i32, s, spec.pad(), true, true);
                    for y in 0..s {
                        for x in 0..s {
                            let p = px[(y * s + x) as usize];
                            let a = (p >> 24) as f32 / 255.0;
                            if a == 0.0 {
                                continue;
                            }
                            let (tx, ty) = (mx + x, my + y);
                            if tx < 0 || ty < 0 || tx >= cell || ty >= cell {
                                continue;
                            }
                            let at = ((oy + ty) * w + ox + tx) as usize;
                            let ch = |sh: u32| {
                                let src = ((p >> sh) & 0xFF) as f32;
                                let dst = ((img[at] >> sh) & 0xFF) as f32;
                                ((src + dst * (1.0 - a)).min(255.0)) as u32
                            };
                            img[at] = (ch(16) << 16) | (ch(8) << 8) | ch(0);
                        }
                    }
                    col += 1;
                }
            }
        }
        // 24-bit BMP, bottom-up.
        let row_bytes = ((w * 3 + 3) / 4 * 4) as usize;
        let mut out = vec![0u8; 54 + row_bytes * h as usize];
        out[0..2].copy_from_slice(b"BM");
        let total = (out.len() as u32).to_le_bytes();
        out[2..6].copy_from_slice(&total);
        out[10..14].copy_from_slice(&54u32.to_le_bytes());
        out[14..18].copy_from_slice(&40u32.to_le_bytes());
        out[18..22].copy_from_slice(&w.to_le_bytes());
        out[22..26].copy_from_slice(&h.to_le_bytes());
        out[26..28].copy_from_slice(&1u16.to_le_bytes());
        out[28..30].copy_from_slice(&24u16.to_le_bytes());
        for y in 0..h {
            for x in 0..w {
                let p = img[(y * w + x) as usize];
                let o = 54 + (h - 1 - y) as usize * row_bytes + x as usize * 3;
                out[o] = p as u8;
                out[o + 1] = (p >> 8) as u8;
                out[o + 2] = (p >> 16) as u8;
            }
        }
        let path = std::env::var("ASTUR_MARKER_SHEET").unwrap_or("marker-sheet.bmp".into());
        std::fs::write(path, out).unwrap();
    }
}
