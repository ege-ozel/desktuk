//! Alternate presentations share the board and Recent snapshot.
use crate::circles::view::{self, SlotRef};
use crate::{app::app, circles, dock_layout::Edge, i18n, items, theme, win};
use std::{cell::RefCell, path::PathBuf, ptr::null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_SELECTED, WM_MOUSELEAVE};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Circles,
    Dock,
    Classic,
}

impl View {
    pub const ALL: [Self; 3] = [Self::Circles, Self::Dock, Self::Classic];
    pub fn name(self) -> &'static str {
        match self {
            Self::Circles => "circles",
            Self::Dock => "dock",
            Self::Classic => "classic",
        }
    }
    pub fn parse(value: &str) -> Self {
        Self::ALL.into_iter().find(|v| v.name() == value).unwrap_or(Self::Circles)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Circles => i18n::choose("Çemberler", "Circles"),
            Self::Dock => i18n::choose("Simge çubuğu", "Dock"),
            Self::Classic => i18n::choose("Klasik", "Classic"),
        }
    }
}

pub fn current() -> View {
    app().board.borrow().view
}

pub fn select(view: View) {
    if view == current() {
        return;
    }
    close();
    circles::launcher::close();
    if view == View::Circles {
        app().board.borrow_mut().view = view;
        circles::show();
        crate::dock::create();
    } else {
        circles::hide();
        crate::dock::shutdown();
        app().board.borrow_mut().view = view;
        show();
    }
    app().save_config();
}

struct State {
    hwnd: HWND,
    edit: HWND,
    list: HWND,
    font: HFONT,
    dpi: u32,
    wheel: i32,
    entries: Vec<items::Item>,
    matches: Vec<PathBuf>,
    first: usize,
    hover: Option<usize>,
    cells: usize,
    vertical: bool,
}

thread_local! {
    static ACTIVE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn handles() -> Option<(HWND, HWND, HWND)> {
    ACTIVE.with(|s| s.borrow().as_ref().map(|v| (v.hwnd, v.edit, v.list)))
}

pub fn close() {
    let state = ACTIVE.with(|s| s.borrow_mut().take());
    if let Some(v) = state {
        unsafe {
            DestroyWindow(v.hwnd);
            DeleteObject(v.font);
        }
    }
}

fn paths() -> Vec<PathBuf> {
    let recent = circles::recent_paths();
    view::all_refs(&app().board.borrow(), &recent)
        .into_iter()
        .filter_map(|slot| match slot {
            SlotRef::Item(path) => Some(path),
            _ => None,
        })
        .collect()
}

pub fn show() {
    if let Some((hwnd, _, _)) = handles() {
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
        }
        return;
    }
    let classic = current() == View::Classic;
    let name = win::wide("DeskTuk.Views");
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return;
        }
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            name.as_ptr(),
            win::wide("DeskTuk").as_ptr(),
            WS_POPUP | WS_CLIPCHILDREN,
            point.x,
            point.y,
            1,
            1,
            null_mut(),
            null_mut(),
            instance,
            null_mut(),
        );
        if hwnd.is_null() {
            return;
        }
        let corner = 2i32; // round
        DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, (&corner as *const i32).cast(), 4);
        DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR as u32, (&theme::BORDER as *const u32).cast(), 4);
        let dpi = GetDpiForWindow(hwnd).max(96);
        let font = theme::font(dpi, false, 105);
        let child = |class: &str, style: u32, id: usize| {
            let control = CreateWindowExW(
                0,
                win::wide(class).as_ptr(),
                win::wide("").as_ptr(),
                WS_VISIBLE | WS_CHILD | WS_TABSTOP | style,
                0,
                0,
                1,
                1,
                hwnd,
                id as _,
                instance,
                null_mut(),
            );
            if !control.is_null() {
                SendMessageW(control, WM_SETFONT, font as usize, 1);
                SetWindowSubclass(control, Some(keyboard), 1, 0);
            }
            control
        };
        let (edit, list) = if classic {
            (
                child("EDIT", ES_AUTOHSCROLL as u32, 1),
                child("LISTBOX", WS_VSCROLL | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32, 2),
            )
        } else {
            (null_mut(), null_mut())
        };
        if classic && (edit.is_null() || list.is_null()) {
            DestroyWindow(hwnd);
            DeleteObject(font);
            return;
        }
        ACTIVE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                edit,
                list,
                font,
                dpi,
                wheel: 0,
                entries: Vec::new(),
                matches: Vec::new(),
                first: 0,
                hover: None,
                cells: 1,
                vertical: false,
            })
        });
        if classic {
            SendMessageW(list, LB_SETITEMHEIGHT, 0, win::scale(36, dpi) as isize);
            SendMessageW(edit, 0x1501, 1, win::wide(i18n::choose("Dosyaları ara", "Search files")).as_ptr() as isize);
        }
        crate::host::exclude_from_peek(hwnd);
        refresh();
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

