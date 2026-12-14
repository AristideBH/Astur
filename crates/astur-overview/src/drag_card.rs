//! The card that follows files dragged over our own windows, in place of
//! Windows' picture: the fly-outs' acrylic (the host backdrop, tinted), the
//! file's icon and name, and what resting here does. One card per thread: the
//! one whose windows are the drop targets.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Instant;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::System::DispatcherQueueController;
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
use windows::Win32::System::Ole::{ReleaseStgMedium, CF_HDROP};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionColorBrush, CompositionRoundedRectangleGeometry, Compositor, ContainerVisual,
    SpriteVisual,
};

/// What resting here does, as a symbol.
// The drawer alone closes, the view alone grows and opens: each has both.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Glyph {
    Open,
    Grow,
    Workspace,
    Refused,
    Close,
}

/// Fluent's 20 px symbols (MIT, Microsoft), in `Glyph`'s order.
const GLYPHS: [&str; 5] = [
    "M6 4C4.89543 4 4 4.89543 4 6V14C4 15.1046 4.89543 16 6 16H14C15.1046 16 16 15.1046 16 14V11.5C16 11.2239 16.2239 11 16.5 11C16.7761 11 17 11.2239 17 11.5V14C17 15.6569 15.6569 17 14 17H6C4.34315 17 3 15.6569 3 14V6C3 4.34315 4.34315 3 6 3H8.5C8.77614 3 9 3.22386 9 3.5C9 3.77614 8.77614 4 8.5 4H6ZM11 3.5C11 3.22386 11.2239 3 11.5 3H16.5C16.7761 3 17 3.22386 17 3.5V8.5C17 8.77614 16.7761 9 16.5 9C16.2239 9 16 8.77614 16 8.5V4.70711L11.8536 8.85355C11.6583 9.04882 11.3417 9.04882 11.1464 8.85355C10.9512 8.65829 10.9512 8.34171 11.1464 8.14645L15.2929 4H11.5C11.2239 4 11 3.77614 11 3.5Z",
    "M15.5 4C15.7761 4 16 4.22386 16 4.5V10.5C16 10.7761 15.7761 11 15.5 11C15.2239 11 15 10.7761 15 10.5V5.70703L5.70703 15H10.5C10.7761 15 11 15.2239 11 15.5C11 15.7761 10.7761 16 10.5 16H4.5C4.22386 16 4 15.7761 4 15.5V9.5C4 9.22386 4.22386 9 4.5 9C4.77614 9 5 9.22386 5 9.5V14.293L14.293 5H9.5C9.22386 5 9 4.77614 9 4.5C9 4.22386 9.22386 4 9.5 4H15.5Z",
    "M6 3C4.34315 3 3 4.34315 3 6V14C3 15.6569 4.34315 17 6 17H14C15.6569 17 17 15.6569 17 14V6C17 4.34315 15.6569 3 14 3H6ZM4 6C4 4.89543 4.89543 4 6 4H14C15.1046 4 16 4.89543 16 6L4 6ZM4 7H16V14C16 15.1046 15.1046 16 14 16H6C4.89543 16 4 15.1046 4 14V7Z",
    "M18 10C18 14.4183 14.4183 18 10 18C5.58172 18 2 14.4183 2 10C2 5.58172 5.58172 2 10 2C14.4183 2 18 5.58172 18 10ZM17 10C17 8.24696 16.3556 6.64442 15.2907 5.41636L5.41636 15.2907C6.64442 16.3556 8.24696 17 10 17C13.866 17 17 13.866 17 10ZM4.70925 14.5836L14.5836 4.70925C13.3556 3.6444 11.753 3 10 3C6.13401 3 3 6.13401 3 10C3 11.753 3.6444 13.3556 4.70925 14.5836Z",
    "M18 5.5C18 7.98528 15.9853 10 13.5 10C11.0147 10 9 7.98528 9 5.5C9 3.01472 11.0147 1 13.5 1C15.9853 1 18 3.01472 18 5.5ZM15.3536 4.35355C15.5488 4.15829 15.5488 3.84171 15.3536 3.64645C15.1583 3.45118 14.8417 3.45118 14.6464 3.64645L13.5 4.79289L12.3536 3.64645C12.1583 3.45118 11.8417 3.45118 11.6464 3.64645C11.4512 3.84171 11.4512 4.15829 11.6464 4.35355L12.7929 5.5L11.6464 6.64645C11.4512 6.84171 11.4512 7.15829 11.6464 7.35355C11.8417 7.54882 12.1583 7.54882 12.3536 7.35355L13.5 6.20711L14.6464 7.35355C14.8417 7.54882 15.1583 7.54882 15.3536 7.35355C15.5488 7.15829 15.5488 6.84171 15.3536 6.64645L14.2071 5.5L15.3536 4.35355ZM17 9.74284C16.6929 9.99647 16.3578 10.2174 16 10.4003L16 11H12.5C12.2239 11 12 11.2239 12 11.5C12 12.6046 11.1046 13.5 10 13.5C8.89543 13.5 8 12.6046 8 11.5C8 11.2239 7.77614 11 7.5 11H4V8H8.59971C8.43777 7.68321 8.30564 7.34864 8.20703 7H4C4 5.89543 4.89543 5 6 5H8.02242C8.05337 4.65659 8.11588 4.32228 8.20703 4H6C4.34315 4 3 5.34315 3 7V15C3 16.6569 4.34315 18 6 18H14C15.6569 18 17 16.6569 17 15V9.74284ZM16 15C16 16.1046 15.1046 17 14 17H6C4.89543 17 4 16.1046 4 15V12H7.04148C7.27952 13.4189 8.5135 14.5 10 14.5C11.4865 14.5 12.7205 13.4189 12.9585 12H16V15Z",
];

