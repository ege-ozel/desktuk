//! The global "search all files" shortcut. Event based: no hook and no polling.

use std::cell::Cell;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT};

use crate::{app::app, dlog};

pub const ID: i32 = 1;
pub const LABEL: &str = "Ctrl+Alt+D";

thread_local! {
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
}

/// Whether Windows granted the shortcut; another application may own it.
pub fn registered() -> bool {
    REGISTERED.get()
}

pub fn apply(enabled: bool) {
    // Measurement and test instances must not take the user's shortcut.
    if app().args.allow_multiple {
        return;
    }
    let owner: HWND = app().controller.get();
    if REGISTERED.replace(false) {
        unsafe { UnregisterHotKey(owner, ID) };
    }
    if !enabled {
        return;
    }
    if unsafe { RegisterHotKey(owner, ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, u32::from(b'D')) } != 0 {
        REGISTERED.set(true);
    } else {
        dlog!("search shortcut unavailable: {}", unsafe { windows_sys::Win32::Foundation::GetLastError() });
    }
}