/// Icons in the strip at once. The wheel and the arrow keys reach the rest.
const SHOWN: usize = 16;

fn layout(work: RECT, edge: Edge, count: usize, dpi: u32) -> (RECT, usize, bool) {
    let scale = |v| win::scale(v, dpi);
    let gap = if work.right - work.left > scale(400) && work.bottom - work.top > scale(300) { scale(10) } else { 0 };
    let work = win::rect(work.left + gap, work.top + gap, work.right - gap, work.bottom - gap);
    let vertical = matches!(edge, Edge::Left | Edge::Right);
    let (width, height) = (work.right - work.left, work.bottom - work.top);
    let length = if vertical { height } else { width };
    let cells = count.clamp(1, SHOWN).min(((length - scale(16)) / scale(68)).max(1) as usize);
    let span = (cells as i32 * scale(68) + scale(16)).min(length);
    let (w, h) = if vertical { (scale(152).min(width), span) } else { (span.max(scale(240)).min(width), scale(112).min(height)) };
    let x = match edge {
        Edge::Left => work.left,
        Edge::Right => work.right - w,
        _ => work.left + (width - w) / 2,
    };
    let y = match edge {
        Edge::Top => work.top,
        Edge::Bottom => work.bottom - h,
        _ => work.top + (height - h) / 2,
    };
    (win::rect(x, y, x + w, y + h), cells, vertical)
}

/// Text and rows follow a change of display scaling while the view is open.
fn rescale(dpi: u32) {
    let changed = ACTIVE.with(|s| {
        let mut state = s.borrow_mut();
        let v = state.as_mut().filter(|v| v.dpi != dpi)?;
        v.dpi = dpi;
        let font = theme::font(dpi, false, 105);
        Some((std::mem::replace(&mut v.font, font), font, v.edit, v.list))
    });
    let Some((old, font, edit, list)) = changed else { return };
    unsafe {
        for control in [edit, list].into_iter().filter(|c| !c.is_null()) {
            SendMessageW(control, WM_SETFONT, font as usize, 1);
        }
        if !list.is_null() {
            SendMessageW(list, LB_SETITEMHEIGHT, 0, win::scale(36, dpi) as isize);
        }
        DeleteObject(old);
    }
}

/// Whole notches in a wheel message. Touchpads send many small parts of one.
fn notches(rest: &mut i32, delta: i32) -> isize {
    *rest = if *rest != 0 && (*rest > 0) != (delta > 0) { delta } else { *rest + delta };
    let whole = *rest / WHEEL_DELTA as i32;
    *rest %= WHEEL_DELTA as i32;
    whole as isize
}

