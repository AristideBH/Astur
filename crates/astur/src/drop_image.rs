//! A drag over Astur's own surfaces (the drawer's dim): nothing is taken, but
//! the picture and label the source carries stay under the pointer. A window
//! with no drop target, or one that does not pass the drag on to
//! `IDropTargetHelper`, has them vanish over it.

use crate::drag_card::{self, Glyph, Look};
use crate::{log_on, log_push, LOG_ERROR};
use windows::core::implement;
use std::sync::atomic::Ordering;
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::System::Com::{CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, DROPEFFECT, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, IDropTargetHelper};

#[implement(IDropTarget)]
struct Refuse {
    window: HWND,
    image: IDropTargetHelper,
    /// Files under our card instead: Windows' picture is not asked for.
    card: std::cell::Cell<bool>,
}

/// The bar's glass: its tint from its settings, 0.8 without them.
fn look(at: POINT) -> Look {
    let tint = std::env::var_os("LOCALAPPDATA")
        .and_then(|d| std::fs::read(std::path::Path::new(&d).join("YASB/dock.json")).ok())
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["tint"].as_f64())
        .unwrap_or(0.8) as f32;
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    Look {
        dark: !crate::THEME_LIGHT.load(Ordering::Relaxed),
        tint,
        scale: x as f32 / 96.0,
    }
}

/// What files resting on the dim do (see `drawer::drag_tick`).
unsafe fn say() {
    if crate::drawer::drag_armed() {
        drag_card::say(Glyph::Close, "Rester pour fermer le tiroir", true);
    } else {
        drag_card::say(Glyph::Refused, "Pas de d\u{e9}p\u{f4}t ici", false);
    }
}

impl IDropTarget_Impl for Refuse_Impl {
    fn DragEnter(
        &self,
        data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe {
            *effect = DROPEFFECT_NONE;
            if let Some(data) = data {
                let p = POINT { x: at.x, y: at.y };
                self.card
                    .set(drag_card::carry(&drag_card::files(data), p, look(p)));
                if self.card.get() {
                    say();
                } else {
                    let _ = self.image.DragEnter(self.window, data, &p, DROPEFFECT_NONE);
                }
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe {
            *effect = DROPEFFECT_NONE;
            let p = POINT { x: at.x, y: at.y };
            if self.card.get() {
                drag_card::at(p);
                say();
            } else {
                let _ = self.image.DragOver(&p, DROPEFFECT_NONE);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        if self.card.take() {
            unsafe { drag_card::end() };
        } else {
            let _ = unsafe { self.image.DragLeave() };
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe {
            *effect = DROPEFFECT_NONE;
            if self.card.take() {
                drag_card::end();
            } else if let Some(data) = data {
                let p = POINT { x: at.x, y: at.y };
                let _ = self.image.Drop(data, &p, DROPEFFECT_NONE);
            }
        }
        Ok(())
    }
}

/// On the thread that pumps `window`'s messages, which it makes an OLE one.
pub(crate) unsafe fn keep_over(window: HWND) {
    if let Err(e) = register(window) {
        log_error!("a dragged picture will not show over {window:?}: {e}");
    }
}

unsafe fn register(window: HWND) -> windows::core::Result<()> {
    OleInitialize(None)?;
    let image = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER)?;
    let target: IDropTarget = Refuse {
        window,
        image,
        card: Default::default(),
    }
    .into();
    RegisterDragDrop(window, &target)
}
