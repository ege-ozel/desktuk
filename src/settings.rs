//! DeskTuk's compact, custom-painted Settings and Quick Guide panel.

use std::cell::Cell;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW,
    InvalidateRect, MonitorFromPoint, RoundRect, ScreenToClient, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, DT_CENTER, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::{app::app, i18n, win};

pub const MENU_ID: usize = 70;
pub const HELP_ID: usize = 71;
pub const HINTS_ID: usize = 72;

const CLASS: &str = "DeskTuk.SettingsPanel";
const SETTINGS: u8 = 0;
const GUIDE: u8 = 1;

thread_local! {
    static PANEL: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static PANEL_OWNER: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static PAGE: Cell<u8> = const { Cell::new(SETTINGS) };
    static CLOSE_HOVERED: Cell<bool> = const { Cell::new(false) };
    static TRACKING_MOUSE: Cell<bool> = const { Cell::new(false) };
    static STARTUP_ENABLED: Cell<Option<bool>> = const { Cell::new(None) };
    static CLASS_READY: Cell<bool> = const { Cell::new(false) };
}

pub fn label() -> &'static str {
    i18n::choose("Ayarlar", "Settings")
}

pub fn help_label() -> &'static str {
    i18n::choose("Hızlı kılavuz", "Quick guide")
}

pub fn hints_label() -> &'static str {
    i18n::choose("Kullanım ipuçları", "Usage tips")
}

pub fn toggle_hints() {
    {
        let Ok(mut board) = app().board.try_borrow_mut() else { return };
        board.hints = !board.hints;
    }
    crate::hint::hide();
    app().save_config();
    crate::circles::refresh_all();
    crate::dock::refresh();
    let panel = PANEL.get();
    if !panel.is_null() {
        unsafe { InvalidateRect(panel, std::ptr::null(), 0) };
    }
}

pub fn show(owner: HWND, at: POINT) {
    crate::hint::hide();
    open(owner, at, SETTINGS);
}

pub fn guide(owner: HWND) {
    crate::hint::hide();
    let mut at = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut at) };
    open(owner, at, GUIDE);
}

fn open(owner: HWND, at: POINT, page: u8) {
    let startup = crate::autostart::is_enabled().ok();
    STARTUP_ENABLED.set(startup);
    register_class();
    if !PANEL.get().is_null() && unsafe { IsWindow(PANEL.get()) } != 0 {
        let hwnd = PANEL.get();
        if PAGE.get() == page {
            unsafe { DestroyWindow(hwnd) };
            return;
        }
        PAGE.set(page);
        PANEL_OWNER.set(owner);
        let dpi = panel_dpi(hwnd);
        let (w, h) = size(page, dpi);
        let rect = win::window_rect(hwnd);
        let fallback = POINT { x: rect.right - w, y: rect.top };
        let (x, y) = position_left_of(owner, fallback, w, h, dpi);
        unsafe {
            SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            shape(hwnd, dpi, w, h);
            InvalidateRect(hwnd, std::ptr::null(), 1);
            ShowWindow(hwnd, SW_SHOWNORMAL);
            SetForegroundWindow(hwnd);
        }
        return;
    }

    PAGE.set(page);
    PANEL_OWNER.set(owner);
    let dpi = fit_dpi(at, page, unsafe { GetDpiForWindow(owner) }.max(96));
    let (w, h) = size(page, dpi);
    let (x, y) = position_left_of(owner, at, w, h, dpi);
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            win::wide(CLASS).as_ptr(),
            win::wide("DeskTuk").as_ptr(),
            WS_POPUP,
            x,
            y,
            w,
            h,
            owner,
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        crate::dlog!("Settings panel window creation failed: {}", unsafe { windows_sys::Win32::Foundation::GetLastError() });
        return;
    }
    PANEL.set(hwnd);
    shape(hwnd, dpi, w, h);
    unsafe {
        crate::host::exclude_from_peek(hwnd);
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
        InvalidateRect(hwnd, std::ptr::null(), 1);
    }
}

fn position_left_of(owner: HWND, fallback: POINT, width: i32, height: i32, dpi: u32) -> (i32, i32) {
    let mut rect = RECT::default();
    if !owner.is_null() && unsafe { IsWindowVisible(owner) } != 0 && unsafe { GetWindowRect(owner, &mut rect) } != 0 {
        let at = POINT { x: rect.left - width - scale(8, dpi), y: rect.top };
        clamp_to_work_area(at, width, height)
    } else {
        clamp_to_work_area(fallback, width, height)
    }
}

