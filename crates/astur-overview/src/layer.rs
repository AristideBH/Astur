//! The icon and title on each thumbnail. Thumbnails lie over everything their
//! window draws, so these are on a second window over it, clicked through,
//! drawn once the view stands still and only as large as what it shows.

use crate::model::Rect;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::UI::WindowsAndMessaging::*;

/// One window's label: along the foot of the part of its thumbnail in sight.
pub struct Chip<'a> {
    pub rect: Rect,
    pub title: &'a str,
    pub icon: Option<&'a IWICBitmapSource>,
}

/// Where the label of a thumbnail seen at `visible` goes; None: no room.
pub fn place(visible: Rect, scale: f32) -> Option<Rect> {
    let (side, margin) = (28.0 * scale, 6.0 * scale);
    if visible.w < side + margin || visible.h < 48.0 * scale {
        return None;
    }
    Some(Rect::new(
        visible.x + margin / 2.0,
        visible.y + visible.h - side - margin / 2.0,
        visible.w - margin,
        side,
    ))
}

/// Draw the chips, inside BeginDraw, their places moved by `-origin`.
pub unsafe fn draw(
    target: &ID2D1RenderTarget,
    write: &IDWriteFactory,
    format: &IDWriteTextFormat,
    chips: &[Chip],
    origin: (f32, f32),
    scale: f32,
    alpha: f32,
    dark: bool,
    cross: Option<(Rect, bool)>,
) -> windows::core::Result<()> {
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
    let dots = write.CreateEllipsisTrimmingSign(format)?;
    for chip in chips {
        let r = chip.rect.moved(-origin.0, -origin.1);
        let (pad, side) = (4.0 * scale, r.h - 8.0 * scale);
        let room = r.w - side - 3.0 * pad - 2.0 * pad;
        let mut text = None;
        let mut used = 0.0;
        if room > 30.0 * scale {
            let wide: Vec<u16> = chip.title.encode_utf16().collect();
            let layout = write.CreateTextLayout(&wide, format, room, r.h)?;
            layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            layout.SetTrimming(&trimming, &dots)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            used = m.width.min(room).ceil();
            text = Some(layout);
        }
        let width = if text.is_some() {
            side + used + 4.0 * pad
        } else {
            side + 2.0 * pad
        };
        let back = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: r.x,
                top: r.y,
                right: r.x + width,
                bottom: r.y + r.h,
            },
            radiusX: 7.0 * scale,
            radiusY: 7.0 * scale,
        };
        let tone = if dark { 0.08 } else { 0.97 };
        brush.SetColor(&color(tone, tone, tone, 0.86));
        target.FillRoundedRectangle(&back, &brush);
        if let Some(icon) = chip.icon {
            let picture = target.CreateBitmapFromWicBitmap(icon, None)?;
            let at = D2D_RECT_F {
                left: r.x + pad,
                top: r.y + pad,
                right: r.x + pad + side,
                bottom: r.y + pad + side,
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
                    x: r.x + side + 2.0 * pad,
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
}

impl Layer {
    /// Owned by `owner`, so it stays over it.
    pub unsafe fn new(
        owner: HWND,
        instance: HINSTANCE,
        factory: &ID2D1Factory,
        title: &str,
    ) -> windows::core::Result<Layer> {
        let class = w!("astur_overview_trial_labels");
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
        })
    }

    /// Draw `chips` (in the view's pixels) and show them, at `alpha`. `at`:
    /// where the view's left and top are on the desktop.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn show(
        &mut self,
        write: &IDWriteFactory,
        format: &IDWriteTextFormat,
        chips: &[Chip],
        at: (f32, f32),
        scale: f32,
        alpha: f32,
        dark: bool,
        cross: Option<(Rect, bool)>,
    ) -> windows::core::Result<()> {
        let Some(first) = chips.first().map(|c| c.rect).or(cross.map(|c| c.0)) else {
            self.hide();
            return Ok(());
        };
        let (mut l, mut t, mut r, mut b) = (first.x, first.y, 0.0f32, 0.0f32);
        for rect in chips.iter().map(|c| c.rect).chain(cross.map(|c| c.0)) {
            l = l.min(rect.x);
            t = t.min(rect.y);
            r = r.max(rect.x + rect.w);
            b = b.max(rect.y + rect.h);
        }
        self.paint(
            Rect::new(l, t, r - l, b - t),
            at,
            alpha,
            |target, origin| {
                draw(
                    target, write, format, chips, origin, scale, 1.0, dark, cross,
                )
            },
        )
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
        let _ = SetWindowPos(
            self.hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        Ok(())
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
