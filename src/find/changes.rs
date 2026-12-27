//! Arm recursive notifications before enumeration. The buffer and OVERLAPPED
//! stay alive until completion, including cancellation during a settings change.
use super::*;
use std::os::windows::ffi::OsStringExt;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

struct Handle(usize);
impl Handle {
    fn raw(&self) -> HANDLE {
        self.0 as HANDLE
    }
    fn event() -> Self {
        Self(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) } as usize)
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                CloseHandle(self.raw());
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Stop(Arc<Handle>);
impl Default for Stop {
    fn default() -> Self {
        Self(Arc::new(Handle::event()))
    }
}
impl Stop {
    pub fn cancelled(&self) -> bool {
        unsafe { WaitForSingleObject(self.0.raw(), 0) != WAIT_TIMEOUT }
    }
    pub fn cancel(&self) {
        unsafe {
            SetEvent(self.0.raw());
        }
    }
}

fn decode(root: &Path, bytes: &[u8]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut remaining = bytes;
    while remaining.len() >= 12 {
        let word = |i: usize| u32::from_le_bytes([remaining[i], remaining[i + 1], remaining[i + 2], remaining[i + 3]]) as usize;
        let next = word(0);
        let length = word(8);
        if length % 2 != 0 || length > remaining.len() - 12 {
            return Vec::new();
        }
        let name: Vec<_> = remaining[12..12 + length].as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect();
        let path = root.join(std::ffi::OsString::from_wide(&name));
        if !path.starts_with(root) || path.components().any(|c| c == std::path::Component::ParentDir) {
            return Vec::new();
        }
        if !paths.contains(&path) {
            paths.push(path);
        }
        if next == 0 {
            break;
        }
        if next < 12 + length || next > remaining.len() {
            return Vec::new();
        }
        remaining = &remaining[next..];
    }
    paths
}

/// How long to wait before trying a folder again after its drive went away.
const RETRY: u32 = 2000;

/// Watch `root` until `stop`. A folder that disappears, or is not there yet, is tried again and
/// reported as a full change when it comes back. Returns once the first attempt is armed or failed.
pub(super) fn watch(root: PathBuf, send: mpsc::Sender<Request>, stop: Stop) -> bool {
    let (armed, ready) = mpsc::sync_channel(1);
    let worker = std::thread::Builder::new().name("find-watch".into()).spawn(move || {
        let mut armed = Some(armed);
        let (mut lost, mut present, mut reports) = (false, true, 0);
        while !stop.cancelled() {
            let everything = || send.send(Request::Changed(root.clone(), Vec::new())).is_ok();
            observe(&root, &send, &stop, || {
                if let Some(armed) = armed.take() {
                    let _ = armed.send(());
                }
                if std::mem::take(&mut lost) {
                    everything();
                }
                reports = 0;
            });
            if stop.cancelled() {
                return;
            }
            armed = None;
            lost = true;
            // The folder can come and go while nothing watches it. The second report, one wait
            // later, settles what the first may have caught halfway.
            if std::mem::replace(&mut present, root.is_dir()) != present {
                reports = 0;
            }
            if reports < 2 {
                reports += 1;
                if !everything() {
                    return;
                }
            }
            unsafe {
                WaitForSingleObject(stop.0.raw(), RETRY);
            }
        }
    });
    let started = worker.is_ok();
    let _ = ready.recv_timeout(Duration::from_secs(3));
    started
}

/// Report changes until `stop` or until the folder can no longer be read.
fn observe(root: &Path, send: &mpsc::Sender<Request>, stop: &Stop, armed: impl FnOnce()) {
    let raw = unsafe {
        CreateFileW(
            win::wide_path(root).as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return;
    }
    let dir = Handle(raw as usize);
    let event = Handle::event();
    if event.0 == 0 {
        return;
    }
    let mut buffer = vec![0u32; 16384];
    let mut armed = Some(armed);
    while !stop.cancelled() {
        let mut operation = OVERLAPPED { hEvent: event.raw(), ..Default::default() };
        unsafe {
            ResetEvent(event.raw());
        }
        let ok = unsafe {
            ReadDirectoryChangesW(
                dir.raw(),
                buffer.as_mut_ptr().cast(),
                65536,
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_ATTRIBUTES,
                std::ptr::null_mut(),
                &mut operation,
                None,
            )
        };
        if ok == 0 {
            return;
        }
        if let Some(armed) = armed.take() {
            armed();
        }
        let handles = [stop.0.raw(), event.raw()];
        let result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
        let mut bytes = 0;
        if result != WAIT_OBJECT_0 + 1 {
            unsafe {
                CancelIoEx(dir.raw(), &operation);
                GetOverlappedResult(dir.raw(), &operation, &mut bytes, 1);
            }
            return;
        }
        if unsafe { GetOverlappedResult(dir.raw(), &operation, &mut bytes, 1) } == 0 {
            return;
        }
        let data = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), bytes as usize) };
        // Empty notification means overflow. Reconcile the root in that case.
        if send.send(Request::Changed(root.to_owned(), decode(root, data))).is_err() {
            return;
        }
    }
}

#[test]
fn decodes_unicode_and_rejects_truncated_notifications() {
    let root = Path::new(r"C:\root");
    let mut bytes = vec![0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0];
    bytes.extend('ş'.encode_utf16(&mut [0; 2])[0].to_le_bytes());
    assert_eq!(decode(root, &bytes), [root.join("ş")]);
    bytes.pop();
    assert!(decode(root, &bytes).is_empty());
}