/// The bar's: how dark its glass is, and the screen's scale.
#[derive(Clone, Copy)]
pub struct Look {
    pub dark: bool,
    pub tint: f32,
    pub scale: f32,
}

// Windows' own picture, measured on a capture of it at 175 %: 161 x 48, the
// icon 10 in and 32 wide, the text 52 in, the second line's 69.
/// The widest a long name makes the card, and the narrowest.
const MOST_W: f32 = 320.0;
const LEAST_W: f32 = 120.0;
const SIZE_H: f32 = 48.0;
/// The corner of Windows' picture (read off the capture, to a pixel or so).
const RADIUS: f32 = 4.0;
/// Right of the longest line (guessed: Windows' card keeps about this).
const AFTER: f32 = 14.0;
const NAME_X: f32 = 52.0;
const LINE_X: f32 = 69.0;
const ENTER_MS: f32 = 140.0;
const CHANGE_MS: f32 = 140.0;
const TICK: usize = 1;

type Said = (Glyph, String, bool);

struct Carried {
    name: String,
    more: usize,
    icon: Option<IWICFormatConverter>,
    look: Look,
    at: POINT,
    now: Option<Said>,
    was: Option<Said>,
    changed: Instant,
    born: Option<Instant>,
    /// The width it glides from and to, with the line's change.
    wide: (f32, f32),
}

impl Carried {
    fn width(&self) -> f32 {
        let (from, to) = self.wide;
        from + (to - from) * eased(self.changed, CHANGE_MS)
    }
}

struct Card {
    back: HWND,
    front: HWND,
    // Kept alive with the windows.
    _queue: DispatcherQueueController,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    glass: SpriteVisual,
    shade: SpriteVisual,
    tint: CompositionColorBrush,
    clip: CompositionRoundedRectangleGeometry,
    factory: ID2D1Factory,
    target: ID2D1DCRenderTarget,
    write: IDWriteFactory,
    wic: IWICImagingFactory,
    dc: HDC,
    bitmap: Option<(HBITMAP, SIZE)>,
    glyphs: Vec<ID2D1PathGeometry>,
    carried: Option<Carried>,
}

thread_local! {
    static CARD: RefCell<Option<Card>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Card) -> R) -> Option<R> {
    CARD.with(|c| c.try_borrow_mut().ok()?.as_mut().map(f))
}

/// The files in a drag, none when it carries something else.
pub unsafe fn files(data: &IDataObject) -> Vec<PathBuf> {
    let wanted = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let Ok(mut medium) = data.GetData(&wanted) else {
        return Vec::new();
    };
    let drop = HDROP(medium.u.hGlobal.0);
    let count = DragQueryFileW(drop, u32::MAX, None);
    let paths = (0..count)
        .map(|i| {
            let mut buffer = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
            let len = DragQueryFileW(drop, i, Some(&mut buffer)) as usize;
            PathBuf::from(String::from_utf16_lossy(&buffer[..len]))
        })
        .collect();
    ReleaseStgMedium(&mut medium);
    paths
}

