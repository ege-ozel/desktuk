//! Node items: real files, folders and shortcuts referenced by path.
//!
//! Items are *references*. DeskTuk never moves, renames, deletes or changes the
//! attributes of the underlying file; it only reads shell metadata (display name,
//! icon) and asks the shell to open it.

use std::path::{Path, PathBuf};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::GetProcessId;
use windows_sys::Win32::UI::Controls::{ImageList_GetIcon, HIMAGELIST, ILD_TRANSPARENT};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_PublicDesktop, ILCreateFromPathW, ILFree, SHGetFileInfoW, SHGetIconOverlayIndexW,
    SHGetImageList, SHGetKnownFolderPath, SHOpenFolderAndSelectItems, ShellExecuteExW, IDO_SHGIOI_LINK, SEE_MASK_FLAG_LOG_USAGE,
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHFILEINFOW, SHGFI_DISPLAYNAME, SHGFI_LARGEICON, SHGFI_SYSICONINDEX,
    SHGFI_USEFILEATTRIBUTES, SHIL_EXTRALARGE, SHIL_JUMBO,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON, SW_SHOWNORMAL};

use crate::dlog;
use crate::win::{os_from_pwstr, wide_path};

/// IID_IImageList {46EB5926-582E-4017-9FDF-E8998DAA0950}
const IID_IIMAGELIST: GUID = GUID::from_u128(0x46eb5926_582e_4017_9fdf_e8998daa0950);

pub struct Item {
    pub path: PathBuf,
    pub name: String,
    pub missing: bool,
    sys_index: i32,
    overlay: u32,
    icon: HICON,
}

/// Shell metadata for one path. Plain data so it can be produced on a worker thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub name: String,
    pub missing: bool,
    pub sys_index: i32,
    pub overlay: u32,
}

/// Blocking shell query. Safe to call from any thread that has initialised COM.
pub fn query_meta(path: &Path) -> Meta {
    let missing = !path.exists();
    let w = wide_path(path);
    let mut sfi: SHFILEINFOW = unsafe { std::mem::zeroed() };
    // Deliberately no SHGFI_ICON / SHGFI_OVERLAYINDEX: those make the shell load every
    // registered icon-overlay handler (cloud-sync clients, thumbcache, ...), which pulled
    // ~60 extra DLLs and several MB into the process. The shortcut arrow is added below.
    let mut flags = SHGFI_SYSICONINDEX | SHGFI_DISPLAYNAME | SHGFI_LARGEICON;
    if missing {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
    let ok = unsafe { SHGetFileInfoW(w.as_ptr(), FILE_ATTRIBUTE_NORMAL, &mut sfi, std::mem::size_of::<SHFILEINFOW>() as u32, flags) } != 0;
    let mut name = crate::win::from_wide(&sfi.szDisplayName);
    if name.is_empty() {
        name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    }
    if missing {
        name = format!("{name} (missing)");
    }
    let sys_index = if ok { sfi.iIcon & 0x00ff_ffff } else { 0 };
    let is_link = path.extension().map(|e| e.eq_ignore_ascii_case("lnk")).unwrap_or(false);
    // System "shortcut" overlay only; no third-party handlers are consulted.
    let overlay =
        if is_link { u32::try_from(unsafe { SHGetIconOverlayIndexW(std::ptr::null(), IDO_SHGIOI_LINK as i32) }).unwrap_or(0) } else { 0 };
    dlog!("item loaded path={} name={name:?} icon_index={sys_index} overlay={overlay} missing={missing}", path.display());
    Meta { name, missing, sys_index, overlay }
}

impl Item {
    pub fn placeholder(path: PathBuf) -> Item {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        Item { path, name, missing: false, sys_index: 0, overlay: 0, icon: std::ptr::null_mut() }
    }

    pub fn apply(&mut self, m: Meta) {
        if self.sys_index != m.sys_index || self.overlay != m.overlay {
            self.release_icon();
        }
        self.name = m.name;
        self.missing = m.missing;
        self.sys_index = m.sys_index;
        self.overlay = m.overlay;
    }

    /// Already loaded icon, without shell calls while preparing a drag preview.
    pub fn cached_icon(&self) -> HICON {
        self.icon
    }

    pub fn release_icon(&mut self) {
        if !self.icon.is_null() {
            unsafe { DestroyIcon(self.icon) };
            self.icon = std::ptr::null_mut();
        }
    }

    pub fn set_icon(&mut self, mut icon: LoadedIcon) {
        self.release_icon();
        self.icon = icon.0 as HICON;
        icon.0 = 0;
    }
}

// Shell image-list access can block. Only call this from a COM-initialised worker.
fn system_icon(meta: &Meta, px: i32) -> LoadedIcon {
    let list = if px <= 48 { SHIL_EXTRALARGE } else { SHIL_JUMBO };
    let mut himl: *mut core::ffi::c_void = std::ptr::null_mut();
    let hr = unsafe { SHGetImageList(list as i32, &IID_IIMAGELIST, &mut himl) };
    if hr < 0 || himl.is_null() {
        return LoadedIcon(0);
    }
    unsafe {
        use windows::core::Interface;
        let _owner = windows::core::IUnknown::from_raw(himl);
        let style = ILD_TRANSPARENT | (meta.overlay << 8);
        LoadedIcon(ImageList_GetIcon(himl as HIMAGELIST, meta.sys_index, style) as usize)
    }
}

/// Owned HICON transported as plain data between threads. Dropping an obsolete batch
/// or a failed PostMessage releases every icon, just like closing a ring does.
pub struct LoadedIcon(usize);

impl Drop for LoadedIcon {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { DestroyIcon(self.0 as HICON) };
        }
    }
}

