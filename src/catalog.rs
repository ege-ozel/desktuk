//! One searchable catalog, embedded in the dock or moved into its compact popover.
//! Native edit/list controls; no filesystem crawling, polling or duplicate catalog state.
use crate::circles::{
    circle_win::Which,
    view::{self, SlotRef},
};
use crate::{app::app, circles, dock_layout, i18n, theme, win};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, EM_SETSEL, ODS_SELECTED, WM_MOUSELEAVE};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "DeskTuk.Catalog";
const POPUP_CLASS: &str = "DeskTuk.CatalogPopup";
pub const HEADER: i32 = 48;
pub const ROW_HEIGHT: i32 = 28;
pub const MAX_ROWS: usize = 7;
#[derive(Clone, Copy)]
pub(crate) enum Entry {
    All,
    Target(Which),
}
#[derive(Clone)]
enum Row {
    Scope(Entry, String),
    File(PathBuf),
}
struct State {
    hwnd: HWND,
    edit: HWND,
    list: HWND,
    font: HFONT,
    brush: HBRUSH,
    scopes: Vec<(Entry, String)>,
    files: Vec<SlotRef>,
    matches: Vec<Row>,
    hover: Option<usize>,
    tracking: bool,
    dpi: u32,
}
thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static POPUP: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static READY: Cell<bool> = const { Cell::new(false) };
}
pub(crate) fn entries() -> Vec<(Entry, String)> {
    let Ok(board) = app().board.try_borrow() else { return Vec::new() };
    let mut rows = vec![(Entry::All, i18n::choose("Tümü", "All").into()), (Entry::Target(Which::Recent), i18n::text("Recent").into())];
    rows.extend(board.circles.iter().enumerate().map(|(ci, c)| (Entry::Target(Which::User(ci)), c.name.clone())));
    rows
}
fn handles() -> Option<(HWND, HWND, HWND)> {
    STATE.with(|s| s.borrow().as_ref().map(|s| (s.hwnd, s.edit, s.list)))
}
fn register() {
    if READY.replace(true) {
        return;
    }
    let classes: [(&str, WNDPROC); 2] = [(CLASS, Some(widget_proc)), (POPUP_CLASS, Some(popup_proc))];
    for (name, proc) in classes {
        let name = win::wide(name);
        let wc = WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
            lpszClassName: name.as_ptr(),
            hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
            ..unsafe { std::mem::zeroed() }
        };
        unsafe { RegisterClassW(&wc) };
    }
}
fn ensure(dock: HWND) -> bool {
    if handles().is_some() {
        return true;
    }
    register();
    let dpi = unsafe { GetDpiForWindow(dock) }.max(96);
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let hwnd = CreateWindowExW(
            0,
            win::wide(CLASS).as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_CLIPCHILDREN,
            0,
            0,
            1,
            1,
            dock,
            9 as _,
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return false;
        }
        let child = |class: &str, style, id| {
            CreateWindowExW(
                0,
                win::wide(class).as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | style,
                0,
                0,
                1,
                1,
                hwnd,
                id as _,
                instance,
                std::ptr::null(),
            )
        };
        let edit = child("EDIT", ES_AUTOHSCROLL as u32 | ES_NOHIDESEL as u32, 1);
        let list = child(
            "LISTBOX",
            WS_VSCROLL | LBS_NOTIFY as u32 | LBS_NODATA as u32 | LBS_OWNERDRAWFIXED as u32 | LBS_NOINTEGRALHEIGHT as u32,
            2,
        );
        if edit.is_null() || list.is_null() {
            DestroyWindow(hwnd);
            return false;
        }
        let font = theme::font(dpi, false, 110);
        let brush = CreateSolidBrush(theme::BG);
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                edit,
                list,
                font,
                brush,
                scopes: Vec::new(),
                files: Vec::new(),
                matches: Vec::new(),
                hover: None,
                tracking: false,
                dpi,
            })
        });
        for control in [edit, list] {
            SendMessageW(control, WM_SETFONT, font as usize, 1);
            SetWindowSubclass(control, Some(input_proc), 1, 0);
        }
        SendMessageW(edit, 0x00c5, 80, 0);
    }
    refresh();
    true
}
fn text(edit: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(edit).max(0) as usize;
        let mut value = vec![0u16; len + 1];
        let len = GetWindowTextW(edit, value.as_mut_ptr(), value.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&value[..len])
    }
}
pub fn refresh() {
    let Some((_, edit, _)) = handles() else { return };
    let scopes = entries();
    let recent = circles::recent_paths();
    let files = app().board.try_borrow().map(|b| view::all_refs(&b, &recent)).unwrap_or_default();
    STATE.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            s.scopes = scopes;
            s.files = files;
        }
    });
    unsafe { SendMessageW(edit, 0x1501, 1, win::wide(i18n::choose("Dosya ara…", "Search files…")).as_ptr() as isize) };
    filter();
}
fn filter() {
    let Some((_, edit, list)) = handles() else { return };
    let query = text(edit);
    let count = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let s = state.as_mut()?;
        s.matches = if query.is_empty() {
            s.scopes.iter().map(|(entry, name)| Row::Scope(*entry, name.clone())).collect()
        } else {
            view::filter_refs(&s.files, &query)
                .into_iter()
                .filter_map(|slot| if let SlotRef::Item(p) = slot { Some(Row::File(p)) } else { None })
                .collect()
        };
        s.hover = None;
        Some(s.matches.len())
    });
    if let Some(count) = count {
        unsafe {
            SendMessageW(list, WM_SETREDRAW, 0, 0);
            SendMessageW(list, LB_SETCOUNT, count, 0);
            SendMessageW(list, LB_SETCURSEL, if query.is_empty() || count == 0 { usize::MAX } else { 0 }, 0);
            SendMessageW(list, LB_SETTOPINDEX, 0, 0);
            SendMessageW(list, WM_SETREDRAW, 1, 0);
            InvalidateRect(list, std::ptr::null(), 0);
        }
    }
}
fn layout(dpi: u32) {
    let Some((hwnd, edit, list)) = handles() else { return };
    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect) };
    let sc = |v| win::scale(v, dpi);
    let old_font = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let s = state.as_mut()?;
        if s.dpi == dpi {
            return None;
        }
        let old = s.font;
        s.font = theme::font(dpi, false, 110);
        s.dpi = dpi;
        Some((old, s.font))
    });
    unsafe {
        if let Some((old, font)) = old_font {
            SendMessageW(edit, WM_SETFONT, font as usize, 0);
            SendMessageW(list, WM_SETFONT, font as usize, 0);
            DeleteObject(old);
        }
        SetWindowPos(edit, std::ptr::null_mut(), sc(14), sc(12), (rect.right - sc(28)).max(1), sc(24), SWP_NOZORDER | SWP_NOACTIVATE);
        SetWindowPos(
            list,
            std::ptr::null_mut(),
            sc(7),
            sc(HEADER),
            (rect.right - sc(14)).max(1),
            (rect.bottom - sc(HEADER + 6)).max(1),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        SendMessageW(list, LB_SETITEMHEIGHT, 0, sc(ROW_HEIGHT) as isize);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}
pub fn hide_popup() {
    crate::hint::hide();
    let popup = POPUP.get();
    if !popup.is_null() {
        unsafe { ShowWindow(popup, SW_HIDE) };
    }
}
pub fn scroll(w: WPARAM, l: LPARAM) {
    if let Some((_, _, list)) = handles() {
        unsafe { SendMessageW(list, WM_MOUSEWHEEL, w, l) };
    }
}
pub fn mount(dock: HWND, expanded: bool, top: i32, width: i32, height: i32) {
    if !ensure(dock) {
        return;
    }
    let Some((widget, _, _)) = handles() else { return };
    hide_popup();
    unsafe {
        if expanded {
            if GetParent(widget) != dock {
                SetParent(widget, dock);
            }
            SetWindowPos(
                widget,
                std::ptr::null_mut(),
                1,
                top,
                (width - 2).max(1),
                height.max(1),
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            layout(GetDpiForWindow(dock).max(96));
        } else {
            ShowWindow(widget, SW_HIDE);
        }
    }
}
pub fn toggle(dock: HWND, edge: dock_layout::Edge, work: RECT) {
    if !ensure(dock) {
        return;
    }
    let mut popup = POPUP.get();
    if !popup.is_null() && unsafe { IsWindowVisible(popup) } != 0 {
        circles::launcher::close();
        hide_popup();
        return;
    }
    if popup.is_null() {
        unsafe {
            popup = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                win::wide(POPUP_CLASS).as_ptr(),
                win::wide("DeskTuk").as_ptr(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1,
                1,
                dock,
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            if popup.is_null() {
                return;
            }
            POPUP.set(popup);
            let corner = 2i32;
            DwmSetWindowAttribute(popup, DWMWA_WINDOW_CORNER_PREFERENCE as u32, (&corner as *const i32).cast(), 4);
            DwmSetWindowAttribute(popup, DWMWA_BORDER_COLOR as u32, (&theme::MINT as *const u32).cast(), 4);
            crate::host::exclude_from_peek(popup);
        }
    }
    refresh();
    let Some((widget, edit, _)) = handles() else { return };
    let dpi = unsafe { GetDpiForWindow(dock) }.max(96);
    let sc = |v| win::scale(v, dpi);
    let anchor = win::window_rect(dock);
    let count = entries().len().clamp(1, MAX_ROWS) as i32;
    let size = (sc(168), sc(HEADER + count * ROW_HEIGHT + 8));
    let r = dock_layout::adjacent(
        (anchor.left, anchor.top, anchor.right, anchor.bottom),
        (work.left, work.top, work.right, work.bottom),
        size,
        edge,
        sc(4),
    );
    unsafe {
        SetParent(widget, popup);
        SetWindowPos(popup, HWND_TOPMOST, r.0, r.1, r.2 - r.0, r.3 - r.1, SWP_NOACTIVATE);
        let region = CreateRoundRectRgn(0, 0, r.2 - r.0 + 1, r.3 - r.1 + 1, sc(12), sc(12));
        if !region.is_null() && SetWindowRgn(popup, region, 0) == 0 {
            DeleteObject(region);
        }
        SetWindowPos(widget, std::ptr::null_mut(), 1, 1, r.2 - r.0 - 2, r.3 - r.1 - 2, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        layout(dpi);
        ShowWindow(popup, SW_SHOWNORMAL);
        SetForegroundWindow(popup);
        SetFocus(edit);
    }
}
pub fn focus_changed(next: HWND) {
    let popup = POPUP.get();
    if !popup.is_null() && next != popup && next != circles::launcher::window() && unsafe { IsChild(popup, next) } == 0 {
        hide_popup();
    }
}
pub fn shutdown() {
    let state = STATE.with(|s| s.borrow_mut().take());
    if let Some(s) = state {
        unsafe {
            DestroyWindow(s.hwnd);
            DeleteObject(s.font);
            DeleteObject(s.brush);
        }
    }
    let popup = POPUP.replace(std::ptr::null_mut());
    if !popup.is_null() {
        unsafe { DestroyWindow(popup) };
    }
}
fn activate(scopes_only: bool) {
    let Some((widget, _, list)) = handles() else { return };
    let index = unsafe { SendMessageW(list, LB_GETCURSEL, 0, 0) };
    let row = STATE.with(|s| s.borrow().as_ref().and_then(|s| s.matches.get(index as usize).cloned()));
    match row {
        Some(Row::Scope(entry, _)) => {
            let target = match entry {
                Entry::All => None,
                Entry::Target(which) => Some(which.target()),
            };
            let anchor = win::window_rect(widget);
            let owner = unsafe { GetAncestor(widget, GA_ROOT) };
            circles::launcher::open_from_catalog(target, owner, anchor);
        }
        Some(Row::File(path)) if !scopes_only => {
            hide_popup();
            let _ = crate::items::open(&path, app().controller.get());
        }
        _ => {}
    }
}
fn draw_entry(dc: HDC, rect: RECT, label: &str, scope: bool, highlighted: bool, dpi: u32, font: HFONT) {
    unsafe {
        let old = SelectObject(dc, font);
        SetDCBrushColor(dc, if highlighted { theme::RAISED } else { theme::BG });
        FillRect(dc, &rect, GetStockObject(DC_BRUSH));
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, if highlighted { theme::MINT } else { theme::MUTED });
        let mut bounds = rect;
        bounds.left += win::scale(8, dpi);
        bounds.right -= win::scale(if scope { 20 } else { 5 }, dpi);
        DrawTextW(dc, win::wide(label).as_mut_ptr(), -1, &mut bounds, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        if scope {
            bounds.left = rect.right - win::scale(16, dpi);
            bounds.right = rect.right - win::scale(2, dpi);
            DrawTextW(dc, win::wide("›").as_mut_ptr(), -1, &mut bounds, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
        SelectObject(dc, old);
    }
}
unsafe extern "system" fn widget_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_MOUSEACTIVATE => MA_ACTIVATE as LRESULT,
        WM_SIZE => {
            layout(GetDpiForWindow(hwnd).max(96));
            0
        }
        WM_COMMAND if w & 0xffff == 1 && (w >> 16) & 0xffff == EN_CHANGE as usize => {
            filter();
            0
        }
        WM_COMMAND if w & 0xffff == 2 && (w >> 16) & 0xffff == LBN_DBLCLK as usize => {
            activate(false);
            0
        }
        WM_MEASUREITEM => {
            let measure = &mut *(l as *mut windows_sys::Win32::UI::Controls::MEASUREITEMSTRUCT);
            measure.itemHeight = win::scale(ROW_HEIGHT, GetDpiForWindow(hwnd).max(96)) as u32;
            1
        }
        WM_DRAWITEM if w == 2 => {
            let draw = &*(l as *const DRAWITEMSTRUCT);
            let row = STATE.with(|s| {
                s.borrow()
                    .as_ref()
                    .and_then(|s| Some((s.matches.get(draw.itemID as usize)?.clone(), s.font, s.hover == Some(draw.itemID as usize))))
            });
            if let Some((row, font, hover)) = row {
                let (label, scope) = match row {
                    Row::Scope(_, name) => (name, true),
                    Row::File(p) => (p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned(), false),
                };
                draw_entry(
                    draw.hDC,
                    draw.rcItem,
                    &label,
                    scope,
                    hover || draw.itemState & ODS_SELECTED != 0,
                    GetDpiForWindow(hwnd).max(96),
                    font,
                );
            }
            1
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            SetTextColor(w as HDC, theme::TEXT);
            SetBkColor(w as HDC, theme::BG);
            STATE.with(|s| s.borrow().as_ref().map_or(0, |s| s.brush as LRESULT))
        }
        WM_PAINT => {
            let mut ps = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect);
            SetDCBrushColor(dc, theme::BG);
            FillRect(dc, &rect, GetStockObject(DC_BRUSH));
            let dpi = GetDpiForWindow(hwnd).max(96);
            let sc = |v| win::scale(v, dpi);
            let pen = CreatePen(PS_SOLID, 1, theme::BORDER);
            let old_pen = SelectObject(dc, pen);
            let old_brush = SelectObject(dc, GetStockObject(DC_BRUSH));
            RoundRect(dc, sc(7), sc(6), rect.right - sc(7), sc(40), sc(8), sc(8));
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);
            DeleteObject(pen);
            EndPaint(hwnd, &ps);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}
unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ACTIVATE if w & 0xffff == WA_INACTIVE as usize => {
            focus_changed(l as HWND);
            0
        }
        WM_CLOSE => {
            circles::launcher::close();
            hide_popup();
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect);
            SetDCBrushColor(dc, theme::BG);
            FillRect(dc, &rect, GetStockObject(DC_BRUSH));
            SetDCBrushColor(dc, theme::MINT);
            FrameRect(dc, &rect, GetStockObject(DC_BRUSH));
            EndPaint(hwnd, &ps);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}
unsafe extern "system" fn input_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _id: usize, _data: usize) -> LRESULT {
    let controls = handles();
    match msg {
        WM_LBUTTONDOWN => {
            crate::hint::hide();
            if let Some((widget, _, _)) = controls {
                SetForegroundWindow(GetAncestor(widget, GA_ROOT));
            }
            if let Some((_, _, list)) = controls.filter(|(_, _, list)| *list == hwnd) {
                let hit = SendMessageW(list, LB_ITEMFROMPOINT, 0, l) as u32;
                let row = STATE.with(|s| s.borrow().as_ref().and_then(|s| s.matches.get((hit & 0xffff) as usize).cloned()));
                if let (0, Some(Row::File(path))) = (hit >> 16, row) {
                    if circles::external_drag::drag_from_list(list, l, app().controller.get(), &path) {
                        return 0;
                    }
                    // DragDetect consumed the release; give the list its click back.
                    DefSubclassProc(hwnd, msg, w, l);
                    return SendMessageW(hwnd, WM_LBUTTONUP, 0, l);
                }
            }
            DefSubclassProc(hwnd, msg, w, l)
        }
        WM_LBUTTONUP if controls.is_some_and(|(_, _, list)| list == hwnd) => {
            let result = DefSubclassProc(hwnd, msg, w, l);
            activate(true);
            result
        }
        WM_MOUSEMOVE if controls.is_some_and(|(_, _, list)| list == hwnd) => {
            crate::hint::hover(hwnd, Some((win::window_rect(hwnd), crate::hint::Tip::Files)));
            let hit = SendMessageW(hwnd, LB_ITEMFROMPOINT, 0, l) as u32;
            let hover = (hit >> 16 == 0).then_some((hit & 0xffff) as usize);
            let (changed, track) = STATE.with(|s| {
                let mut s = s.borrow_mut();
                let Some(s) = s.as_mut() else { return (false, false) };
                let changed = s.hover != hover;
                s.hover = hover;
                let track = !s.tracking;
                s.tracking = true;
                (changed, track)
            });
            if changed {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            if track {
                let mut event = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut event);
            }
            DefSubclassProc(hwnd, msg, w, l)
        }
        WM_MOUSELEAVE => {
            crate::hint::hide();
            STATE.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    s.hover = None;
                    s.tracking = false;
                }
            });
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_KEYDOWN if w == VK_RETURN as usize => {
            activate(false);
            0
        }
        WM_KEYDOWN if w == VK_ESCAPE as usize => {
            if let Some((_, edit, _)) = controls {
                if text(edit).is_empty() {
                    hide_popup();
                } else {
                    SetWindowTextW(edit, win::wide("").as_ptr());
                    SetFocus(edit);
                }
            }
            0
        }
        WM_KEYDOWN if w == 0x41 && GetKeyState(VK_CONTROL as i32) < 0 => {
            if let Some((_, edit, _)) = controls {
                SetFocus(edit);
                SendMessageW(edit, EM_SETSEL, 0, -1);
            }
            0
        }
        WM_KEYDOWN if w == VK_DOWN as usize || w == VK_UP as usize => {
            if let Some((_, edit, list)) = controls {
                if hwnd == edit {
                    SetFocus(list);
                    let count = SendMessageW(list, LB_GETCOUNT, 0, 0);
                    if count > 0 {
                        SendMessageW(list, LB_SETCURSEL, if w == VK_UP as usize { (count - 1) as usize } else { 0 }, 0);
                    }
                    return 0;
                }
            }
            DefSubclassProc(hwnd, msg, w, l)
        }
        WM_KEYDOWN if w == VK_TAB as usize => {
            if let Some((_, edit, list)) = controls {
                SetFocus(if hwnd == edit { list } else { edit });
            }
            0
        }
        WM_CHAR if matches!(w, 1 | 9 | 13 | 27) => 0,
        WM_CHAR if w >= 32 || w == 8 => {
            if let Some((_, edit, list)) = controls {
                if hwnd == list {
                    SetFocus(edit);
                    SendMessageW(edit, msg, w, l);
                    return 0;
                }
            }
            DefSubclassProc(hwnd, msg, w, l)
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(input_proc), 1);
            DefSubclassProc(hwnd, msg, w, l)
        }
        _ => DefSubclassProc(hwnd, msg, w, l),
    }
}

#[cfg(test)]
pub(crate) fn paint_preview(dc: HDC, rect: RECT, dpi: u32, entries: &[(Entry, String)]) {
    let font = theme::font(dpi, false, 110);
    let sc = |v| win::scale(v, dpi);
    draw_entry(
        dc,
        win::rect(rect.left + sc(7), rect.top + sc(6), rect.right - sc(7), rect.top + sc(40)),
        i18n::choose("Dosya ara…", "Search files…"),
        false,
        false,
        dpi,
        font,
    );
    for (i, (_, name)) in entries.iter().enumerate() {
        let top = rect.top + sc(HEADER + i as i32 * ROW_HEIGHT);
        draw_entry(dc, win::rect(rect.left + sc(7), top, rect.right - sc(7), top + sc(ROW_HEIGHT)), name, true, false, dpi, font);
    }
    unsafe { DeleteObject(font) };
}
