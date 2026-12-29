//! OLE file drag source for exporting an existing circle reference to other apps.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::core::{Interface, GUID, PCWSTR};
use windows::Win32::Foundation::{COLORREF, E_FAIL, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{DeleteObject, GetObjectW, BITMAP, HGDIOBJ};
use windows::Win32::System::Com::{CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize, DROPEFFECT_COPY};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CLSID_DragDropHelper, IDragSourceHelper, ILClone, ILFindChild, ILFree, ILRemoveLastID, IShellItemImageFactory, SHCreateDataObject,
    SHCreateItemFromParsingName, SHParseDisplayName, SHDRAGIMAGE, SIIGBF_ICONONLY, SIIGBF_INCACHEONLY, SIIGBF_THUMBNAILONLY,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::DragDetect;

const DRAGDROP_S_DROP: i32 = 0x0004_0100;
const DRAGDROP_S_CANCEL: i32 = 0x0004_0101;
const DRAGDROP_S_USEDEFAULTCURSORS: i32 = 0x0004_0102;
const IDROP_SOURCE: GUID = GUID::from_u128(0x0000012100000000C000000000000046);
const IUNKNOWN: GUID = GUID::from_u128(0x0000000000000000C000000000000046);

#[repr(C)]
struct DropSourceVtable {
    query_interface: unsafe extern "system" fn(*mut DropSource, *const GUID, *mut *mut std::ffi::c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut DropSource) -> u32,
    release: unsafe extern "system" fn(*mut DropSource) -> u32,
    query_continue_drag: unsafe extern "system" fn(*mut DropSource, i32, u32) -> i32,
    give_feedback: unsafe extern "system" fn(*mut DropSource, u32) -> i32,
}

#[repr(C)]
struct DropSource {
    vtable: *const DropSourceVtable,
    references: AtomicU32,
}

static DROP_SOURCE_VTABLE: DropSourceVtable = DropSourceVtable { query_interface, add_ref, release, query_continue_drag, give_feedback };

unsafe extern "system" fn query_interface(this: *mut DropSource, iid: *const GUID, out: *mut *mut std::ffi::c_void) -> i32 {
    if iid.is_null() || out.is_null() {
        return 0x8000_4003u32 as i32; // E_POINTER
    }
    if *iid == IUNKNOWN || *iid == IDROP_SOURCE {
        *out = this.cast();
        add_ref(this);
        0
    } else {
        *out = std::ptr::null_mut();
        0x8000_4002u32 as i32 // E_NOINTERFACE
    }
}

unsafe extern "system" fn add_ref(this: *mut DropSource) -> u32 {
    (*this).references.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn release(this: *mut DropSource) -> u32 {
    (*this).references.fetch_sub(1, Ordering::Release) - 1
}

unsafe extern "system" fn query_continue_drag(this: *mut DropSource, escape: i32, keys: u32) -> i32 {
    let _ = this;
    if escape != 0 {
        DRAGDROP_S_CANCEL
    } else if keys & 1 == 0 {
        // MK_LBUTTON
        DRAGDROP_S_DROP
    } else {
        0 // S_OK: continue
    }
}

unsafe extern "system" fn give_feedback(_this: *mut DropSource, _effect: u32) -> i32 {
    DRAGDROP_S_USEDEFAULTCURSORS
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHDoDragDrop(hwnd: HWND, data: *mut std::ffi::c_void, source: *mut std::ffi::c_void, effect: u32, result: *mut u32) -> i32;
}

/// Shows the file beside the pointer: Explorer's cached thumbnail when there is one,
/// otherwise its icon. Never generates a thumbnail, so no codec or handler is loaded.
unsafe fn attach_drag_image(data: &IDataObject, path: &Path) -> windows::core::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let factory: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)?;
    let size = SIZE { cx: 96, cy: 96 };
    let image = factory.GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_INCACHEONLY).or_else(|_| factory.GetImage(size, SIIGBF_ICONONLY))?;
    let mut bitmap = BITMAP::default();
    GetObjectW(HGDIOBJ(image.0), std::mem::size_of::<BITMAP>() as i32, Some((&mut bitmap as *mut BITMAP).cast()));
    let helper: IDragSourceHelper = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER)?;
    let info = SHDRAGIMAGE {
        sizeDragImage: SIZE { cx: bitmap.bmWidth, cy: bitmap.bmHeight },
        ptOffset: POINT { x: bitmap.bmWidth / 2, y: bitmap.bmHeight / 2 },
        hbmpDragImage: image,
        crColorKey: COLORREF(u32::MAX),
    };
    // The helper owns the bitmap on success.
    helper.InitializeFromBitmap(&info, data).inspect_err(|_| {
        let _ = DeleteObject(HGDIOBJ(image.0));
    })
}

