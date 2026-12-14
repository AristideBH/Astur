//! The icon and title on each thumbnail. Thumbnails lie over everything their
//! window draws, so these are on a second window over it, clicked through,
//! drawn once the view stands still and only as large as what it shows.

use crate::model::Rect;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::UI::WindowsAndMessaging::*;

/// One window's badge: at the bottom centre of the part of its thumbnail in
/// sight.
pub struct Chip<'a> {
    pub rect: Rect,
    /// The window's middle, where the badge goes as far as `rect` lets it.
    pub at: f32,
    /// The app's.
    pub name: &'a str,
    pub icon: Option<&'a IWICBitmapSource>,
}

/// Corners to be rounded over the thumbnails, which Windows draws square:
/// those of a window, or of a card's box. Each is covered with what lies behind
/// it, painted again from the back.
pub struct Round<'a> {
    pub rect: Rect,
    pub radius: f32,
    pub corners: [bool; 4],
    /// The whole rectangle, not its corners.
    pub full: bool,
    pub paint: Vec<Paint<'a>>,
}

/// One coat of what lies behind, in the view's pixels.
pub enum Paint<'a> {
    Fill(D2D1_COLOR_F),
    /// Only where it meets the rectangle.
    Within(D2D1_COLOR_F, Rect),
    /// A picture scaled and centred so that it covers the rectangle.
    Cover(&'a IWICBitmapSource, Rect),
    /// A picture stretched to the rectangle.
    Placed(&'a IWICBitmapSource, Rect),
    /// The same from pixels, BGRA, with their width and height.
    Pixels(&'a [u8], u32, u32, Rect),
}

/// What lies over the thumbnails once the view stands still.
#[derive(Default)]
pub struct Scene<'a> {
    pub rounds: Vec<Round<'a>>,
    pub chips: Vec<Chip<'a>>,
    /// The close button, and whether the pointer is on it.
    pub cross: Option<(Rect, bool)>,
}

/// A picture of `size` scaled and centred so that it covers `area`.
pub fn cover(size: (f32, f32), area: Rect) -> Matrix3x2 {
    let k = (area.w / size.0.max(1.0)).max(area.h / size.1.max(1.0));
    Matrix3x2 {
        M11: k,
        M12: 0.0,
        M21: 0.0,
        M22: k,
        M31: area.x + (area.w - size.0 * k) / 2.0,
        M32: area.y + (area.h - size.1 * k) / 2.0,
    }
}

/// The white veil of a card's box over its picture.
pub fn veil(dark: bool) -> D2D1_COLOR_F {
    let v = if dark { 1.0 } else { 0.0 };
    D2D1_COLOR_F {
        r: v,
        g: v,
        b: v,
        a: 0.03,
    }
}

pub unsafe fn corners(
    target: &ID2D1RenderTarget,
    rounds: &[Round],
    origin: (f32, f32),
    cache: &mut Cache,
) -> windows::core::Result<()> {
    let factory = target.GetFactory()?;
    let brush = target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;
    let point = |x: f32, y: f32| D2D_POINT_2F { x, y };
    for round in rounds {
        let r = round.rect.moved(-origin.0, -origin.1);
        let radius = round.radius.min(r.w / 2.0).min(r.h / 2.0);
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        if round.full {
            sink.BeginFigure(point(r.x, r.y), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(point(r.x + r.w, r.y));
            sink.AddLine(point(r.x + r.w, r.y + r.h));
            sink.AddLine(point(r.x, r.y + r.h));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        }
        // Each corner: the point of the square, back along one side, and the
        // quarter circle to the other.
        for (x, y, dx, dy, turn) in [
            (r.x, r.y, 1.0, 1.0, D2D1_SWEEP_DIRECTION_CLOCKWISE),
            (
                r.x + r.w,
                r.y,
                -1.0,
                1.0,
                D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
            ),
            (
                r.x,
                r.y + r.h,
                1.0,
                -1.0,
                D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
            ),
            (
                r.x + r.w,
                r.y + r.h,
                -1.0,
                -1.0,
                D2D1_SWEEP_DIRECTION_CLOCKWISE,
            ),
        ]
        .into_iter()
        .zip(round.corners)
        .filter_map(|(corner, on)| on.then_some(corner))
        {
            // Half a pixel past the edge, so that no seam shows.
            let (cx, cy) = (x - 0.5 * dx, y - 0.5 * dy);
            sink.BeginFigure(point(cx, cy), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(point(x + radius * dx, cy));
            sink.AddLine(point(x + radius * dx, y));
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: point(x, y + radius * dy),
                size: D2D_SIZE_F {
                    width: radius,
                    height: radius,
                },
                rotationAngle: 0.0,
                sweepDirection: match turn {
                    D2D1_SWEEP_DIRECTION_CLOCKWISE => D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                    _ => D2D1_SWEEP_DIRECTION_CLOCKWISE,
                },
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            sink.AddLine(point(cx, y + radius * dy));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        }
        sink.Close()?;
        for coat in &round.paint {
            match coat {
                Paint::Fill(color) => {
                    brush.SetColor(color);
                    target.FillGeometry(&path, &brush, None);
                }
                Paint::Within(color, within) => {
                    let within = within.moved(-origin.0, -origin.1);
                    brush.SetColor(color);
                    target.PushAxisAlignedClip(
                        &D2D_RECT_F {
                            left: within.x,
                            top: within.y,
                            right: within.x + within.w,
                            bottom: within.y + within.h,
                        },
                        D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    );
                    target.FillGeometry(&path, &brush, None);
                    target.PopAxisAlignedClip();
                }
                Paint::Cover(picture, area) => {
                    let bitmap = picture_on(target, cache, picture)?;
                    let size = bitmap.GetSize();
                    let picture = target.CreateBitmapBrush(&bitmap, None, None)?;
                    let area = area.moved(-origin.0, -origin.1);
                    picture.SetTransform(&cover((size.width, size.height), area));
                    target.FillGeometry(&path, &picture, None);
                }
                Paint::Placed(picture, at) => {
                    let bitmap = picture_on(target, cache, picture)?;
                    stretched(target, &path, &bitmap, at.moved(-origin.0, -origin.1))?;
                }
                Paint::Pixels(pixels, width, height, at) => {
                    let props = D2D1_BITMAP_PROPERTIES {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_IGNORE,
                        },
                        dpiX: 96.0,
                        dpiY: 96.0,
                    };
                    let bitmap = target.CreateBitmap(
                        D2D_SIZE_U {
                            width: *width,
                            height: *height,
                        },
                        Some(pixels.as_ptr().cast()),
                        width * 4,
                        &props,
                    )?;
                    stretched(target, &path, &bitmap, at.moved(-origin.0, -origin.1))?;
                }
            }
        }
    }
    Ok(())
}

unsafe fn stretched(
    target: &ID2D1RenderTarget,
    path: &ID2D1PathGeometry,
    bitmap: &ID2D1Bitmap,
    at: Rect,
) -> windows::core::Result<()> {
    let size = bitmap.GetSize();
    let brush = target.CreateBitmapBrush(bitmap, None, None)?;
    brush.SetTransform(&Matrix3x2 {
        M11: at.w / size.width.max(1.0),
        M12: 0.0,
        M21: 0.0,
        M22: at.h / size.height.max(1.0),
        M31: at.x,
        M32: at.y,
    });
    target.FillGeometry(path, &brush, None);
    Ok(())
}

/// A window's ring: `block` its place, its corners' `radius`, grown `out` past
/// it (logical units), cut to its card's box with that box's corners. As the
/// bar's: a 2.5 border drawn inside the grown rectangle.
pub struct Ring {
    pub block: Rect,
    pub radius: f32,
    pub clip: Rect,
    pub clip_radius: f32,
    pub out: f32,
    pub alpha: f32,
    /// How much of it is drawn, from the top's middle and clockwise: 1 whole,
    /// less while it fills over a wait.
    pub part: f32,
}

/// The first `part` of a rounded rectangle's edge, as points, from the middle
/// of its top and clockwise.
fn around(r: Rect, radius: f32, part: f32) -> Vec<(f32, f32)> {
    let radius = radius.min(r.w / 2.0).min(r.h / 2.0);
    let (right, bottom) = (r.x + r.w, r.y + r.h);
    let mut all = vec![(r.x + r.w / 2.0, r.y)];
    // Each corner's centre, and the quarter turn it starts at.
    for (cx, cy, from) in [
        (right - radius, r.y + radius, 3),
        (right - radius, bottom - radius, 0),
        (r.x + radius, bottom - radius, 1),
        (r.x + radius, r.y + radius, 2),
    ] {
        for i in 0..=8 {
            let a = (from as f32 + i as f32 / 8.0) * std::f32::consts::FRAC_PI_2;
            all.push((cx + radius * a.cos(), cy + radius * a.sin()));
        }
    }
    all.push(all[0]);
    let long = |a: (f32, f32), b: (f32, f32)| (b.0 - a.0).hypot(b.1 - a.1);
    let mut left = all.windows(2).map(|w| long(w[0], w[1])).sum::<f32>() * part;
    let mut out = vec![all[0]];
    for w in all.windows(2) {
        let step = long(w[0], w[1]);
        if step >= left {
            let k = if step > 0.0 { left / step } else { 0.0 };
            out.push((
                w[0].0 + (w[1].0 - w[0].0) * k,
                w[0].1 + (w[1].1 - w[0].1) * k,
            ));
            break;
        }
        left -= step;
        out.push(w[1]);
    }
    out
}

pub unsafe fn ring(
    target: &ID2D1RenderTarget,
    ring: &Ring,
    color: D2D1_COLOR_F,
    scale: f32,
    origin: (f32, f32),
) -> windows::core::Result<()> {
    let factory = target.GetFactory()?;
    let rounded = |r: Rect, radius: f32| D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: r.x,
            top: r.y,
            right: r.x + r.w,
            bottom: r.y + r.h,
        },
        radiusX: radius,
        radiusY: radius,
    };
    let clip = ring.clip.moved(-origin.0, -origin.1);
    let mask = factory.CreateRoundedRectangleGeometry(&rounded(clip, ring.clip_radius))?;
    let layer = target.CreateLayer(None)?;
    target.PushLayer(
        &D2D1_LAYER_PARAMETERS {
            contentBounds: D2D_RECT_F {
                left: clip.x,
                top: clip.y,
                right: clip.x + clip.w,
                bottom: clip.y + clip.h,
            },
            // Borrowed, not given: `mask` outlives the layer.
            geometricMask: std::mem::transmute_copy(&mask),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: 1.0,
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        },
        &layer,
    );
    // The stroke's middle, half its width inside the grown rectangle.
    let grow = (ring.out - 1.25) * scale;
    let b = ring.block.moved(-origin.0, -origin.1);
    let at = Rect::new(b.x - grow, b.y - grow, b.w + 2.0 * grow, b.h + 2.0 * grow);
    let brush = target.CreateSolidColorBrush(
        &D2D1_COLOR_F {
            a: color.a * ring.alpha,
            ..color
        },
        None,
    )?;
    let radius = (ring.radius + grow).max(0.0);
    if ring.part >= 1.0 {
        target.DrawRoundedRectangle(&rounded(at, radius), &brush, 2.5 * scale, None);
    } else if ring.part > 0.0 {
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        let points = around(at, radius, ring.part);
        let point = |(x, y): (f32, f32)| D2D_POINT_2F { x, y };
        sink.BeginFigure(point(points[0]), D2D1_FIGURE_BEGIN_HOLLOW);
        for p in &points[1..] {
            sink.AddLine(point(*p));
        }
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        target.DrawGeometry(&path, &brush, 2.5 * scale, None);
    }
    target.PopLayer();
    Ok(())
}