fn register_class() {
    if CLASS_READY.get() {
        return;
    }
    let name = win::wide(CLASS);
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(panel_proc),
        hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
        hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
        lpszClassName: name.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    if unsafe { RegisterClassExW(&class) } != 0 {
        CLASS_READY.set(true);
    }
}

fn fit_dpi(point: POINT, page: u8, dpi: u32) -> u32 {
    let mut monitor = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut monitor) } == 0 {
        return dpi;
    }
    let work = monitor.rcWork;
    let (w, h) = size(page, 96);
    let limit = ((work.right - work.left) * 96 / w).min((work.bottom - work.top) * 96 / h);
    dpi.min(limit.max(1) as u32)
}

fn panel_dpi(hwnd: HWND) -> u32 {
    let rect = win::window_rect(hwnd);
    fit_dpi(POINT { x: rect.left, y: rect.top }, PAGE.get(), unsafe { GetDpiForWindow(hwnd) }.max(96))
}

fn size(page: u8, dpi: u32) -> (i32, i32) {
    if page == GUIDE {
        (scale(540, dpi), scale(710, dpi))
    } else {
        (scale(380, dpi), scale(746, dpi))
    }
}

fn scale(value: i32, dpi: u32) -> i32 {
    (value * dpi as i32 + 48) / 96
}

fn clamp_to_work_area(at: POINT, width: i32, height: i32) -> (i32, i32) {
    unsafe {
        let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) != 0 {
            let work = info.rcWork;
            return (
                at.x.clamp(work.left, (work.right - width).max(work.left)),
                at.y.clamp(work.top, (work.bottom - height).max(work.top)),
            );
        }
    }
    (at.x, at.y)
}

fn shape(hwnd: HWND, dpi: u32, width: i32, height: i32) {
    let radius = scale(16, dpi);
    let region = unsafe { CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius) };
    if !region.is_null() && unsafe { SetWindowRgn(hwnd, region, 1) } == 0 {
        unsafe { DeleteObject(region) };
    }
}

fn settings_state() -> (bool, bool) {
    app().board.try_borrow().map(|b| (b.english, b.hints)).unwrap_or((i18n::english(), true))
}

fn text_scale() -> i32 {
    app().board.try_borrow().map(|b| i32::from(b.menu_text_scale)).unwrap_or(90)
}

#[allow(clippy::too_many_arguments)] // GDI text needs independent geometry, font and color attributes.
fn color_text(
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    text: &str,
    mut rect: RECT,
    dpi: u32,
    color: u32,
    bold: bool,
    percent: i32,
    flags: u32,
) {
    let font = crate::theme::font(dpi, bold, percent * text_scale() / 90);
    let old_font = unsafe { SelectObject(dc, font) };
    let mut text = win::wide(text);
    unsafe {
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, color);
        DrawTextW(dc, text.as_mut_ptr(), -1, &mut rect, flags | DT_NOPREFIX);
        if !old_font.is_null() {
            SelectObject(dc, old_font);
        }
        if !font.is_null() {
            DeleteObject(font);
        }
    }
}

fn rounded(dc: windows_sys::Win32::Graphics::Gdi::HDC, rect: RECT, dpi: u32, fill: u32, border: u32) {
    let brush = unsafe { CreateSolidBrush(fill) };
    let pen = unsafe { CreatePen(PS_SOLID, scale(1, dpi).max(1), border) };
    if brush.is_null() || pen.is_null() {
        if !brush.is_null() {
            unsafe {
                DeleteObject(brush);
            }
        }
        if !pen.is_null() {
            unsafe {
                DeleteObject(pen);
            }
        }
        return;
    }
    let old_brush = unsafe { SelectObject(dc, brush) };
    let old_pen = unsafe { SelectObject(dc, pen) };
    unsafe {
        RoundRect(dc, rect.left, rect.top, rect.right, rect.bottom, scale(12, dpi), scale(12, dpi));
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        DeleteObject(brush);
        DeleteObject(pen);
    }
}