fn place() {
    let Some((hwnd, edit, list)) = handles() else { return };
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let mut monitor = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor) } == 0 {
        return;
    }
    rescale(dpi);
    let work = monitor.rcWork;
    let scale = |v| win::scale(v, dpi);
    let edge = app().board.borrow().shelf_edge;
    let count = ACTIVE.with(|s| s.borrow().as_ref().map_or(0, |v| v.entries.len()));
    let (rect, cells, vertical) = if edit.is_null() {
        layout(work, edge, count, dpi)
    } else {
        let w = scale(480).min(work.right - work.left);
        let h = scale(440).min(work.bottom - work.top);
        let gap = scale(10);
        (
            win::rect((work.right - w - gap).max(work.left), work.top + gap, work.right - gap, (work.top + gap + h).min(work.bottom)),
            1,
            false,
        )
    };
    ACTIVE.with(|s| {
        if let Some(v) = s.borrow_mut().as_mut() {
            v.cells = cells;
            v.vertical = vertical;
            v.first = v.first.min(count.saturating_sub(cells));
        }
    });
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    unsafe {
        SetWindowPos(hwnd, HWND_TOPMOST, rect.left, rect.top, w, h, SWP_NOACTIVATE);
        if !edit.is_null() {
            MoveWindow(edit, scale(12), scale(12), w - scale(24), scale(30), 1);
            MoveWindow(list, scale(12), scale(52), w - scale(24), h - scale(64), 1);
        }
        InvalidateRect(hwnd, std::ptr::null(), 1);
    }
}

pub fn refresh() {
    let Some((_, edit, _)) = handles() else { return };
    let paths = paths();
    let changed = ACTIVE.with(|s| {
        let mut state = s.borrow_mut();
        let Some(v) = state.as_mut() else { return false };
        if v.entries.iter().map(|x| &x.path).eq(paths.iter()) {
            return false;
        }
        v.entries = paths.into_iter().map(items::Item::placeholder).collect();
        v.hover = None;
        true
    });
    place();
    if edit.is_null() {
        load_visible();
    } else if changed {
        filter();
        let paths = ACTIVE.with(|s| s.borrow().as_ref().map_or(Vec::new(), |v| v.entries.iter().map(|x| x.path.clone()).collect()));
        items::spawn_loader(app().controller.get(), paths);
    }
}

fn load_visible() {
    let paths = ACTIVE.with(|s| {
        let mut state = s.borrow_mut();
        let Some(v) = state.as_mut() else { return Vec::new() };
        v.entries.iter_mut().skip(v.first).take(v.cells).filter(|x| x.cached_icon().is_null()).map(|x| x.path.clone()).collect()
    });
    items::spawn_loader(app().controller.get(), paths);
}