/// Where the label of a thumbnail seen at `visible` goes; None: no room.
pub fn place(visible: Rect, scale: f32) -> Option<Rect> {
    let (side, margin) = (22.0 * scale, 6.0 * scale);
    if visible.w < side + margin || visible.h < 40.0 * scale {
        return None;
    }
    Some(Rect::new(
        visible.x + margin / 2.0,
        visible.y + visible.h - side - 5.0 * scale,
        visible.w - margin,
        side,
    ))
}

/// Pictures already given to a target, by their source.
pub type Cache = std::collections::HashMap<usize, ID2D1Bitmap>;

unsafe fn picture_on(
    target: &ID2D1RenderTarget,
    cache: &mut Cache,
    source: &IWICBitmapSource,
) -> windows::core::Result<ID2D1Bitmap> {
    let key = source.as_raw() as usize;
    if let Some(known) = cache.get(&key) {
        return Ok(known.clone());
    }
    let bitmap = target.CreateBitmapFromWicBitmap(source, None)?;
    cache.insert(key, bitmap.clone());
    Ok(bitmap)
}

/// Draw the scene, inside BeginDraw, its places moved by `-origin`.
pub unsafe fn draw(
    target: &ID2D1RenderTarget,
    write: &IDWriteFactory,
    scene: &Scene,
    origin: (f32, f32),
    scale: f32,
    alpha: f32,
    dark: bool,
    cache: &mut Cache,
) -> windows::core::Result<()> {
    corners(target, &scene.rounds, origin, cache)?;
    let (chips, cross) = (&scene.chips, scene.cross);
    let color = |r: f32, g: f32, b: f32, a: f32| D2D1_COLOR_F {
        r,
        g,
        b,
        a: a * alpha,
    };
    let brush = target.CreateSolidColorBrush(&color(1.0, 1.0, 1.0, 1.0), None)?;
    let trimming = DWRITE_TRIMMING {
        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        ..Default::default()
    };
    let format = write.CreateTextFormat(
        w!("Segoe UI Variable Text"),
        None,
        DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        11.0 * scale,
        w!(""),
    )?;
    format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    let dots = write.CreateEllipsisTrimmingSign(&format)?;
    for chip in chips {
        let r = chip.rect.moved(-origin.0, -origin.1);
        let (pad, gap, side) = (6.0 * scale, 5.0 * scale, 14.0 * scale);
        let room = r.w - side - gap - 2.0 * pad;
        let mut text = None;
        let mut used = 0.0;
        if room > 24.0 * scale {
            let wide: Vec<u16> = chip.name.encode_utf16().collect();
            let layout = write.CreateTextLayout(&wide, &format, room, r.h)?;
            layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            layout.SetTrimming(&trimming, &dots)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            used = m.width.min(room).ceil();
            text = Some(layout);
        }
        let width = if text.is_some() {
            side + gap + used + 2.0 * pad
        } else {
            r.h
        };
        // With its window as that slides; held only where it is cut.
        let left = (chip.at - origin.0 - width / 2.0)
            .min(r.x + r.w - width)
            .max(r.x)
            .round();
        let back = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top: r.y,
                right: left + width,
                bottom: r.y + r.h,
            },
            radiusX: 4.0 * scale,
            radiusY: 4.0 * scale,
        };
        // The bar's popups: their ground and their faint edge.
        let tone = if dark { 0.17 } else { 0.976 };
        brush.SetColor(&color(tone, tone, tone, 0.94));
        target.FillRoundedRectangle(&back, &brush);
        let (edge, strength) = if dark { (1.0, 0.07) } else { (0.0, 0.059) };
        brush.SetColor(&color(edge, edge, edge, strength));
        target.DrawRoundedRectangle(&back, &brush, scale, None);
        let inset = if text.is_some() {
            pad
        } else {
            (r.h - side) / 2.0
        };
        if let Some(icon) = chip.icon {
            let picture = picture_on(target, cache, icon)?;
            let top = r.y + (r.h - side) / 2.0;
            let at = D2D_RECT_F {
                left: left + inset,
                top,
                right: left + inset + side,
                bottom: top + side,
            };
            target.DrawBitmap(
                &picture,
                Some(&at),
                alpha,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        if let Some(layout) = text {
            let ink = if dark { 1.0 } else { 0.1 };
            brush.SetColor(&color(ink, ink, ink, 0.95));
            target.DrawTextLayout(
                D2D_POINT_2F {
                    x: left + pad + side + gap,
                    y: r.y,
                },
                &layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }
    // The close button, red under the pointer.
    if let Some((r, hot)) = cross {
        let r = r.moved(-origin.0, -origin.1);
        let tone = if dark { 0.2 } else { 0.94 };
        brush.SetColor(&if hot {
            color(0.77, 0.17, 0.11, 1.0)
        } else {
            color(tone, tone, tone, 0.92)
        });
        target.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: r.x,
                    top: r.y,
                    right: r.x + r.w,
                    bottom: r.y + r.h,
                },
                radiusX: 6.0 * scale,
                radiusY: 6.0 * scale,
            },
            &brush,
        );
        let ink = if dark || hot { 1.0 } else { 0.1 };
        brush.SetColor(&color(ink, ink, ink, 1.0));
        let (a, b) = (r.w * 0.34, r.w * 0.66);
        for (from, to) in [((a, a), (b, b)), ((b, a), (a, b))] {
            target.DrawLine(
                D2D_POINT_2F {
                    x: r.x + from.0,
                    y: r.y + from.1,
                },
                D2D_POINT_2F {
                    x: r.x + to.0,
                    y: r.y + to.1,
                },
                &brush,
                1.3 * scale,
                None,
            );
        }
    }
    Ok(())
}