pub struct RingBatch {
    pub request: u64,
    pub px: i32,
    pub entries: Vec<(PathBuf, Meta, LoadedIcon)>,
}

/// Request a bitmap at the actual display size rather than shrinking a padded jumbo
/// image-list cell. This runs only on the loader thread, never on the UI thread.
fn sized_icon(path: &Path, px: i32) -> LoadedIcon {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY, SIIGBF_SCALEUP};
    use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, GetObjectW, BITMAP};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};
    let w = wide_path(path);
    unsafe {
        let Ok(factory) = SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(PCWSTR(w.as_ptr()), None) else {
            return LoadedIcon(0);
        };
        let Ok(image) = factory.GetImage(SIZE { cx: px, cy: px }, SIIGBF_ICONONLY | SIIGBF_SCALEUP) else {
            return LoadedIcon(0);
        };
        let mut bitmap: BITMAP = std::mem::zeroed();
        let mut icon = std::ptr::null_mut();
        if GetObjectW(image.0, std::mem::size_of::<BITMAP>() as i32, (&mut bitmap as *mut BITMAP).cast()) != 0
            && (1..=512).contains(&bitmap.bmWidth)
            && (1..=512).contains(&bitmap.bmHeight)
        {
            let zeros = vec![0u8; ((bitmap.bmWidth as usize).div_ceil(16) * 2) * bitmap.bmHeight as usize];
            let mask = CreateBitmap(bitmap.bmWidth, bitmap.bmHeight, 1, 1, zeros.as_ptr().cast());
            if !mask.is_null() {
                let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: image.0 };
                icon = CreateIconIndirect(&info);
                DeleteObject(mask);
            }
        }
        DeleteObject(image.0);
        LoadedIcon(icon as usize)
    }
}

struct RingLoad {
    controller: usize,
    paths: Vec<PathBuf>,
    px: i32,
    request: u64,
    revision: u64,
}

#[derive(Default)]
struct RingLoadQueue {
    running: bool,
    pending: Option<RingLoad>,
    revision: u64,
}

impl RingLoadQueue {
    fn submit(&mut self, mut job: RingLoad) -> bool {
        self.revision = self.revision.wrapping_add(1);
        job.revision = self.revision;
        self.pending = Some(job); // newest page replaces older queued pages
        let start = !self.running;
        self.running = true;
        start
    }

    fn next(&mut self) -> Option<RingLoad> {
        let job = self.pending.take();
        if job.is_none() {
            self.running = false;
        }
        job
    }

    fn cancel(&mut self) {
        self.pending = None;
        self.revision = self.revision.wrapping_add(1);
    }
}

static RING_LOADS: std::sync::Mutex<RingLoadQueue> = std::sync::Mutex::new(RingLoadQueue { running: false, pending: None, revision: 0 });

pub fn cancel_ring_loader() {
    if let Ok(mut queue) = RING_LOADS.lock() {
        queue.cancel();
    }
}

