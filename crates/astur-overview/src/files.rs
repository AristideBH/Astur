//! Files and folders dragged from another app. Nothing is ever taken: a
//! release is refused, so the source neither moves nor copies them. Where
//! they are is posted to the window: `wparam` 1 over it, 0 gone.

use crate::drag_card::{self, Look};
use windows::core::implement;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, IDropTargetHelper};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_FILES: u32 = WM_APP + 2;

thread_local! {
    static LOOK: std::cell::Cell<Look> = const {
        std::cell::Cell::new(Look { dark: true, tint: 0.8, scale: 1.0 })
    };
}

/// How the card over our windows is drawn, from the view's own settings.
pub fn look(look: Look) {
    LOOK.set(look);
}

#[implement(IDropTarget)]
struct Target {
    window: HWND,
    files: std::cell::Cell<bool>,
    /// Draws what the source carries over this window: a target that does not
    /// pass the drag on to it has no picture nor label under the pointer.
    image: Option<IDropTargetHelper>,
    /// Files under our card instead: Windows' picture is not asked for.
    card: std::cell::Cell<bool>,
}

fn image() -> Option<IDropTargetHelper> {
    unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() }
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
        let p = POINT { x: at.x, y: at.y };
        // No window: a test, with no screen to draw on.
        self.card.set(
            files
                && !self.window.0.is_null()
                && data.is_some_and(|d| unsafe {
                    drag_card::carry(&drag_card::files(d), p, LOOK.get())
                }),
        );
        unsafe {
            *effect = DROPEFFECT_NONE;
            if let (false, Some(image), Some(data)) = (self.card.get(), &self.image, data) {
                let _ = image.DragEnter(self.window, data, &p, DROPEFFECT_NONE);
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
        if self.files.get() {
            self.tell(Some(at));
        }
        unsafe {
            *effect = DROPEFFECT_NONE;
            let p = POINT { x: at.x, y: at.y };
            if self.card.get() {
                drag_card::at(p);
            } else if let Some(image) = &self.image {
                let _ = image.DragOver(&p, DROPEFFECT_NONE);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.tell(None);
        if self.card.take() {
            unsafe { drag_card::end() };
        } else if let Some(image) = &self.image {
            let _ = unsafe { image.DragLeave() };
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
        self.tell(None);
        unsafe {
            *effect = DROPEFFECT_NONE;
            if self.card.take() {
                drag_card::end();
            } else if let (Some(image), Some(data)) = (&self.image, data) {
                let _ = image.Drop(data, &POINT { x: at.x, y: at.y }, DROPEFFECT_NONE);
            }
        }
        Ok(())
    }
}

pub unsafe fn register(window: HWND) -> windows::core::Result<()> {
    let target: IDropTarget = Target {
        window,
        files: Default::default(),
        image: image(),
        card: Default::default(),
    }
    .into();
    RegisterDragDrop(window, &target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::HSTRING;
    use windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName};
    use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE};

    /// A real file's data object, as Explorer hands it over: heard, and
    /// refused. With no window the message stays on this thread.
    #[test]
    fn a_real_file_is_heard_and_never_taken() {
        unsafe {
            OleInitialize(None).unwrap();
            let file = std::env::current_exe().unwrap();
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(file.as_os_str()), None).unwrap();
            let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).unwrap();
            let target: IDropTarget = Target {
                window: HWND::default(),
                files: Default::default(),
                image: image(),
                card: Default::default(),
            }
            .into();
            let next = || {
                let mut msg = MSG::default();
                PeekMessageW(&mut msg, None, WM_FILES, WM_FILES, PM_REMOVE)
                    .as_bool()
                    .then_some(msg.wParam.0)
            };
            let mut effect = DROPEFFECT_COPY;
            let at = POINTL { x: 5, y: 6 };
            target
                .DragEnter(&data, MODIFIERKEYS_FLAGS(0), at, &mut effect)
                .unwrap();
            assert_eq!((next(), effect), (Some(1), DROPEFFECT_NONE));
            effect = DROPEFFECT_MOVE;
            target
                .Drop(&data, MODIFIERKEYS_FLAGS(0), at, &mut effect)
                .unwrap();
            assert_eq!((next(), effect), (Some(0), DROPEFFECT_NONE));
        }
    }
}