pub fn icons(metas: Vec<(PathBuf, items::Meta, items::LoadedIcon)>) {
    let hwnd = ACTIVE.with(|s| {
        let mut state = s.borrow_mut();
        let v = state.as_mut()?;
        for (path, meta, icon) in metas {
            if let Some(item) = v.entries.iter_mut().find(|e| e.path == path) {
                item.apply(meta);
                item.set_icon(icon);
            }
        }
        Some(if v.list.is_null() { v.hwnd } else { v.list })
    });
    if let Some(hwnd) = hwnd {
        unsafe {
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
    }
}

fn filter() {
    let Some((_, edit, list)) = handles() else { return };
    if edit.is_null() {
        return;
    }
    let mut buf = [0u16; 256];
    unsafe {
        GetWindowTextW(edit, buf.as_mut_ptr(), 256);
    }
    let query = win::from_wide(&buf);
    let matches = ACTIVE.with(|s| {
        let mut state = s.borrow_mut();
        let Some(v) = state.as_mut() else { return Vec::new() };
        let slots: Vec<_> = v.entries.iter().map(|item| SlotRef::Item(item.path.clone())).collect();
        v.matches = view::filter_refs(&slots, &query)
            .into_iter()
            .filter_map(|r| match r {
                SlotRef::Item(path) => Some(path),
                _ => None,
            })
            .collect();
        v.matches.clone()
    });
    unsafe {
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for path in matches {
            let text = win::wide(path);
            SendMessageW(list, LB_ADDSTRING, 0, text.as_ptr() as isize);
        }
        SendMessageW(list, LB_SETCURSEL, 0, 0);
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        InvalidateRect(list, std::ptr::null(), 1);
    }
}

fn open_selected() {
    let Some((_, _, list)) = handles() else { return };
    let index = if list.is_null() { None } else { Some(unsafe { SendMessageW(list, LB_GETCURSEL, 0, 0) } as usize) };
    let path = ACTIVE.with(|s| {
        let state = s.borrow();
        let v = state.as_ref()?;
        if let Some(i) = index {
            v.matches.get(i).cloned()
        } else {
            v.entries.get(v.hover?).map(|x| x.path.clone())
        }
    });
    if let Some(path) = path {
        items::launch(path, app().controller.get());
    }
}

fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(dc, theme::BG);
        FillRect(dc, &rect, brush);
        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = |v| win::scale(v, dpi);
        let edge = app().board.borrow().shelf_edge;
        ACTIVE.with(|state| {
            let state = state.borrow();
            let Some(v) = state.as_ref().filter(|v| v.edit.is_null()) else { return };
            let old = SelectObject(dc, v.font);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, theme::TEXT);
            let vertical = v.vertical;
            let span = if vertical { rect.bottom } else { rect.right };
            let start = (span - v.cells as i32 * scale(68)) / 2;
            let mut label = None;
            for (offset, item) in v.entries.iter().skip(v.first).take(v.cells).enumerate() {
                let center = start + offset as i32 * scale(68) + scale(34);
                let selected = v.hover == Some(v.first + offset);
                // The neighbours grow a little too, so the strip swells around the pointer.
                let size = scale(match v.hover.map(|h| h.abs_diff(v.first + offset)) {
                    Some(0) => 64,
                    Some(1) => 54,
                    _ => 44,
                });
                let (cx, cy) = match edge {
                    Edge::Left => (scale(38), center),
                    Edge::Right => (rect.right - scale(38), center),
                    Edge::Top => (center, scale(38)),
                    Edge::Bottom => (center, rect.bottom - scale(38)),
                };
                let icon = item.cached_icon();
                if icon.is_null() {
                    let half = size / 2 - scale(4);
                    SetDCBrushColor(dc, theme::RAISED);
                    let shape = CreateRoundRectRgn(cx - half, cy - half, cx + half, cy + half, scale(12), scale(12));
                    FillRgn(dc, shape, brush);
                    DeleteObject(shape);
                } else {
                    DrawIconEx(dc, cx - size / 2, cy - size / 2, icon, size, size, 0, null_mut(), DI_NORMAL);
                }
                if selected {
                    let area = match edge {
                        Edge::Top => name_area(cx, scale(76), rect.bottom, rect.right, scale(150)),
                        Edge::Bottom => name_area(cx, 0, scale(36), rect.right, scale(150)),
                        Edge::Left => win::rect(scale(76), cy - scale(30), rect.right, cy + scale(30)),
                        Edge::Right => win::rect(0, cy - scale(30), rect.right - scale(76), cy + scale(30)),
                    };
                    label = Some((area, item.name.as_str()));
                }
            }
            if v.entries.is_empty() {
                label = Some((rect, i18n::choose("Dosya yok", "No files")));
            }
            if let Some((mut area, name)) = label {
                let mut text = win::wide(name);
                DrawTextW(dc, text.as_mut_ptr(), -1, &mut area, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
            }
            SelectObject(dc, old);
        });
        EndPaint(hwnd, &ps);
    }
}

/// The file name sits over its icon and stays inside the strip.
fn name_area(center: i32, top: i32, bottom: i32, width: i32, half: i32) -> RECT {
    let left = (center - half).min(width - 2 * half - 4).max(4);
    win::rect(left, top, (left + 2 * half).min(width - 4), bottom)
}