/// Files came over one of our windows. Nothing shows until `say`. False where
/// this Windows cannot make the card: the caller keeps Windows' picture.
pub unsafe fn carry(paths: &[PathBuf], at: POINT, look: Look) -> bool {
    let Some(first) = paths.first() else {
        return false;
    };
    let ready = CARD.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            *c = Card::new().ok();
        }
        c.is_some()
    });
    if !ready {
        return false;
    }
    let name = first
        .file_name()
        .unwrap_or(first.as_os_str())
        .to_string_lossy()
        .into_owned();
    with(|card| {
        let icon = card.icon(first, (32.0 * look.scale).round() as i32).ok();
        card.carried = Some(Carried {
            name: middle(&name, 36),
            more: paths.len() - 1,
            icon,
            look,
            at,
            now: None,
            was: None,
            changed: Instant::now(),
            born: None,
            wide: (0.0, 0.0),
        });
    });
    true
}

/// What resting here does; `waiting` while it is on its way to happen.
pub unsafe fn say(glyph: Glyph, text: &str, waiting: bool) {
    with(|card| {
        let Some(c) = card.carried.as_mut() else {
            return;
        };
        let said = (glyph, text.to_string(), waiting);
        if c.now.as_ref() == Some(&said) {
            return;
        }
        let same = c
            .now
            .as_ref()
            .is_some_and(|n| n.0 == glyph && n.1 == said.1);
        let shown = c.width();
        let name = c.name.clone();
        let was = c.now.replace(said);
        if !same {
            c.was = was;
            c.changed = Instant::now();
        }
        let fits = (NAME_X + card.measure(&name, 12.0))
            .max(LINE_X + card.measure(text, 11.0))
            + AFTER;
        let Some(c) = card.carried.as_mut() else {
            return;
        };
        let to = fits.ceil().clamp(LEAST_W, MOST_W);
        if !same {
            let from = if c.born.is_none() { to } else { shown };
            c.wide = (from, to);
        }
        if c.born.is_none() {
            c.born = Some(Instant::now());
            c.was = None;
            card.show();
        }
        card.draw();
        SetTimer(card.back, TICK, 15, None);
    });
}

/// A card is in hand.
pub fn up() -> bool {
    with(|card| card.carried.is_some()).unwrap_or(false)
}

/// The pointer moved.
pub unsafe fn at(point: POINT) {
    with(|card| {
        let Some(c) = card.carried.as_mut() else {
            return;
        };
        c.at = point;
        if c.born.is_some() {
            card.place();
        }
    });
}

/// The files left, or were let go.
pub unsafe fn end() {
    with(|card| {
        if card.carried.take().is_some() {
            let _ = KillTimer(card.back, TICK);
            let _ = ShowWindow(card.front, SW_HIDE);
            let _ = ShowWindow(card.back, SW_HIDE);
        }
    });
}

/// A long name keeps its start and its end.
fn middle(name: &str, most: usize) -> String {
    let count = name.chars().count();
    if count <= most {
        return name.to_string();
    }
    let tail = most / 3;
    let head: String = name.chars().take(most - tail - 1).collect();
    let end: String = name.chars().skip(count - tail).collect();
    format!("{head}\u{2026}{end}")
}

