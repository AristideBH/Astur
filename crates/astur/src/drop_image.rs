//! A drag over Astur's own surfaces (the drawer's dim): nothing is taken, but
//! the picture and label the source carries stay under the pointer. A window
//! with no drop target, or one that does not pass the drag on to
//! `IDropTargetHelper`, has them vanish over it.

use crate::{log_on, log_push, LOG_ERROR};
use windows::core::implement;
use windows::Win32::Foundation::{HWND, POINT, POINTL};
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
                let _ = self.image.DragEnter(self.window, data, &p, DROPEFFECT_NONE);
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
            let _ = self
                .image
                .DragOver(&POINT { x: at.x, y: at.y }, DROPEFFECT_NONE);
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        let _ = unsafe { self.image.DragLeave() };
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
            if let Some(data) = data {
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
    let target: IDropTarget = Refuse { window, image }.into();
    RegisterDragDrop(window, &target)
}