/// One row of the Classic list: icon, name, folder.
fn draw_row(row: &DRAWITEMSTRUCT) {
    unsafe {
        let (dc, r) = (row.hDC, row.rcItem);
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(dc, if row.itemState & ODS_SELECTED != 0 { theme::RAISED } else { theme::BG });
        FillRect(dc, &r, brush);
        SetBkMode(dc, TRANSPARENT as i32);
        ACTIVE.with(|state| {
            let state = state.borrow();
            let Some(v) = state.as_ref() else { return };
            let Some(item) = v.matches.get(row.itemID as usize).and_then(|path| v.entries.iter().find(|x| &x.path == path)) else { return };
            let height = r.bottom - r.top;
            let size = height * 7 / 10;
            let edge = (height - size) / 2;
            let icon = item.cached_icon();
            if !icon.is_null() {
                DrawIconEx(dc, r.left + edge, r.top + edge, icon, size, size, 0, null_mut(), DI_NORMAL);
            }
            let left = r.left + height + edge;
            let split = left + (r.right - left) * 7 / 10;
            let flags = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;
            SetTextColor(dc, theme::TEXT);
            let mut name = win::wide(&item.name);
            DrawTextW(dc, name.as_mut_ptr(), -1, &mut win::rect(left, r.top, split - edge, r.bottom), flags);
            SetTextColor(dc, theme::MUTED);
            let mut folder = win::wide(item.path.parent().and_then(|x| x.file_name()).unwrap_or_default());
            DrawTextW(dc, folder.as_mut_ptr(), -1, &mut win::rect(split, r.top, r.right - edge, r.bottom), flags | DT_RIGHT);
        });
    }
}

fn hover(hwnd: HWND, point: Option<POINT>) {
    let mut rect = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut rect);
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let size = win::scale(68, dpi);
    let changed = ACTIVE.with(|state| {
        let mut state = state.borrow_mut();
        let Some(v) = state.as_mut() else { return false };
        let next = point.and_then(|point| {
            let (axis, length) = if v.vertical { (point.y, rect.bottom) } else { (point.x, rect.right) };
            let offset = axis - (length - v.cells as i32 * size) / 2;
            if offset < 0 {
                return None;
            }
            let slot = (offset / size) as usize;
            (slot < v.cells && v.first + slot < v.entries.len()).then_some(v.first + slot)
        });
        if v.hover == next {
            return false;
        }
        v.hover = next;
        true
    });
    if changed {
        unsafe {
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
    }
}