/// The absolute commands M, H, V, L, C and Z, all those symbols use.
unsafe fn outline(factory: &ID2D1Factory, text: &str) -> windows::core::Result<ID2D1PathGeometry> {
    let spaced: String = text
        .chars()
        .map(|c| match c {
            'M' | 'H' | 'V' | 'L' | 'C' | 'Z' => format!(" {c} "),
            c => c.to_string(),
        })
        .collect();
    let path = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    sink.SetFillMode(D2D1_FILL_MODE_WINDING);
    let mut words = spaced.split_whitespace();
    let (mut x, mut y) = (0.0, 0.0);
    let mut open = false;
    let p = |x: f32, y: f32| D2D_POINT_2F { x, y };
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
            "M" => {
                if std::mem::replace(&mut open, true) {
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                }
                (x, y) = (n[0], n[1]);
                sink.BeginFigure(p(x, y), D2D1_FIGURE_BEGIN_FILLED);
            }
            "L" | "H" | "V" => {
                (x, y) = match command {
                    "H" => (n[0], y),
                    "V" => (x, n[0]),
                    _ => (n[0], n[1]),
                };
                sink.AddLine(p(x, y));
            }
            "C" => {
                (x, y) = (n[4], n[5]);
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: p(n[0], n[1]),
                    point2: p(n[2], n[3]),
                    point3: p(x, y),
                });
            }
            "Z" => {
                if std::mem::take(&mut open) {
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                }
            }
            _ => {}
        }
    }
    if open {
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
    }
    sink.Close()?;
    Ok(path)
}

fn eased(since: Instant, ms: f32) -> f32 {
    let t = (since.elapsed().as_secs_f32() * 1000.0 / ms).min(1.0);
    1.0 - (1.0 - t).powi(3)
}

