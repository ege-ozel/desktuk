//! Shared DeskTuk identity, rendered with the platform's native text and controls.
use crate::win;
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE};
use windows_sys::Win32::Graphics::Gdi::{CreateFontIndirectW, FW_NORMAL, FW_SEMIBOLD, HFONT, LOGFONTW};
use windows_sys::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows_sys::Win32::UI::WindowsAndMessaging::SPI_GETICONTITLELOGFONT;

pub const BG: u32 = win::rgb(18, 27, 36);
pub const SURFACE: u32 = win::rgb(25, 38, 50);
pub const RAISED: u32 = win::rgb(34, 51, 65);
pub const BORDER: u32 = win::rgb(43, 60, 78);
pub const ACCENT: u32 = win::rgb(127, 170, 255);
pub const MINT: u32 = win::rgb(113, 216, 194);
pub const TEXT: u32 = win::rgb(236, 242, 248);
pub const MUTED: u32 = win::rgb(148, 168, 188);

/// Selectable circle rims: Turkish name, English name, colour. 0 is the default.
pub const CIRCLE_COLORS: [(&str, &str, u32); 6] = [
    ("Mavi", "Blue", ACCENT),
    ("Turkuaz", "Teal", MINT),
    ("Kehribar", "Amber", win::rgb(242, 190, 92)),
    ("Gül", "Rose", win::rgb(240, 130, 150)),
    ("Mor", "Violet", win::rgb(180, 148, 255)),
    ("Yeşil", "Green", win::rgb(140, 210, 120)),
];

pub fn circle_color(index: u8) -> u32 {
    CIRCLE_COLORS.get(index as usize).unwrap_or(&CIRCLE_COLORS[0]).2
}

/// Asks Windows to draw this process's native menus dark (rounded on Windows 11).
/// `uxtheme` exports these only by ordinal; where they are missing menus stay light.
pub fn dark_menus() {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    const SET_PREFERRED_APP_MODE: usize = 135;
    const FLUSH_MENU_THEMES: usize = 136;
    const FORCE_DARK: i32 = 2;
    unsafe {
        let library = LoadLibraryExW(crate::win::wide("uxtheme.dll").as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if library.is_null() {
            return;
        }
        let set = GetProcAddress(library, SET_PREFERRED_APP_MODE as *const u8);
        let flush = GetProcAddress(library, FLUSH_MENU_THEMES as *const u8);
        if let (Some(set), Some(flush)) = (set, flush) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            set(FORCE_DARK);
            flush();
        }
    }
}

static DWM_ROUNDS: AtomicBool = AtomicBool::new(false);

/// Asks Windows 11 for anti-aliased rounded corners and a `border` coloured rim.
/// False on older Windows, where the caller keeps its own shape and frame. A window
/// region would switch the DWM rounding off, so set one only on `false`.
pub fn round_window(hwnd: HWND, border: u32) -> bool {
    let corner: i32 = 2; // DWMWCP_ROUND
    let rounded = unsafe { DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, (&corner as *const i32).cast(), 4) } >= 0;
    if rounded {
        unsafe { DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR as u32, (&border as *const u32).cast(), 4) };
        DWM_ROUNDS.store(true, Ordering::Relaxed);
    }
    rounded
}

/// Whether `round_window` has succeeded in this process.
pub fn dwm_rounds() -> bool {
    DWM_ROUNDS.load(Ordering::Relaxed)
}

/// Retain the user's Windows text size; use a consistent installed UI family.
pub fn font(dpi: u32, semibold: bool, percent: i32) -> HFONT {
    let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
    unsafe {
        SystemParametersInfoForDpi(
            SPI_GETICONTITLELOGFONT,
            std::mem::size_of::<LOGFONTW>() as u32,
            (&mut lf as *mut LOGFONTW).cast(),
            0,
            dpi,
        );
    }
    if lf.lfHeight == 0 {
        lf.lfHeight = -win::scale(12, dpi);
    }
    lf.lfHeight = lf.lfHeight * percent / 100;
    lf.lfQuality = 5; // CLEARTYPE_QUALITY: use Windows text smoothing for native controls.
    lf.lfWeight = if semibold { FW_SEMIBOLD } else { FW_NORMAL } as i32;
    lf.lfFaceName = [0; 32];
    for (slot, ch) in lf.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
        *slot = ch;
    }
    unsafe { CreateFontIndirectW(&lf) }
}