pub struct Layer {
    hwnd: HWND,
    target: ID2D1DCRenderTarget,
    dc: HDC,
    /// The picture the window shows, made anew when its size changes.
    bitmap: Option<(HBITMAP, SIZE)>,
    cache: Cache,
}

impl Layer {
    /// Owned by `owner`, so it stays over it.
    pub unsafe fn new(
        owner: HWND,
        instance: HINSTANCE,
        factory: &ID2D1Factory,
        title: &str,
    ) -> windows::core::Result<Layer> {
        let class = w!("astur_overview_labels");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
            class,
            PCWSTR(HSTRING::from(title).as_ptr()),
            WS_POPUP,
            0,
            0,
            1,
            1,
            owner,
            None,
            instance,
            None,
        )?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        Ok(Layer {
            hwnd,
            target: factory.CreateDCRenderTarget(&props)?,
            dc: CreateCompatibleDC(None),
            bitmap: None,
            cache: Cache::default(),
        })
    }

    /// Draw the scene (in the view's pixels) and show it, at `alpha`. `at`:
    /// where the view's left and top are on the desktop.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn show(
        &mut self,
        write: &IDWriteFactory,
        scene: &Scene,
        at: (f32, f32),
        scale: f32,
        alpha: f32,
        dark: bool,
    ) -> windows::core::Result<()> {
        // Room for the rings, which lie outside their windows.
        let out = 4.0 * scale;
        let mut all = scene
            .rounds
            .iter()
            .map(|r| {
                Rect::new(
                    r.rect.x - out,
                    r.rect.y - out,
                    r.rect.w + 2.0 * out,
                    r.rect.h + 2.0 * out,
                )
            })
            .chain(scene.chips.iter().map(|c| c.rect))
            .chain(scene.cross.map(|c| c.0));
        let Some(first) = all.next() else {
            self.hide();
            return Ok(());
        };
        let (mut l, mut t) = (first.x, first.y);
        let (mut r, mut b) = (first.x + first.w, first.y + first.h);
        for rect in all {
            l = l.min(rect.x);
            t = t.min(rect.y);
            r = r.max(rect.x + rect.w);
            b = b.max(rect.y + rect.h);
        }
        let (l, t) = (l.floor().max(0.0), t.floor().max(0.0));
        let mut cache = std::mem::take(&mut self.cache);
        let shown = self.paint(
            Rect::new(l, t, r - l, b - t),
            at,
            alpha,
            |target, origin| draw(target, write, scene, origin, scale, 1.0, dark, &mut cache),
        );
        self.cache = cache;
        shown
    }

    /// Show what `with` draws in `area` (in the view's pixels), over everything.
    pub unsafe fn paint(
        &mut self,
        area: Rect,
        at: (f32, f32),
        alpha: f32,
        with: impl FnOnce(&ID2D1RenderTarget, (f32, f32)) -> windows::core::Result<()>,
    ) -> windows::core::Result<()> {
        let (l, t) = (area.x.floor(), area.y.floor());
        let size = SIZE {
            cx: (area.x + area.w - l).ceil().max(1.0) as i32,
            cy: (area.y + area.h - t).ceil().max(1.0) as i32,
        };
        if self
            .bitmap
            .is_none_or(|(_, s)| s.cx != size.cx || s.cy != size.cy)
        {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size.cx,
                    biHeight: -size.cy,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let fresh = CreateDIBSection(self.dc, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            SelectObject(self.dc, fresh);
            if let Some((old, _)) = self.bitmap.replace((fresh, size)) {
                let _ = DeleteObject(old);
            }
        }
        let bounds = RECT {
            left: 0,
            top: 0,
            right: size.cx,
            bottom: size.cy,
        };
        self.target.BindDC(self.dc, &bounds)?;
        let target: ID2D1RenderTarget = self.target.cast()?;
        target.BeginDraw();
        target.Clear(Some(&D2D1_COLOR_F::default()));
        with(&target, (l, t))?;
        target.EndDraw(None, None)?;
        let to = POINT {
            x: (at.0 + l) as i32,
            y: (at.1 + t) as i32,
        };
        let from = POINT::default();
        UpdateLayeredWindow(
            self.hwnd,
            None,
            Some(&to),
            Some(&size),
            self.dc,
            Some(&from),
            COLORREF(0),
            Some(&blend(alpha)),
            ULW_ALPHA,
        )?;
        crate::appear(self.hwnd);
        Ok(())
    }

    /// The pictures kept are of windows gone.
    pub fn forget(&mut self) {
        self.cache.clear();
    }

    /// Only how strongly what it shows is seen.
    pub unsafe fn fade(&self, alpha: f32) {
        let _ = UpdateLayeredWindow(
            self.hwnd,
            None,
            None,
            None,
            None,
            None,
            COLORREF(0),
            Some(&blend(alpha)),
            ULW_ALPHA,
        );
    }

    /// Another layer owned by this window stays over it.
    pub fn window(&self) -> HWND {
        self.hwnd
    }

    pub unsafe fn hide(&self) {
        let _ = ShowWindow(self.hwnd, SW_HIDE);
    }
}

fn blend(alpha: f32) -> BLENDFUNCTION {
    BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: (alpha.clamp(0.0, 1.0) * 255.0) as u8,
        AlphaFormat: AC_SRC_ALPHA as u8,
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(h, msg, w, l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filling_ring_starts_at_the_top_and_goes_clockwise() {
        let r = Rect::new(0.0, 0.0, 100.0, 100.0);
        let end = |part| *around(r, 0.0, part).last().unwrap();
        assert_eq!(around(r, 0.0, 0.5)[0], (50.0, 0.0));
        let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() + (a.1 - b.1).abs() < 0.1;
        assert!(near(end(0.25), (100.0, 50.0)));
        assert!(near(end(0.5), (50.0, 100.0)));
        assert!(near(end(1.0), (50.0, 0.0)));
    }
}