impl Card {
    unsafe fn new() -> windows::core::Result<Card> {
        let queue = CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        })?;
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("astur_drag_card");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        });
        let make = |style: WINDOW_EX_STYLE, owner: HWND, title: PCWSTR| {
            CreateWindowExW(
                style | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                class,
                title,
                WS_POPUP,
                0,
                0,
                1,
                1,
                owner,
                None,
                instance,
                None,
            )
        };
        let back = make(
            WS_EX_NOREDIRECTIONBITMAP,
            HWND::default(),
            w!("Drag card glass"),
        )?;
        // Owned, so it stays over the glass; the pointer goes through.
        let front = make(WS_EX_LAYERED | WS_EX_TRANSPARENT, back, w!("Drag card"))?;
        let on = TRUE;
        DwmSetWindowAttribute(
            back,
            DWMWA_USE_HOSTBACKDROPBRUSH,
            &on as *const BOOL as *const core::ffi::c_void,
            std::mem::size_of::<BOOL>() as u32,
        )?;
        // The corner is ours, the fly-outs' 12.
        let square = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            back,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &square as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&square) as u32,
        );
        let compositor = Compositor::new()?;
        let target = compositor
            .cast::<ICompositorDesktopInterop>()?
            .CreateDesktopWindowTarget(back, true)?;
        let root = compositor.CreateContainerVisual()?;
        let glass = compositor.CreateSpriteVisual()?;
        glass.SetBrush(&compositor.CreateHostBackdropBrush()?)?;
        let shade = compositor.CreateSpriteVisual()?;
        let tint = compositor.CreateColorBrush()?;
        shade.SetBrush(&tint)?;
        root.Children()?.InsertAtTop(&glass)?;
        root.Children()?.InsertAtTop(&shade)?;
        let clip = compositor.CreateRoundedRectangleGeometry()?;
        root.SetClip(&compositor.CreateGeometricClipWithGeometry(&clip)?)?;
        target.SetRoot(&root)?;
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dc_target = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        })?;
        let glyphs = GLYPHS
            .iter()
            .map(|g| outline(&factory, g))
            .collect::<windows::core::Result<Vec<_>>>()?;
        Ok(Card {
            back,
            front,
            _queue: queue,
            _target: target,
            root,
            glass,
            shade,
            tint,
            clip,
            target: dc_target,
            factory,
            write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
            wic: CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?,
            dc: CreateCompatibleDC(None),
            bitmap: None,
            glyphs,
            carried: None,
        })
    }

    /// The icon Explorer shows for it, never a thumbnail: that may be slow.
    unsafe fn icon(
        &self,
        path: &std::path::Path,
        side: i32,
    ) -> windows::core::Result<IWICFormatConverter> {
        let item: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let picture = item.GetImage(SIZE { cx: side, cy: side }, SIIGBF_ICONONLY)?;
        let converted = (|| {
            let copy = self.wic.CreateBitmapFromHBITMAP(
                picture,
                HPALETTE::default(),
                WICBitmapUsePremultipliedAlpha,
            )?;
            let converter = self.wic.CreateFormatConverter()?;
            converter.Initialize(
                &copy,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            Ok(converter)
        })();
        let _ = DeleteObject(picture);
        converted
    }

    /// A line's width at `px`, in logical units.
    unsafe fn measure(&self, text: &str, px: f32) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let width = || -> windows::core::Result<f32> {
            let format = self.write.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                px,
                w!(""),
            )?;
            let layout = self
                .write
                .CreateTextLayout(&wide, &format, 2000.0, 100.0)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Ok(metrics.widthIncludingTrailingWhitespace)
        };
        width().unwrap_or(MOST_W)
    }

    /// The glass to the card's width of the moment, placed by the pointer.
    unsafe fn shape(&mut self) {
        let Some(c) = self.carried.as_ref() else {
            return;
        };
        let s = c.look.scale;
        let size = Vector2 {
            X: (c.width() * s).round(),
            Y: (SIZE_H * s).round(),
        };
        let _ = self.root.SetSize(size);
        let _ = self.glass.SetSize(size);
        let _ = self.shade.SetSize(size);
        let _ = self.clip.SetSize(size);
        let _ = self.clip.SetCornerRadius(Vector2 {
            X: RADIUS * s,
            Y: RADIUS * s,
        });
        self.place();
    }

    /// The glass to the look's size and colour, the windows up.
    unsafe fn show(&mut self) {
        let Some(c) = self.carried.as_ref() else {
            return;
        };
        let v = if c.look.dark { 0x10 } else { 0xf3 };
        let _ = self.tint.SetColor(Color {
            A: (c.look.tint.clamp(0.0, 1.0) * 255.0) as u8,
            R: v,
            G: v,
            B: v,
        });
        let _ = self.root.SetOpacity(0.0);
        self.shape();
    }

    /// Below and right of the pointer, on the other side at a screen's edge.
    unsafe fn place(&mut self) {
        let Some(c) = self.carried.as_ref() else {
            return;
        };
        let s = c.look.scale;
        let (w, h) = ((c.width() * s).round() as i32, (SIZE_H * s).round() as i32);
        let off = (16.0 * s) as i32;
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(
            MonitorFromPoint(c.at, MONITOR_DEFAULTTONEAREST),
            &mut info,
        );
        let (mut x, mut y) = (c.at.x + off, c.at.y + off);
        if x + w > info.rcMonitor.right {
            x = c.at.x - off - w;
        }
        if y + h > info.rcMonitor.bottom {
            y = c.at.y - off - h;
        }
        // The front is owned: it goes wherever the glass goes in the pile.
        let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
        let _ = SetWindowPos(self.back, HWND_TOPMOST, x, y, w, h, flags);
        let _ = SetWindowPos(self.front, HWND_TOPMOST, x, y, w, h, flags | SWP_NOOWNERZORDER);
    }

    /// One frame; false once nothing moves.
    unsafe fn draw(&mut self) -> bool {
        let Some(born) = self.carried.as_ref().and_then(|c| c.born) else {
            return false;
        };
        let enter = eased(born, ENTER_MS);
        let _ = self.root.SetOpacity(enter);
        self.shape();
        let _ = self.frame(enter);
        self.carried.as_ref().is_some_and(|c| {
            enter < 1.0
                || c.changed.elapsed().as_secs_f32() * 1000.0 < CHANGE_MS
                || c.now.as_ref().is_some_and(|n| n.2)
        })
    }

    unsafe fn frame(&mut self, alpha: f32) -> windows::core::Result<()> {
        let Some(c) = self.carried.as_ref() else {
            return Ok(());
        };
        let s = c.look.scale;
        let size = SIZE {
            cx: (c.width() * s).round() as i32,
            cy: (SIZE_H * s).round() as i32,
        };
        if self
            .bitmap
            .is_none_or(|(_, b)| b.cx != size.cx || b.cy != size.cy)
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
        let ink = |a: f32| {
            let v = if c.look.dark { 1.0 } else { 0.0 };
            D2D1_COLOR_F { r: v, g: v, b: v, a }
        };
        let format = |px: f32| -> windows::core::Result<IDWriteTextFormat> {
            let f = self.write.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                px * s,
                w!(""),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(f)
        };
        let (large, small) = (format(12.0)?, format(11.0)?);
        let right = c.width() - AFTER + 4.0;
        target.BeginDraw();
        target.Clear(Some(&D2D1_COLOR_F::default()));
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush = target.CreateSolidColorBrush(&ink(0.07), None)?;
        let write = |text: &str, x: f32, y: f32, f: &IDWriteTextFormat, a: f32| {
            brush.SetColor(&ink(a));
            let wide: Vec<u16> = text.encode_utf16().collect();
            target.DrawText(
                &wide,
                f,
                &D2D_RECT_F {
                    left: x * s,
                    top: y * s,
                    right: right * s,
                    bottom: (y + 18.0) * s,
                },
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        };
        // The fly-outs' stroke.
        target.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 0.5,
                    top: 0.5,
                    right: size.cx as f32 - 0.5,
                    bottom: size.cy as f32 - 0.5,
                },
                radiusX: RADIUS * s,
                radiusY: RADIUS * s,
            },
            &brush,
            1.0,
            None,
        );
        if let Some(icon) = &c.icon {
            let picture = target.CreateBitmapFromWicBitmap(icon, None)?;
            target.DrawBitmap(
                &picture,
                Some(&D2D_RECT_F {
                    left: 10.0 * s,
                    top: 8.0 * s,
                    right: 42.0 * s,
                    bottom: 40.0 * s,
                }),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        if c.more > 0 {
            // How many more, on the icon.
            brush.SetColor(&ink(0.92));
            let badge = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 27.0 * s,
                    top: 29.0 * s,
                    right: 46.0 * s,
                    bottom: 43.0 * s,
                },
                radiusX: 7.0 * s,
                radiusY: 7.0 * s,
            };
            target.FillRoundedRectangle(&badge, &brush);
            let v = if c.look.dark { 0.06 } else { 0.96 };
            brush.SetColor(&D2D1_COLOR_F {
                r: v,
                g: v,
                b: v,
                a: 1.0,
            });
            let number = format(10.0)?;
            number.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            number.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let wide: Vec<u16> = format!("+{}", c.more.min(99)).encode_utf16().collect();
            target.DrawText(
                &wide,
                &number,
                &badge.rect,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        write(&c.name, NAME_X, 9.0, &large, 0.96);
        // The line that changes: the old one up and out, the new one up and in.
        let e = if c.was.is_some() {
            eased(c.changed, CHANGE_MS)
        } else {
            1.0
        };
        let beat = c.changed.elapsed().as_secs_f32() * std::f32::consts::TAU / 0.9;
        let line = |said: &Said, shift: f32, a: f32, grown: f32| {
            let (glyph, text, waiting) = said;
            // While it is on its way, the symbol leans towards it.
            let lean = if *waiting {
                (1.0 - beat.cos()) * 0.75
            } else {
                0.0
            };
            let (dx, dy) = match glyph {
                Glyph::Open => (lean * 0.7, -lean * 0.7),
                Glyph::Close => (0.0, lean),
                _ => (0.0, -lean),
            };
            // A box of twenty drawn at twelve, grown about its middle.
            let k = 0.6 * grown * s;
            target.SetTransform(&Matrix3x2 {
                M11: k,
                M12: 0.0,
                M21: 0.0,
                M22: k,
                M31: (58.0 + dx) * s - 10.0 * k,
                M32: (32.5 + shift + dy) * s - 10.0 * k,
            });
            brush.SetColor(&ink(0.72 * a));
            let index = *glyph as usize;
            target.FillGeometry(&self.glyphs[index], &brush, None);
            target.SetTransform(&Matrix3x2::identity());
            write(text, LINE_X, 25.0 + shift, &small, 0.72 * a);
        };
        if e < 1.0 {
            if let Some(was) = &c.was {
                line(was, -5.0 * e, 1.0 - e, 1.0);
            }
        }
        if let Some(now) = &c.now {
            line(now, 5.0 * (1.0 - e), e, 0.7 + 0.3 * e);
        }
        target.EndDraw(None, None)?;
        let from = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: (alpha * 255.0) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(
            self.front,
            None,
            None,
            Some(&size),
            self.dc,
            Some(&from),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )?;
        // The factory outlives its pictures.
        let _ = &self.factory;
        Ok(())
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_TIMER if w.0 == TICK => {
            if with(|card| card.draw()) == Some(false) {
                let _ = KillTimer(h, TICK);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, w, l),
    }
}