pub fn spawn_ring_loader(controller: HWND, paths: Vec<PathBuf>, px: i32, request: u64) {
    if paths.is_empty() {
        return;
    }
    let start = RING_LOADS
        .lock()
        .map(|mut queue| queue.submit(RingLoad { controller: controller as usize, paths, px, request, revision: 0 }))
        .unwrap_or(false);
    if start && std::thread::Builder::new().name("circle-icons".into()).spawn(run_ring_loader).is_err() {
        if let Ok(mut queue) = RING_LOADS.lock() {
            queue.running = false;
            queue.cancel();
        }
        dlog!("ring icon worker could not start");
    }
}

fn current_ring_load(revision: u64) -> bool {
    RING_LOADS.lock().map(|q| q.revision == revision).unwrap_or(false)
}

fn run_ring_loader() {
    unsafe {
        use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        let hr = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        loop {
            let job = RING_LOADS.lock().ok().and_then(|mut q| q.next());
            let Some(job) = job else { break };
            let mut entries = Vec::with_capacity(job.paths.len());
            for p in job.paths {
                if !current_ring_load(job.revision) {
                    break;
                }
                let meta = query_meta(&p);
                let icon = if hr >= 0 { sized_icon(&p, job.px) } else { LoadedIcon(0) };
                let icon = if icon.0 == 0 && hr >= 0 { system_icon(&meta, job.px) } else { icon };
                entries.push((p, meta, icon));
            }
            if current_ring_load(job.revision) {
                let raw = Box::into_raw(Box::new(RingBatch { request: job.request, px: job.px, entries }));
                if windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                    job.controller as HWND,
                    crate::app::WM_APP_RING_LOADED,
                    0,
                    raw as isize,
                ) == 0
                {
                    drop(Box::from_raw(raw));
                }
            }
        }
        if hr >= 0 {
            CoUninitialize();
        }
    }
}

/// Queries `paths` on a worker thread and posts the result to `controller`.
pub fn spawn_loader(controller: HWND, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let ctl = controller as usize; // HWND is not Send
    let worker = std::thread::Builder::new().name("panel-icons".into()).spawn(move || unsafe {
        let hr = windows_sys::Win32::System::Com::CoInitializeEx(
            std::ptr::null(),
            windows_sys::Win32::System::Com::COINIT_APARTMENTTHREADED as u32,
        );
        if hr < 0 {
            return;
        }
        let metas: Vec<(PathBuf, Meta, LoadedIcon)> = paths
            .into_iter()
            .map(|p| {
                let m = query_meta(&p);
                let icon = system_icon(&m, 96);
                (p, m, icon)
            })
            .collect();
        let raw = Box::into_raw(Box::new(metas));
        let ok = windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(ctl as HWND, crate::app::WM_APP_ITEMS_LOADED, 0, raw as isize);
        if ok == 0 {
            drop(Box::from_raw(raw)); // controller gone (shutting down)
        }
        windows_sys::Win32::System::Com::CoUninitialize();
    });
    if let Err(error) = worker {
        dlog!("panel icon worker failed: {error}");
    }
}
/// Launch from the circles UI without waiting for a network target or a slow
/// shell extension. The panel self-test still needs the synchronous PID result.
pub fn launch(path: PathBuf, owner: HWND) {
    crate::find::opened(&path);
    let owner = owner as usize;
    let worker = std::thread::Builder::new().name("shell-launch".into()).spawn(move || {
        use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        if hr < 0 {
            dlog!("launch COM initialization failed: {hr}");
            return;
        }
        let _ = open(&path, owner as HWND);
        unsafe { CoUninitialize() };
    });
    if let Err(error) = worker {
        dlog!("launch worker failed: {error}");
    }
}

/// Opens the item with its default shell verb, exactly like a double-click in Explorer.
/// Returns the launched process id when the shell reports one (0 otherwise; e.g. a
/// folder opened in an existing Explorer window or a DDE/COM activation).
pub fn open(path: &Path, owner: HWND) -> Result<u32, u32> {
    let file = wide_path(path);
    let is_link = path.extension().map(|e| e.eq_ignore_ascii_case("lnk")).unwrap_or(false);
    // Like Explorer, start programs in their own folder; shortcuts keep their own "Start in".
    let dir = if is_link { None } else { path.parent().map(wide_path) };
    let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_LOG_USAGE | SEE_MASK_NOASYNC;
    sei.hwnd = owner;
    sei.lpFile = file.as_ptr();
    sei.lpDirectory = dir.as_ref().map(|d| d.as_ptr()).unwrap_or(std::ptr::null());
    sei.nShow = SW_SHOWNORMAL;
    let ok = unsafe { ShellExecuteExW(&mut sei) } != 0;
    if !ok {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        dlog!("LAUNCH failed path={} error={err}", path.display());
        return Err(err);
    }
    let mut pid = 0;
    if !sei.hProcess.is_null() {
        pid = unsafe { GetProcessId(sei.hProcess) };
        unsafe { CloseHandle(sei.hProcess) };
    }
    dlog!("LAUNCH ok path={} pid={pid}", path.display());
    Ok(pid)
}