fn step(hwnd: HWND, delta: isize, scroll: bool) {
    let changed = ACTIVE.with(|state| {
        let mut state = state.borrow_mut();
        let Some(v) = state.as_mut() else { return false };
        if v.entries.is_empty() {
            return false;
        }
        let old = v.first;
        if scroll {
            v.first = v.first.saturating_add_signed(delta).min(v.entries.len().saturating_sub(v.cells));
            v.hover = None;
        } else {
            let next = v.hover.map_or(v.first, |i| i.saturating_add_signed(delta)).min(v.entries.len() - 1);
            v.hover = Some(next);
            v.first = v.first.min(next).max((next + 1).saturating_sub(v.cells));
        }
        old != v.first
    });
    if changed {
        load_visible();
    }
    unsafe {
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

unsafe extern "system" fn keyboard(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
    if msg == WM_KEYDOWN {
        if let Some((parent, edit, list)) = handles() {
            match w as u16 {
                VK_RETURN => {
                    open_selected();
                    return 0;
                }
                VK_ESCAPE => {
                    ShowWindow(parent, SW_HIDE);
                    return 0;
                }
                VK_TAB => {
                    SetFocus(if hwnd == edit { list } else { edit });
                    return 0;
                }
                VK_DOWN | VK_UP if hwnd == edit => {
                    let current = SendMessageW(list, LB_GETCURSEL, 0, 0);
                    let count = SendMessageW(list, LB_GETCOUNT, 0, 0);
                    let next = if w as u16 == VK_DOWN { (current + 1).min(count - 1) } else { (current - 1).max(0) };
                    if next >= 0 {
                        SendMessageW(list, LB_SETCURSEL, next as usize, 0);
                    }
                    return 0;
                }
                _ => {}
            }
        }
    }
    if msg == WM_CHAR && matches!(w, 9 | 13 | 27) {
        return 0;
    }
    DefSubclassProc(hwnd, msg, w, l)
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => paint(hwnd),
        WM_DRAWITEM => {
            draw_row(&*(l as *const DRAWITEMSTRUCT));
            return 1;
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let color = if msg == WM_CTLCOLOREDIT { theme::SURFACE } else { theme::BG };
            SetTextColor(w as HDC, theme::TEXT);
            SetBkColor(w as HDC, color);
            SetDCBrushColor(w as HDC, color);
            return GetStockObject(DC_BRUSH) as LRESULT;
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => place(),
        WM_CONTEXTMENU => {
            let mut point = POINT { x: win::x_lparam(l), y: win::y_lparam(l) };
            if point.x == -1 && point.y == -1 {
                GetCursorPos(&mut point);
            }
            circles::circle_menu(circles::circle_win::Which::Recent, point);
        }
        WM_COMMAND if w & 0xffff == 1 && w >> 16 == EN_CHANGE as usize => filter(),
        WM_COMMAND if w & 0xffff == 2 && w >> 16 == LBN_DBLCLK as usize => open_selected(),
        WM_MOUSEMOVE if current() == View::Dock => {
            let mut tracking = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut tracking);
            hover(hwnd, Some(POINT { x: win::x_lparam(l), y: win::y_lparam(l) }));
        }
        WM_MOUSELEAVE => hover(hwnd, None),
        WM_LBUTTONUP if current() == View::Dock => {
            hover(hwnd, Some(POINT { x: win::x_lparam(l), y: win::y_lparam(l) }));
            open_selected();
        }
        WM_MOUSEWHEEL if current() == View::Dock => {
            let delta = (w >> 16) as i16 as i32;
            let moved = ACTIVE.with(|s| s.borrow_mut().as_mut().map_or(0, |v| notches(&mut v.wheel, delta)));
            if moved != 0 {
                step(hwnd, -moved, true);
            }
        }
        WM_KEYDOWN if matches!(w as u16, VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN) => {
            step(hwnd, if matches!(w as u16, VK_LEFT | VK_UP) { -1 } else { 1 }, false)
        }
        WM_KEYDOWN if w as u16 == VK_RETURN => open_selected(),
        WM_CLOSE | WM_KEYDOWN if msg == WM_CLOSE || w as u16 == VK_ESCAPE => {
            ShowWindow(hwnd, SW_HIDE);
        }
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

#[test]
fn dock_fits_each_work_area_and_scrolls_large_collections() {
    let work = win::rect(-1440, 20, 0, 880);
    for edge in [Edge::Top, Edge::Left, Edge::Bottom, Edge::Right] {
        let (rect, cells, _) = layout(work, edge, 500, 144);
        assert!(rect.left >= work.left && rect.right <= work.right && rect.top >= work.top && rect.bottom <= work.bottom);
        assert!(cells > 0 && cells < 500);
    }
}

#[test]
fn touchpad_scroll_adds_up_to_whole_notches() {
    let mut rest = 0;
    let moved: Vec<_> = [30, 30, 30, 30, 30, -30, -90, 240].into_iter().map(|d| notches(&mut rest, d)).collect();
    assert_eq!(moved, [0, 0, 0, 1, 0, 0, -1, 2]);
}

#[test]
fn view_and_find_settings_round_trip_without_losing_references() {
    let mut config = crate::config::parse_config("circle=Work|10|20\ncitem=Work||C:\\notes.txt\n");
    let original = config.board.circles.clone();
    for mode in View::ALL {
        config.board.view = mode;
        config.board.shelf_edge = Edge::Top;
        config.board.find_key = crate::find::KEYS[1];
        config.board.find_folders = vec![PathBuf::from(r"C:\Music")];
        let restored = crate::config::parse_config(&crate::config::render_config(&config));
        assert_eq!(restored, config);
        assert_eq!(restored.board.circles, original);
    }
}