fn text_rect(x: i32, y: i32, w: i32, h: i32, dpi: u32) -> RECT {
    win::rect(scale(x, dpi), scale(y, dpi), scale(x + w, dpi), scale(y + h, dpi))
}

fn draw_icon_toggle(dc: windows_sys::Win32::Graphics::Gdi::HDC, dpi: u32, x: i32, y: i32, on: bool, glyph: &'static str) {
    let rect = text_rect(x, y, 38, 38, dpi);
    rounded(
        dc,
        rect,
        dpi,
        if on { crate::theme::RAISED } else { crate::theme::SURFACE },
        if on { crate::theme::ACCENT } else { crate::theme::BORDER },
    );
    color_text(
        dc,
        glyph,
        rect,
        dpi,
        if on { crate::theme::MINT } else { crate::theme::MUTED },
        true,
        115,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
}

fn draw_windows_toggle(dc: windows_sys::Win32::Graphics::Gdi::HDC, dpi: u32, x: i32, y: i32, on: bool) {
    let rect = text_rect(x, y, 38, 38, dpi);
    rounded(
        dc,
        rect,
        dpi,
        if on { crate::theme::RAISED } else { crate::theme::SURFACE },
        if on { crate::theme::ACCENT } else { crate::theme::BORDER },
    );
    let color = if on { crate::theme::MINT } else { crate::theme::MUTED };
    let gap = scale(2, dpi);
    let tile = scale(8, dpi);
    let cx = (rect.left + rect.right) / 2;
    let cy = (rect.top + rect.bottom) / 2;
    for (dx, dy) in [(-1, -1), (1, -1), (-1, 1), (1, 1)] {
        rounded(
            dc,
            win::rect(cx + dx * gap - tile / 2, cy + dy * gap - tile / 2, cx + dx * gap + tile / 2, cy + dy * gap + tile / 2),
            dpi,
            color,
            color,
        );
    }
}

fn draw_close(dc: windows_sys::Win32::Graphics::Gdi::HDC, dpi: u32, x: i32) {
    if CLOSE_HOVERED.get() {
        rounded(dc, text_rect(x, 14, 34, 34, dpi), dpi, crate::theme::RAISED, crate::theme::BORDER);
    }
    color_text(
        dc,
        "×",
        text_rect(x + 3, 16, 28, 30, dpi),
        dpi,
        if CLOSE_HOVERED.get() { crate::theme::MINT } else { crate::theme::MUTED },
        true,
        140,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
}

fn find_action(hwnd: HWND, action: usize) {
    if action == 3 {
        let current = crate::views::current();
        let next = match current {
            crate::views::View::Circles => crate::views::View::Dock,
            crate::views::View::Dock => crate::views::View::Classic,
            crate::views::View::Classic => crate::views::View::Circles,
        };
        crate::views::select(next);
        unsafe {
            InvalidateRect(hwnd, std::ptr::null(), 1);
        }
        return;
    }
    if action == 4 {
        use crate::dock_layout::Edge;
        let mut board = app().board.borrow_mut();
        board.shelf_edge = match board.shelf_edge {
            Edge::Bottom => Edge::Left,
            Edge::Left => Edge::Top,
            Edge::Top => Edge::Right,
            Edge::Right => Edge::Bottom,
        };
        drop(board);
        crate::views::refresh();
    } else if action == 0 {
        let keys = crate::find::KEYS;
        let mut board = app().board.borrow_mut();
        let index = keys.iter().position(|k| *k == board.find_key).unwrap_or(0);
        board.find_key = keys[(index + 1) % keys.len()];
        drop(board);
        crate::find::register();
    } else {
        if action == 1 {
            use windows_sys::Win32::UI::Shell::*;
            let title = win::wide(i18n::choose("Hızlı bul için klasör seçin", "Choose a folder for Fast Find"));
            let info = BROWSEINFOW {
                hwndOwner: hwnd,
                lpszTitle: title.as_ptr(),
                ulFlags: BIF_RETURNONLYFSDIRS | BIF_NONEWFOLDERBUTTON | BIF_NEWDIALOGSTYLE,
                ..Default::default()
            };
            let pidl = unsafe { SHBrowseForFolderW(&info) };
            if pidl.is_null() {
                return;
            }
            let mut buf = [0u16; 260];
            let ok = unsafe { SHGetPathFromIDListW(pidl, buf.as_mut_ptr()) };
            unsafe {
                windows_sys::Win32::System::Com::CoTaskMemFree(pidl.cast());
            }
            if ok == 0 {
                return;
            }
            let path = std::path::PathBuf::from(win::from_wide(&buf));
            let mut board = app().board.borrow_mut();
            if board.find_folders.contains(&path) {
                return;
            }
            board.find_folders.push(path);
        } else if app().board.borrow_mut().find_folders.pop().is_none() {
            return;
        }
        crate::find::restart();
    }
    app().save_config();
    unsafe {
        InvalidateRect(hwnd, std::ptr::null(), 1);
    }
}

fn paint_settings(dc: windows_sys::Win32::Graphics::Gdi::HDC, dpi: u32) {
    let (english, hints) = settings_state();
    let startup = STARTUP_ENABLED.get();
    let t = |tr: &'static str, en: &'static str| if english { en } else { tr };
    color_text(dc, "DeskTuk", text_rect(22, 18, 250, 34, dpi), dpi, crate::theme::TEXT, true, 145, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    color_text(
        dc,
        t("AYARLAR", "SETTINGS"),
        text_rect(24, 51, 240, 18, dpi),
        dpi,
        crate::theme::MUTED,
        true,
        92,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_close(dc, dpi, 332);

    rounded(dc, text_rect(18, 78, 344, 84, dpi), dpi, crate::theme::SURFACE, crate::theme::BORDER);
    color_text(
        dc,
        t("Dil / Language", "Language / Dil"),
        text_rect(32, 87, 310, 20, dpi),
        dpi,
        crate::theme::TEXT,
        true,
        95,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    let tr = text_rect(30, 115, 151, 34, dpi);
    let en = text_rect(195, 115, 151, 34, dpi);
    rounded(
        dc,
        tr,
        dpi,
        if !english { crate::theme::RAISED } else { crate::theme::SURFACE },
        if !english { crate::theme::ACCENT } else { crate::theme::BORDER },
    );
    rounded(
        dc,
        en,
        dpi,
        if english { crate::theme::RAISED } else { crate::theme::SURFACE },
        if english { crate::theme::ACCENT } else { crate::theme::BORDER },
    );
    color_text(dc, "Türkçe", tr, dpi, crate::theme::TEXT, !english, 100, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    color_text(dc, "English", en, dpi, crate::theme::TEXT, english, 100, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

    rounded(dc, text_rect(18, 174, 344, 68, dpi), dpi, crate::theme::SURFACE, crate::theme::BORDER);
    color_text(
        dc,
        t("Kullanım ipuçları", "Usage tips"),
        text_rect(32, 183, 256, 24, dpi),
        dpi,
        crate::theme::TEXT,
        true,
        100,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    color_text(
        dc,
        t("Çemberlerde kısa yönlendirmeler", "Small hints around the circles"),
        text_rect(32, 207, 286, 20, dpi),
        dpi,
        crate::theme::MUTED,
        false,
        90,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_icon_toggle(dc, dpi, 304, 189, hints, "i");

    rounded(dc, text_rect(18, 252, 344, 68, dpi), dpi, crate::theme::SURFACE, crate::theme::BORDER);
    color_text(
        dc,
        t("Windows ile başlat", "Start with Windows"),
        text_rect(32, 261, 256, 24, dpi),
        dpi,
        crate::theme::TEXT,
        true,
        100,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    color_text(
        dc,
        t("Oturum açınca DeskTuk'u aç", "Open DeskTuk when you sign in"),
        text_rect(32, 285, 270, 20, dpi),
        dpi,
        crate::theme::MUTED,
        false,
        90,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    if let Some(enabled) = startup {
        draw_windows_toggle(dc, dpi, 304, 267, enabled);
    } else {
        color_text(
            dc,
            t("Kullanılamıyor", "Unavailable"),
            text_rect(286, 267, 62, 38, dpi),
            dpi,
            crate::theme::MUTED,
            false,
            82,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }

    rounded(dc, text_rect(18, 330, 344, 84, dpi), dpi, crate::theme::SURFACE, crate::theme::BORDER);
    color_text(
        dc,
        t("Menü yazı boyutu", "Menu text size"),
        text_rect(32, 337, 115, 25, dpi),
        dpi,
        crate::theme::TEXT,
        true,
        100,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    let scale_value = text_scale();
    for (index, (x, label)) in [(152, "A"), (218, "A"), (284, "A")].into_iter().enumerate() {
        let value = [90, 100, 110][index];
        let rect = text_rect(x, 337, 56, 42, dpi);
        rounded(
            dc,
            rect,
            dpi,
            if scale_value == value { crate::theme::RAISED } else { crate::theme::SURFACE },
            if scale_value == value { crate::theme::ACCENT } else { crate::theme::BORDER },
        );
        color_text(
            dc,
            label,
            rect,
            dpi,
            if scale_value == value { crate::theme::MINT } else { crate::theme::TEXT },
            true,
            80 + index as i32 * 20,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }
    color_text(
        dc,
        t("Küçük     Varsayılan     Büyük", "Small     Default     Large"),
        text_rect(148, 385, 203, 18, dpi),
        dpi,
        crate::theme::MUTED,
        false,
        76,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    let folders = app().board.borrow().find_folders.clone();
    let last = folders.last().and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy();
    let edge = match app().board.borrow().shelf_edge {
        crate::dock_layout::Edge::Bottom => i18n::choose("Alt", "Bottom"),
        crate::dock_layout::Edge::Left => i18n::choose("Sol", "Left"),
        crate::dock_layout::Edge::Right => i18n::choose("Sağ", "Right"),
        crate::dock_layout::Edge::Top => i18n::choose("Üst", "Top"),
    };
    let rows = [
        format!("F2  {}  {}", i18n::choose("Hızlı bul", "Fast Find"), crate::find::shortcut()),
        format!("F3  {} ({})", i18n::choose("Klasör ekle", "Add folder"), folders.len()),
        format!("F4  {}  {last}", i18n::choose("Son klasörü çıkar", "Remove last folder")),
        format!("F5  {}  {}", i18n::choose("Görünüm", "View"), crate::views::current().label()),
        format!("F6  {}  {edge}", i18n::choose("Simge çubuğu kenarı", "Dock edge")),
    ];
    for (index, label) in rows.iter().enumerate() {
        let y = 508 + index as i32 * 46;
        rounded(dc, text_rect(18, y, 344, 40, dpi), dpi, crate::theme::RAISED, crate::theme::BORDER);
        color_text(
            dc,
            label,
            text_rect(29, y, 324, 40, dpi),
            dpi,
            crate::theme::TEXT,
            false,
            90,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | windows_sys::Win32::Graphics::Gdi::DT_END_ELLIPSIS,
        );
    }
    rounded(dc, text_rect(18, 430, 344, 68, dpi), dpi, crate::theme::RAISED, crate::theme::BORDER);
    color_text(
        dc,
        t("Hızlı kılavuzu aç", "Open the quick guide"),
        text_rect(32, 449, 280, 30, dpi),
        dpi,
        crate::theme::ACCENT,
        true,
        105,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    color_text(dc, "›", text_rect(328, 447, 22, 34, dpi), dpi, crate::theme::MINT, true, 150, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

fn guide_topics(english: bool) -> [(&'static str, &'static str); 9] {
    if english {
        [
            ("Circles", "Hover over a circle to reveal its contents."),
            ("Move", "Drag a centre or blank area with the left button."),
            ("Files", "Click to open. Dragging to another circle moves its reference."),
            ("Drag out", "Hold Ctrl while dragging to another app. The source stays put."),
            ("Search", "Type over an open circle; name prefixes appear first."),
            ("Pages", "Scroll the wheel or click the centre to change pages."),
            ("Lock", "Stops hover opening and show/hide. Panel search still works."),
            ("Grid", "Choose a grid for future drops or align existing circles."),
            ("Dock", "Search a circle row, open files, or drag the panel along an edge."),
        ]
    } else {
        [
            ("Çemberler", "İçeriğini görmek için çemberin üzerine gelin."),
            ("Taşıma", "Merkezden veya boş alandan sol tuşla sürükleyin."),
            ("Dosyalar", "Açmak için tıklayın; başka çembere sürüklemek başvuruyu taşır."),
            ("Dışarı sürükleme", "Başka uygulamaya sürüklerken Ctrl basılı tutun; kaynak kalır."),
            ("Arama", "Açık çemberin üzerinde yazın; ad başlangıçları önce eşleşir."),
            ("Sayfalar", "Sayfayı değiştirmek için tekerleği veya merkezi kullanın."),
            ("Kilit", "Üzerine gelince açılmayı ve göster/gizleyi durdurur."),
            ("Izgara", "Yeni bırakmalar için ızgara seçin veya çemberleri hizalayın."),
            ("Panel", "Çember satırında arayın, dosya açın veya paneli kenardan sürükleyin."),
        ]
    }
}

fn paint_guide(dc: windows_sys::Win32::Graphics::Gdi::HDC, dpi: u32) {
    let english = i18n::english();
    let t = |tr: &'static str, en: &'static str| if english { en } else { tr };
    color_text(
        dc,
        t("Hızlı kılavuz", "Quick guide"),
        text_rect(22, 18, 430, 34, dpi),
        dpi,
        crate::theme::TEXT,
        true,
        140,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    color_text(
        dc,
        t("DeskTuk'u kullanmanın kısa yolları", "A few ways to use DeskTuk"),
        text_rect(24, 51, 470, 20, dpi),
        dpi,
        crate::theme::MUTED,
        false,
        95,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_close(dc, dpi, 490);
    for (index, (heading, body)) in guide_topics(english).into_iter().enumerate() {
        let y = 82 + index as i32 * 62;
        rounded(dc, text_rect(18, y, 504, 56, dpi), dpi, crate::theme::SURFACE, crate::theme::BORDER);
        color_text(
            dc,
            heading,
            text_rect(30, y + 5, 480, 21, dpi),
            dpi,
            crate::theme::MINT,
            true,
            96,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        color_text(dc, body, text_rect(30, y + 27, 480, 23, dpi), dpi, crate::theme::TEXT, false, 91, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    }
    rounded(dc, text_rect(18, 652, 504, 40, dpi), dpi, crate::theme::RAISED, crate::theme::BORDER);
    color_text(
        dc,
        t("← Ayarlara dön", "← Back to settings"),
        text_rect(30, 656, 480, 31, dpi),
        dpi,
        crate::theme::ACCENT,
        true,
        100,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
}

unsafe extern "system" fn panel_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut paint);
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut client);
            let background = CreateSolidBrush(crate::theme::BG);
            FillRect(dc, &client, background);
            DeleteObject(background);
            let dpi = panel_dpi(hwnd);
            rounded(
                dc,
                win::rect(scale(1, dpi), scale(1, dpi), client.right - scale(1, dpi), client.bottom - scale(1, dpi)),
                dpi,
                crate::theme::BG,
                crate::theme::BORDER,
            );
            if PAGE.get() == GUIDE {
                paint_guide(dc, dpi);
            } else {
                paint_settings(dc, dpi);
            }
            EndPaint(hwnd, &paint);
            0
        }
        WM_MOUSEMOVE => {
            if !TRACKING_MOUSE.replace(true) {
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut tracking);
            }
            let point = POINT { x: win::x_lparam(lparam), y: win::y_lparam(lparam) };
            let panel_width = if PAGE.get() == GUIDE { 540 } else { 380 };
            let dpi = panel_dpi(hwnd);
            let hovered = point.x >= scale(panel_width - 48, dpi)
                && point.x < scale(panel_width - 8, dpi)
                && point.y >= scale(10, dpi)
                && point.y <= scale(50, dpi);
            if CLOSE_HOVERED.replace(hovered) != hovered {
                let rect = win::rect(scale(panel_width - 50, dpi), scale(10, dpi), scale(panel_width - 8, dpi), scale(50, dpi));
                InvalidateRect(hwnd, &rect, 0);
            }
            0
        }
        WM_MOUSELEAVE => {
            TRACKING_MOUSE.set(false);
            if CLOSE_HOVERED.replace(false) {
                let dpi = panel_dpi(hwnd);
                let panel_width = if PAGE.get() == GUIDE { 540 } else { 380 };
                let rect = win::rect(scale(panel_width - 50, dpi), scale(10, dpi), scale(panel_width - 8, dpi), scale(50, dpi));
                InvalidateRect(hwnd, &rect, 0);
            }
            0
        }
        WM_LBUTTONUP => {
            click(hwnd, win::x_lparam(lparam), win::y_lparam(lparam));
            0
        }
        WM_KEYDOWN if PAGE.get() == SETTINGS && (0x71..=0x75).contains(&wparam) => {
            find_action(hwnd, wparam - 0x71);
            0
        }
        WM_KEYDOWN if wparam == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE as usize => {
            DestroyWindow(hwnd);
            0
        }
        WM_ACTIVATE if (wparam & 0xffff) as u32 == WA_INACTIVE && unsafe { GetWindow(lparam as HWND, GW_OWNER) } != hwnd => {
            DestroyWindow(hwnd);
            0
        }
        WM_NCHITTEST => {
            let mut point = POINT { x: win::x_lparam(lparam), y: win::y_lparam(lparam) };
            ScreenToClient(hwnd, &mut point);
            let dpi = panel_dpi(hwnd);
            let panel_width = if PAGE.get() == GUIDE { 540 } else { 380 };
            if point.y < scale(62, dpi) && point.x < scale(panel_width - 52, dpi) {
                HTCAPTION as LRESULT
            } else {
                HTCLIENT as LRESULT
            }
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            if PANEL.get() == hwnd {
                PANEL.set(std::ptr::null_mut());
            }
            0
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

fn click(hwnd: HWND, x: i32, y: i32) {
    let dpi = panel_dpi(hwnd);
    let x = x * 96 / dpi as i32;
    let y = y * 96 / dpi as i32;
    if x >= 330 && y <= 48 {
        unsafe { DestroyWindow(hwnd) };
        return;
    }
    if PAGE.get() == GUIDE {
        if (652..=700).contains(&y) {
            PAGE.set(SETTINGS);
            let dpi = panel_dpi(hwnd);
            let (w, h) = size(SETTINGS, dpi);
            let rect = win::window_rect(hwnd);
            let fallback = POINT { x: rect.right - w, y: rect.top };
            let (x, y) = position_left_of(PANEL_OWNER.get(), fallback, w, h, dpi);
            unsafe {
                SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                shape(hwnd, dpi, w, h);
                InvalidateRect(hwnd, std::ptr::null(), 1);
                SetForegroundWindow(hwnd);
            }
        }
        return;
    }
    if (508..738).contains(&y) && (18..=362).contains(&x) {
        find_action(hwnd, ((y - 508) / 46) as usize);
        return;
    }
    if (115..=150).contains(&y) {
        if (30..=181).contains(&x) {
            set_language(false);
        } else if (195..=346).contains(&x) {
            set_language(true);
        }
    } else if (174..=242).contains(&y) {
        toggle_hints();
    } else if (252..=320).contains(&y) {
        if let Some(enabled) = STARTUP_ENABLED.get() {
            match crate::autostart::set_enabled(!enabled) {
                Ok(()) => STARTUP_ENABLED.set(Some(!enabled)),
                Err(error) => {
                    crate::dlog!("startup change failed in Settings panel: {error}");
                    STARTUP_ENABLED.set(None);
                }
            }
        }
    } else if (337..=413).contains(&y) {
        let value = match x {
            152..=207 => Some(90),
            218..=273 => Some(100),
            284..=340 => Some(110),
            _ => None,
        };
        if let Some(value) = value {
            if let Ok(mut board) = app().board.try_borrow_mut() {
                board.menu_text_scale = value;
            }
            app().save_config();
        }
    } else if (430..=498).contains(&y) {
        PAGE.set(GUIDE);
        let dpi = panel_dpi(hwnd);
        let (w, h) = size(GUIDE, dpi);
        let rect = win::window_rect(hwnd);
        let fallback = POINT { x: rect.right - w, y: rect.top };
        let (x, y) = position_left_of(PANEL_OWNER.get(), fallback, w, h, dpi);
        unsafe {
            SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            shape(hwnd, dpi, w, h);
            InvalidateRect(hwnd, std::ptr::null(), 1);
            SetForegroundWindow(hwnd);
        }
    }
    unsafe { InvalidateRect(hwnd, std::ptr::null(), 1) };
}

fn set_language(english: bool) {
    if let Ok(mut board) = app().board.try_borrow_mut() {
        board.english = english;
        i18n::set_english(english);
    }
    app().save_config();
    crate::circles::refresh_all();
    crate::dock::refresh();
}
