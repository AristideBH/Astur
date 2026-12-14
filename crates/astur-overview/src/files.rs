//! Files and folders dragged from another app. Nothing is ever taken: a
//! release is refused, so the source neither moves nor copies them. Where
//! they are is posted to the window: `wparam` 1 over it, 0 gone.

use windows::core::implement;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_FILES: u32 = WM_APP + 2;

#[implement(IDropTarget)]
struct Target {
    window: HWND,
    files: std::cell::Cell<bool>,
}

impl Target {
    fn tell(&self, at: Option<&POINTL>) {
        let (over, mut p) = match at {
            Some(at) => (1, POINT { x: at.x, y: at.y }),
            None => (0, POINT::default()),
        };
        unsafe {
            if over == 1 {
                let _ = ScreenToClient(self.window, &mut p);
            }
            let l = ((p.y as u16 as u32) << 16) | p.x as u16 as u32;
            let _ = PostMessageW(self.window, WM_FILES, WPARAM(over), LPARAM(l as isize));
        }
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let wanted = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let files = data.is_some_and(|d| unsafe { d.QueryGetData(&wanted) }.0 == 0);
        self.files.set(files);
        if files {
            self.tell(Some(at));
        }
        unsafe { *effect = DROPEFFECT_NONE };
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        if self.files.get() {
            self.tell(Some(at));
        }
        unsafe { *effect = DROPEFFECT_NONE };
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.tell(None);
        Ok(())
    }

    fn Drop(
        &self,
        _data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.tell(None);
        unsafe { *effect = DROPEFFECT_NONE };
        Ok(())
    }
}

pub unsafe fn register(window: HWND) -> windows::core::Result<()> {
    let target: IDropTarget = Target {
        window,
        files: Default::default(),
    }
    .into();
    RegisterDragDrop(window, &target)
}