/// Drags the file of a list row if the button moves past the drag threshold.
/// Returns false for a plain click, which the caller must still deliver.
pub fn drag_from_list(list: HWND, point: LPARAM, owner: HWND, path: &Path) -> bool {
    let mut at = windows_sys::Win32::Foundation::POINT { x: crate::win::x_lparam(point), y: crate::win::y_lparam(point) };
    unsafe {
        ClientToScreen(list, &mut at);
        if DragDetect(list, at) == 0 {
            return false;
        }
    }
    if let Err(error) = start(owner, path) {
        crate::dlog!("list file drag failed for {}: {error}", path.display());
    }
    true
}

/// Starts a copy-style OLE drag. The source file and DeskTuk reference are never moved.
pub fn start(owner: HWND, path: &Path) -> windows::core::Result<()> {
    // The app thread is already a COM STA; OleInitialize enables the OLE drag loop.
    unsafe { OleInitialize(None)? };
    let result = unsafe { start_initialized(owner, path) };
    unsafe { OleUninitialize() };
    result
}

unsafe fn start_initialized(owner: HWND, path: &Path) -> windows::core::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut absolute: *mut ITEMIDLIST = std::ptr::null_mut();
    SHParseDisplayName(PCWSTR(path_wide.as_ptr()), None, &mut absolute, 0, None)?;
    if absolute.is_null() {
        return Err(windows::core::Error::from_hresult(E_FAIL));
    }

    let parent = ILClone(absolute);
    if parent.is_null() || ILRemoveLastID(Some(parent)) == false {
        ILFree(Some(absolute));
        if !parent.is_null() {
            ILFree(Some(parent));
        }
        return Err(windows::core::Error::from_hresult(E_FAIL));
    }
    let child = ILFindChild(parent, absolute);
    if child.is_null() {
        ILFree(Some(parent));
        ILFree(Some(absolute));
        return Err(windows::core::Error::from_hresult(E_FAIL));
    }

    let children = [child as *const ITEMIDLIST];
    let data_result: windows::core::Result<IDataObject> = SHCreateDataObject(Some(parent), Some(&children), None);
    ILFree(Some(parent));
    ILFree(Some(absolute));
    let data = data_result?;
    if let Err(error) = attach_drag_image(&data, path) {
        crate::dlog!("drag image unavailable: {error}");
    }

    let mut source = Box::new(DropSource { vtable: &DROP_SOURCE_VTABLE, references: AtomicU32::new(1) });
    let source_ptr: *mut DropSource = &mut *source;
    let mut effect = 0;
    let status = SHDoDragDrop(owner, data.as_raw(), source_ptr.cast(), DROPEFFECT_COPY.0, &mut effect);
    match status {
        0 | DRAGDROP_S_DROP | DRAGDROP_S_CANCEL => Ok(()),
        error => Err(windows::core::Error::from_hresult(windows::core::HRESULT(error))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_data_object_accepts_the_drag_image() {
        unsafe {
            OleInitialize(None).expect("ole");
            let path = std::env::current_exe().expect("fixture path");
            let item: windows::Win32::UI::Shell::IShellItem =
                SHCreateItemFromParsingName(&windows::core::HSTRING::from(path.as_os_str()), None).expect("item");
            let data: IDataObject = item.BindToHandler(None, &windows::Win32::UI::Shell::BHID_DataObject).expect("data");
            attach_drag_image(&data, &path).expect("drag image");
            drop((data, item));
            OleUninitialize();
        }
    }
}