/// Opens the containing folder in Explorer with the item selected.
pub fn reveal(path: PathBuf) {
    let _ = std::thread::Builder::new().name("find-location".into()).spawn(move || {
        use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        if unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) } >= 0 {
            open_location(&path);
            unsafe { CoUninitialize() };
        }
    });
}

pub fn open_location(path: &Path) {
    let w = wide_path(path);
    unsafe {
        let pidl = ILCreateFromPathW(w.as_ptr());
        if !pidl.is_null() {
            SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
            ILFree(pidl);
        }
    }
}

impl Drop for Item {
    fn drop(&mut self) {
        self.release_icon();
    }
}

pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut p: windows_sys::core::PWSTR = std::ptr::null_mut();
    let hr = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut p) };
    let out = if hr >= 0 { Some(PathBuf::from(unsafe { os_from_pwstr(p) })) } else { None };
    if !p.is_null() {
        unsafe { CoTaskMemFree(p as *const _) };
    }
    out
}

fn listing(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| !p.file_name().map(|n| n.eq_ignore_ascii_case("desktop.ini")).unwrap_or(true))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    v
}

/// Initial items for a first run: a few entries already on the user's desktop,
/// padded with well-known system targets so the node always has at least two items.
pub fn spawn_defaults(controller: HWND) {
    let controller = controller as usize;
    let worker = std::thread::Builder::new().name("panel-defaults".into()).spawn(move || {
        let raw = Box::into_raw(Box::new(default_items()));
        unsafe {
            if windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(controller as HWND, crate::app::WM_APP_DEFAULTS, 0, raw as isize)
                == 0
            {
                drop(Box::from_raw(raw));
            }
        }
    });
    if let Err(error) = worker {
        dlog!("default item worker failed: {error}");
    }
}

fn default_items() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for id in [&FOLDERID_Desktop, &FOLDERID_PublicDesktop] {
        if let Some(dir) = known_folder(id) {
            for p in listing(&dir) {
                if out.len() < 4 {
                    out.push(p);
                }
            }
        }
    }
    let windir = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    let fallbacks = [Some(windir.join("System32").join("notepad.exe")), known_folder(&FOLDERID_Documents)];
    for p in fallbacks.into_iter().flatten() {
        if out.len() >= 2 {
            break;
        }
        if p.exists() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_loader_keeps_only_the_latest_page_and_stops_when_idle() {
        let mut queue = RingLoadQueue::default();
        let job = |request| RingLoad { controller: 0, paths: vec![PathBuf::from("fixture.txt")], px: 48, request, revision: 0 };
        assert!(queue.submit(job(1)));
        let first = queue.next().unwrap();
        for request in 2..=1000 {
            assert!(!queue.submit(job(request)));
        }
        assert_ne!(first.revision, queue.revision);
        let latest = queue.next().unwrap();
        assert_eq!(latest.request, 1000);
        queue.cancel();
        assert_ne!(latest.revision, queue.revision);
        assert!(queue.next().is_none());
        assert!(!queue.running);
        assert!(queue.submit(job(1001)));
    }

    #[test]
    fn placeholder_uses_file_name_and_generic_icon() {
        let it = Item::placeholder(PathBuf::from(r"C:\Users\x\Desktop\Notes.txt"));
        assert_eq!(it.name, "Notes.txt");
        assert!(!it.missing);
        assert_eq!(it.sys_index, 0);
    }

    #[test]
    fn apply_replaces_shell_metadata() {
        let mut it = Item::placeholder(PathBuf::from(r"C:\a\b.lnk"));
        it.apply(Meta { name: "b".into(), missing: true, sys_index: 293, overlay: 2 });
        assert_eq!((it.name.as_str(), it.missing, it.sys_index, it.overlay), ("b", true, 293, 2));
    }
}
