//! Phase 2 circles UI: round circles on the desktop that open into a ring of their files
//! on hover. Spec: `docs/superpowers/specs/2026-10-13-circles-design.md`.
//!
//! * `model`, `geom`, `view`, `suggest` and the pure half of `desktop` are plain logic
//!   with unit tests.
//! * `circle_win`, `ring`, `rename`, `surface`, `draw` are the Win32 side.
//! * This file owns the runtime state and the commands (assign, rename, delete, ...).
//!
//! RefCell rule (AGENTS.md): code here uses `try_borrow*` on shared state and copies what
//! it needs into locals before any call that can pump messages or destroy a window.

mod align;
pub mod circle_win;
mod command;
pub mod desktop;
mod drag_capture;
mod drag_preview;
pub mod draw;
pub mod external_drag;
pub mod geom;
mod grid;
mod grid_overlay;
pub(crate) mod launcher;
pub mod look;
pub(crate) mod menu_contents;
pub mod model;
pub mod rename;
pub mod ring;
mod search_input;
mod setup;
pub mod suggest;
pub mod surface;
pub mod view;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use surface::Surface;
use windows_sys::Win32::Foundation::{HANDLE, HWND, POINT};
use windows_sys::Win32::Graphics::Gdi::{DeleteObject, HBITMAP};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::app::{app, TIMER_DESKTOP};
use crate::host::DesktopHost;
use crate::watch::Change;
use crate::{diag, dlog, win};
use circle_win::{CircleWin, Which};
use model::Place;
use suggest::Suggestion;
use view::{SlotRef, Target};

const IDM_NEW_CIRCLE: usize = 1;
const IDM_NEW_GROUP: usize = 2;
const IDM_RENAME: usize = 3;
const IDM_DELETE: usize = 4;
const IDM_EXIT: usize = 10;
pub const IDM_SORT: usize = 30;
pub const IDM_SORT_NAME: usize = 31;
pub const IDM_SORT_TYPE: usize = 32;
pub const IDM_SORT_ADDED: usize = 33;
const IDM_DOCK_EXPAND: usize = 60;
const IDM_DOCK_LOCK: usize = 61;
const IDM_CIRCLE_ACTIONS: usize = 62;
const CIRCLE_ACTION_BASE: usize = 0x10000;
const IDM_GRID: usize = 20;
const IDM_GRID_OFF: usize = 21;
const IDM_GRID_2: usize = 22;
const IDM_GRID_3: usize = 23;
const IDM_GRID_4: usize = 24;
const IDM_GRID_6: usize = 25;
const IDM_GRID_8: usize = 26;
const IDM_ALIGN: usize = 27;
const IDM_COLOR: usize = 40;
const IDM_COLOR_FIRST: usize = 41;
const IDM_SETUP: usize = 50;
const IDM_BACKUPS: usize = 51;
const IDM_RESTORE_FIRST: usize = 52;
const IDM_LOOK: usize = 200;
const IDM_LOOK_DEPTH: usize = 201;
const IDM_LOOK_CONTENT: usize = 202;
const IDM_LOOK_ALL: usize = 203;
const IDM_LOOK_FOLDER: usize = 204;
const IDM_ICON_FIRST: usize = 210;
const ICON_IDS: usize = 40;

/// A download or copy can fire several folder events in a row; re-list once they settle.
const DESKTOP_DEBOUNCE_MS: u32 = 250;

struct State {
    dirs: Vec<PathBuf>,
    entries: RefCell<Vec<desktop::Entry>>,
    /// `[0]` is Recent, then one window per `Board::circles` entry, in order.
    windows: RefCell<Vec<CircleWin>>,
    watcher: RefCell<Option<desktop::Watcher>>,
    /// Suggestions dismissed this session: (extension, circle index).
    dismissed: RefCell<Vec<(String, usize)>>,
}

thread_local! {
    static DESKTOP_PENDING: Cell<bool> = const { Cell::new(false) };
    static REFRESH_PENDING: Cell<bool> = const { Cell::new(false) };
    static STATE: Cell<Option<&'static State>> = const { Cell::new(None) };
}

fn state() -> Option<&'static State> {
    STATE.with(|s| s.get())
}

/// Lists the Desktop, starts watching it and shows every circle.
pub fn start() {
    let t = diag::since_start_ms();
    let dirs = desktop::desktop_dirs();
    let entries = desktop::list(&dirs);
    let watcher = desktop::Watcher::new(&dirs);
    let n_entries = entries.len();
    let st: &'static State = Box::leak(Box::new(State {
        dirs,
        entries: RefCell::new(entries),
        windows: RefCell::new(Vec::new()),
        watcher: RefCell::new(Some(watcher)),
        dismissed: RefCell::new(Vec::new()),
    }));
    STATE.with(|s| s.set(Some(st)));
    circle_win::register_class();
    ring::register_class();
    rename::register_class();
    if app().board.try_borrow().is_ok_and(|b| !b.circles.is_empty()) {
        crate::backup::keep();
    }
    rebuild();
    let circles = app().board.try_borrow().map(|b| b.circles.len()).unwrap_or(0);
    dlog!("METRIC circles_started circles={circles} desktop_entries={n_entries} ms={:.1}", diag::since_start_ms() - t);
}

/// Destroys every circle window, the ring and the rename box; stops watching.
pub fn shutdown() {
    let Some(st) = state() else { return };
    launcher::close();
    ring::close_now();
    rename::cancel();
    let old: Vec<CircleWin> = st.windows.try_borrow_mut().map(|mut w| std::mem::take(&mut *w)).unwrap_or_default();
    for w in &old {
        unsafe { DestroyWindow(w.hwnd) };
    }
    if let Ok(mut w) = st.watcher.try_borrow_mut() {
        *w = None;
    }
}

/// Re-creates all circle windows from the board (after a circle was added or removed).
pub fn rebuild() {
    let Some(st) = state() else { return };
    launcher::close();
    ring::close_now();
    rename::cancel(); // circle indices are about to change
    let old: Vec<CircleWin> = st.windows.try_borrow_mut().map(|mut w| std::mem::take(&mut *w)).unwrap_or_default();
    for w in &old {
        unsafe { DestroyWindow(w.hwnd) };
    }
    drop(old);
    let (recent_pos, positions) = match app().board.try_borrow() {
        Ok(b) => (b.recent_pos, b.circles.iter().map(|c| c.pos).collect::<Vec<_>>()),
        Err(_) => return,
    };
    let mut new = Vec::new();
    if let Some(w) = circle_win::create(Which::Recent, recent_pos.unwrap_or_else(default_recent_pos)) {
        new.push(w);
    }
    for (ci, pos) in positions.into_iter().enumerate() {
        if let Some(w) = circle_win::create(Which::User(ci), pos) {
            new.push(w);
        }
    }
    let list: Vec<(HWND, Which)> = new.iter().map(|w| (w.hwnd, w.which)).collect();
    if let Ok(mut w) = st.windows.try_borrow_mut() {
        *w = new;
    }
    for (h, which) in list {
        circle_win::render(h, which);
    }
    crate::dock::refresh();
}

/// Explicit tray recovery: recreate missing windows, clamp positions and reveal the circles.
pub fn show() {
    let Some(st) = state() else { return };
    let missing = match st.windows.try_borrow() {
        Ok(windows) => windows.is_empty() || windows.iter().any(|w| unsafe { IsWindow(w.hwnd) } == 0),
        Err(_) => return,
    };
    if missing {
        rebuild();
    }
    ring::close_now();
    let list: Vec<_> = match st.windows.try_borrow() {
        Ok(windows) => windows.iter().map(|w| (w.hwnd, w.which, w.host.clone())).collect(),
        Err(_) => return,
    };
    for (hwnd, which, host) in list {
        circle_win::render(hwnd, which);
        host.reveal(hwnd);
    }
}

/// Hide desktop circles while leaving the always-on-top recovery dock available.
pub fn hide() {
    let Some(st) = state() else { return };
    ring::close_now();
    let list: Vec<(HWND, Rc<dyn DesktopHost>)> = match st.windows.try_borrow() {
        Ok(windows) => windows.iter().map(|w| (w.hwnd, w.host.clone())).collect(),
        Err(_) => return,
    };
    for (hwnd, host) in list {
        host.hide(hwnd);
    }
}

/// Toggle the circle board from the recovery dock. Visibility is queried live because
/// Explorer may have hidden the circles during Show Desktop without changing our state.
pub fn toggle_visibility() {
    if crate::dock::locked() {
        return;
    }
    if any_visible() {
        hide();
    } else {
        show();
    }
    crate::dock::refresh();
}

thread_local! {
    /// While summoned by the shortcut: the window that was in the foreground then.
    static SUMMONED: std::cell::Cell<Option<isize>> = const { std::cell::Cell::new(None) };
    /// The last other-process window seen in the foreground.
    static LAST_FOREGROUND: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    /// Set while a file opened from DeskTuk is bringing its window up.
    static LAUNCHED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

fn on_top_setting() -> bool {
    crate::app::app().board.try_borrow().map(|b| b.always_on_top).unwrap_or(false)
}

/// Whether circles belong above other windows right now.
pub fn on_top() -> bool {
    SUMMONED.get().is_some() || on_top_setting()
}

/// Ctrl+Alt+Space: circles in front until pressed again or another window takes over.
pub fn toggle_front() {
    if on_top_setting() {
        return;
    }
    if SUMMONED.get().is_some() {
        apply_layer();
        return;
    }
    if !any_visible() {
        if crate::dock::locked() {
            return;
        }
        show();
        crate::dock::refresh();
    }
    SUMMONED.set(Some(unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } as isize));
    set_layer(true);
}

/// Opening something from DeskTuk must not send the circles back.
pub fn keep_front_for_launch() {
    LAUNCHED.set(Some(std::time::Instant::now() + std::time::Duration::from_secs(5)));
}

/// Whether focus arriving at `fg` is the user moving to another window. Focus coming
/// back after a drag or menu is not, and neither is the window DeskTuk just opened.
fn is_switch(fg: isize, last: isize, launched: bool, desktop: bool) -> bool {
    desktop || (fg != last && !launched)
}

/// Ends a summon and puts every circle where the setting says.
pub fn apply_layer() {
    SUMMONED.set(None);
    set_layer(on_top_setting());
}

fn set_layer(on_top: bool) {
    let Some(st) = state() else { return };
    let list: Vec<(HWND, Rc<dyn DesktopHost>)> = match st.windows.try_borrow() {
        Ok(w) => w.iter().map(|w| (w.hwnd, w.host.clone())).collect(),
        Err(_) => return,
    };
    for (h, host) in list {
        host.set_always_on_top(h, on_top);
    }
}

pub fn any_visible() -> bool {
    state()
        .and_then(|st| st.windows.try_borrow().ok().map(|windows| windows.iter().any(|w| unsafe { IsWindowVisible(w.hwnd) != 0 })))
        .unwrap_or(false)
}

pub fn drag_active() -> bool {
    circle_win::pressed_window().is_some() || ring::item_drag_pending() || crate::dock_drag::active()
}

pub fn interaction_active() -> bool {
    circle_win::pressed_window().is_some() || ring::is_open() || crate::dock_drag::active()
}

pub fn defer_refresh() {
    REFRESH_PENDING.set(true);
}

pub fn interaction_ended() {
    if !drag_active() {
        if DESKTOP_PENDING.replace(false) {
            refresh_desktop();
        } else if REFRESH_PENDING.replace(false) {
            refresh_all();
        }
        crate::app::schedule_trim();
    }
}

/// Repaints every circle (names, counts) and the open ring.
pub fn refresh_all() {
    if drag_active() {
        defer_refresh();
        return;
    }
    REFRESH_PENDING.set(false);
    let Some(st) = state() else { return };
    let list: Vec<(HWND, Which)> = match st.windows.try_borrow() {
        Ok(w) => w.iter().map(|w| (w.hwnd, w.which)).collect(),
        Err(_) => return,
    };
    for (h, which) in list {
        circle_win::render(h, which);
    }
    ring::refresh();
    crate::dock::refresh();
}

pub fn which_of(hwnd: HWND) -> Option<Which> {
    state()?.windows.try_borrow().ok()?.iter().find(|w| w.hwnd == hwnd).map(|w| w.which)
}

/// Internal drop targets are our visible circular discs, even underneath an open ring.
/// Snapshot handles before Win32 calls: no state borrow spans message-pumping work.
pub fn circle_at(at: POINT, exclude: HWND) -> Option<Which> {
    let windows = state()?.windows.try_borrow().ok()?.iter().map(|w| (w.hwnd, w.which)).collect::<Vec<_>>();
    windows.into_iter().rev().find_map(|(hwnd, which)| {
        if hwnd == exclude || unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) } == 0 {
            return None;
        }
        let rect = crate::win::window_rect(hwnd);
        let radius = (rect.right - rect.left) / 2;
        let dx = i64::from(at.x - rect.left - radius);
        let dy = i64::from(at.y - rect.top - radius);
        (dx * dx + dy * dy <= i64::from(radius) * i64::from(radius)).then_some(which)
    })
}

pub fn host_of(hwnd: HWND) -> Option<Rc<dyn DesktopHost>> {
    state()?.windows.try_borrow().ok()?.iter().find(|w| w.hwnd == hwnd).map(|w| w.host.clone())
}

fn window_of(which: Which) -> Option<HWND> {
    state()?.windows.try_borrow().ok()?.iter().find(|w| w.which == which).map(|w| w.hwnd)
}

/// The foreground window changed: each circle's host applies the "Show desktop" policy.
pub fn foreground_changed(fg: HWND) {
    // Drag capture and the rename popup temporarily activate our own windows.
    // They do not represent switching from the Desktop to another application.
    if crate::shell::window_pid(fg) == unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() } {
        return;
    }
    let desktop = crate::shell::is_desktop_window(fg);
    let launched = !desktop && LAUNCHED.get().is_some_and(|until| std::time::Instant::now() < until);
    let switch = is_switch(fg as isize, LAST_FOREGROUND.replace(fg as isize), launched, desktop);
    if launched {
        LAUNCHED.set(None);
        if SUMMONED.get().is_some() {
            SUMMONED.set(Some(fg as isize));
        }
    }
    if !switch {
        return;
    }
    if let Some(from) = SUMMONED.get() {
        // Menus and the taskbar are passing focus, not a switch to another window.
        if !fg.is_null() && fg as isize != from && !matches!(crate::win::class_name(fg).as_str(), "#32768" | "Shell_TrayWnd") {
            apply_layer();
        }
    }
    let Some(st) = state() else { return };
    let list: Vec<(HWND, Rc<dyn DesktopHost>)> = match st.windows.try_borrow() {
        Ok(w) => w.iter().map(|w| (w.hwnd, w.host.clone())).collect(),
        Err(_) => return,
    };
    for (h, host) in list {
        host.foreground_changed(h, fg);
    }
}

/// Top-right of the primary work area, like the Phase 1 panel.
pub fn default_recent_pos() -> (i32, i32) {
    let mut work = win::rect(0, 0, 1024, 768);
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut windows_sys::Win32::Foundation::RECT).cast(), 0) };
    let dpi = unsafe { GetDpiForSystem() }.max(96);
    let m = geom::metrics(dpi);
    (work.right - m.circle_d - win::scale(40, dpi), work.top + win::scale(40, dpi))
}

/// Desktop entries in no circle, newest first.
pub fn recent_paths() -> Vec<PathBuf> {
    let Some(st) = state() else { return Vec::new() };
    let (Ok(entries), Ok(board)) = (st.entries.try_borrow(), app().board.try_borrow()) else { return Vec::new() };
    desktop::recent(&entries, &board)
}

/// The slots of `target` (and, for Recent, the suggestions they refer to).
pub fn slots_for(target: Target) -> (Vec<SlotRef>, Vec<Suggestion>) {
    let recent = if target == Target::Recent { recent_paths() } else { Vec::new() };
    let Ok(board) = app().board.try_borrow() else { return (Vec::new(), Vec::new()) };
    let suggestions = match (target, state()) {
        (Target::Recent, Some(st)) => {
            let dismissed = st.dismissed.try_borrow().map(|d| d.clone()).unwrap_or_default();
            suggest::suggest(&board, &recent, &dismissed)
        }
        _ => Vec::new(),
    };
    (view::slot_refs(&board, target, &recent, &suggestions), suggestions)
}

/// Kernel handles the message loop waits on (empty when the circles UI is not running).
pub fn wait_handles() -> Vec<HANDLE> {
    state().and_then(|st| st.watcher.try_borrow().ok().and_then(|w| w.as_ref().map(|w| w.handles().to_vec()))).unwrap_or_default()
}

/// Desktop folder handle `i` was signalled: re-arm it and re-list after a short pause.
pub fn on_desktop_signal(i: usize) {
    let Some(st) = state() else { return };
    if let Ok(w) = st.watcher.try_borrow() {
        if let Some(w) = w.as_ref() {
            w.rearm(i);
        }
    }
    unsafe { SetTimer(app().controller.get(), TIMER_DESKTOP, DESKTOP_DEBOUNCE_MS, None) };
}

/// `TIMER_DESKTOP` fired: re-list the Desktop and repaint.
pub fn refresh_desktop() {
    let Some(st) = state() else { return };
    unsafe { KillTimer(app().controller.get(), TIMER_DESKTOP) };
    if drag_active() {
        DESKTOP_PENDING.set(true);
        return;
    }
    let entries = desktop::list(&st.dirs);
    dlog!("desktop changed: {} entries", entries.len());
    if let Ok(mut e) = st.entries.try_borrow_mut() {
        *e = entries;
    }
    refresh_all();
}

/// A shell rename: stored paths follow it.
pub fn on_shell_change(change: &Change) {
    let changed = app().board.try_borrow_mut().map(|mut b| b.follow(change)).unwrap_or(false);
    if changed {
        app().save_config();
        refresh_all();
    }
    ring::on_shell_change(change);
}

/// Moves `paths` to `to` (`None` = back to Recent), saves and repaints.
pub fn assign(paths: &[PathBuf], to: Option<Place>) {
    if paths.is_empty() {
        return;
    }
    {
        let Ok(mut b) = app().board.try_borrow_mut() else { return };
        for p in paths {
            match to {
                Some(place) => {
                    b.assign(p, place);
                }
                None => {
                    b.unassign(p);
                }
            }
        }
    }
    app().save_config();
    refresh_all();
}

/// The command in `text`, if it is one, against what is on the board and in Recent.
fn parse_command(text: &str) -> Option<command::Command> {
    let recent = recent_paths();
    let b = app().board.try_borrow().ok()?;
    let items: Vec<PathBuf> = view::all_refs(&b, &recent)
        .into_iter()
        .filter_map(|r| match r {
            view::SlotRef::Item(p) => Some(p),
            _ => None,
        })
        .collect();
    let names: Vec<String> = b.circles.iter().map(|c| c.name.clone()).collect();
    command::parse(text, &items, &names)
}

/// What Enter would do for `text`, shown under the search results.
pub fn command_preview(text: &str) -> Option<String> {
    let file = |p: &PathBuf| p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned();
    Some(match parse_command(text)? {
        command::Command::Move { item, to } => {
            let circle = app().board.try_borrow().ok()?.circles.get(to)?.name.clone();
            format!("Enter: {} → {circle}", file(&item))
        }
        command::Command::Create { name, item } => {
            let new = crate::i18n::choose("yeni çember", "new circle");
            match item {
                Some(item) => format!("Enter: {new} {name} ← {}", file(&item)),
                None => format!("Enter: {new} {name}"),
            }
        }
    })
}

/// Only references move; files stay where they are.
pub fn run_command(text: &str) {
    match parse_command(text) {
        Some(command::Command::Move { item, to }) => assign(&[item], Some(Place::Circle(to))),
        Some(command::Command::Create { name, item }) => {
            let ci = {
                let d = geom::metrics(unsafe { GetDpiForSystem() }.max(96)).circle_d;
                let Ok(mut b) = app().board.try_borrow_mut() else { return };
                let taken: Vec<(i32, i32)> = b.circles.iter().map(|c| c.pos).chain(b.recent_pos).collect();
                let anchor = taken.last().copied().unwrap_or((400, 200));
                let pos = setup::free_places(anchor, d, d / 4, &taken, 1).first().copied().unwrap_or(anchor);
                let ci = b.add_circle(&name, circle_win::clamp_to_work(pos, d));
                b.circles[ci].color = (ci % crate::theme::CIRCLE_COLORS.len()) as u8;
                if let Some(item) = item {
                    b.assign(&item, Place::Circle(ci));
                }
                ci
            };
            crate::dlog!("command created circle {ci}");
            app().save_config();
            rebuild();
        }
        None => {}
    }
}

pub fn insert_item(path: &std::path::Path, to: Place, before: Option<&std::path::Path>) {
    let changed = app().board.try_borrow_mut().map(|mut b| b.insert_before(path, to, before)).unwrap_or(false);
    if changed {
        app().save_config();
        refresh_all();
    }
}

pub fn sort_target(target: Target, command: usize) {
    let Some(place) = view::drop_place(target, None) else { return };
    let order = match command {
        IDM_SORT_NAME => model::SortOrder::Name,
        IDM_SORT_TYPE => model::SortOrder::Type,
        IDM_SORT_ADDED => model::SortOrder::Added,
        _ => return,
    };
    crate::backup::keep();
    let changed = app().board.try_borrow_mut().map(|mut b| b.sort_items(place, order)).unwrap_or(false);
    if changed {
        app().save_config();
        refresh_all();
    }
}

/// A circle was dragged to `pos` (screen top-left).
pub fn moved(which: Which, pos: (i32, i32)) {
    let divisions = app().board.try_borrow().map(|b| b.grid).unwrap_or(0);
    let hwnd = window_of(which);
    let pos = if let Some(hwnd) = hwnd {
        let d = geom::metrics(unsafe { GetDpiForWindow(hwnd) }.max(96)).circle_d;
        circle_win::snap_to_work(pos, d, divisions)
    } else {
        pos
    };
    {
        let Ok(mut b) = app().board.try_borrow_mut() else { return };
        match which {
            Which::Recent => b.recent_pos = Some(pos),
            Which::User(ci) => {
                if let Some(c) = b.circles.get_mut(ci) {
                    c.pos = pos;
                }
            }
        }
    }
    app().save_config();
    if let Some(hwnd) = hwnd {
        circle_win::render(hwnd, which);
    }
}

pub fn accept_suggestion(s: &Suggestion) {
    dlog!("suggestion accepted: {} .{} file(s) -> circle {}", s.paths.len(), s.ext, s.circle);
    assign(&s.paths, Some(Place::Circle(s.circle)));
}

pub fn dismiss_suggestion(s: &Suggestion) {
    if let Some(st) = state() {
        if let Ok(mut d) = st.dismissed.try_borrow_mut() {
            d.push((s.ext.clone(), s.circle));
        }
    }
    ring::refresh();
}

/// A context menu owned by the hidden controller window (so no circle needs activation).
/// An id of 0 adds a separator. Returns the chosen id or 0.
pub fn popup(entries: &[(usize, &str)], at: POINT) -> usize {
    popup_coloured(entries, at, 0, (0, ""))
}

/// The look submenu for one circle: the two automatic looks, then the icon folder.
unsafe fn append_look_items(menu: windows_sys::Win32::UI::WindowsAndMessaging::HMENU, style: u8, icon: &str, files: &[String]) {
    let check = |on: bool| MF_STRING | if on { MF_CHECKED } else { 0 };
    let add = |flags, id: usize, label: &str| unsafe {
        AppendMenuW(menu, flags, id, win::wide(label).as_ptr());
    };
    let pick = crate::i18n::choose;
    add(check(style == look::DEPTH), IDM_LOOK_DEPTH, pick("Derinlik", "Depth"));
    add(check(style == look::CONTENT), IDM_LOOK_CONTENT, pick("İçerik", "Contents"));
    add(MF_SEPARATOR, 0, "");
    for (index, file) in files.iter().take(ICON_IDS).enumerate() {
        add(check(style == look::ICON && icon == file), IDM_ICON_FIRST + index, &look::icon_label(file));
    }
    add(MF_STRING, IDM_LOOK_FOLDER, pick("Simge klasörünü aç", "Open icon folder"));
    if style != look::ICON {
        add(MF_STRING, IDM_LOOK_ALL, pick("Bu görünümü tüm çemberlere uygula", "Use this look on every circle"));
    }
}

/// `popup` with the colour submenu checking `current_color`.
fn popup_coloured(entries: &[(usize, &str)], at: POINT, current_color: u8, current_look: (u8, &str)) -> usize {
    menu_contents::reset();
    let mut swatches: Vec<HBITMAP> = Vec::new();
    unsafe {
        let m = CreatePopupMenu();
        if m.is_null() {
            return 0;
        }
        for &(id, label) in entries {
            if id == 0 {
                AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
            } else if id == IDM_CIRCLE_ACTIONS {
                let submenu = CreatePopupMenu();
                if !submenu.is_null() {
                    append_circle_items(submenu);
                    if AppendMenuW(m, MF_POPUP, submenu as usize, win::wide(crate::i18n::text(label)).as_ptr()) == 0 {
                        DestroyMenu(submenu);
                    }
                }
            } else if id == IDM_SORT {
                let submenu = CreatePopupMenu();
                if !submenu.is_null() {
                    for (command, caption) in
                        [(IDM_SORT_NAME, "Ada göre"), (IDM_SORT_TYPE, "Türe göre"), (IDM_SORT_ADDED, "Eklenme sırası")]
                    {
                        AppendMenuW(submenu, MF_STRING, command, win::wide(crate::i18n::text(caption)).as_ptr());
                    }
                    if AppendMenuW(m, MF_POPUP, submenu as usize, win::wide(crate::i18n::text(label)).as_ptr()) == 0 {
                        DestroyMenu(submenu);
                    }
                }
            } else if id == IDM_BACKUPS {
                let submenu = CreatePopupMenu();
                if !submenu.is_null() {
                    append_backup_items(submenu);
                    if AppendMenuW(m, MF_POPUP, submenu as usize, win::wide(label).as_ptr()) == 0 {
                        DestroyMenu(submenu);
                    }
                }
            } else if id == IDM_COLOR {
                let submenu = CreatePopupMenu();
                if !submenu.is_null() {
                    for (index, (tr, en, _)) in crate::theme::CIRCLE_COLORS.iter().enumerate() {
                        let flags = MF_STRING | if index == current_color as usize { MF_CHECKED } else { 0 };
                        AppendMenuW(submenu, flags, IDM_COLOR_FIRST + index, win::wide(crate::i18n::choose(tr, en)).as_ptr());
                        let px = win::scale(16, GetDpiForSystem());
                        if let Some(bitmap) = draw::swatch(crate::theme::CIRCLE_COLORS[index].2, px).map(Surface::into_bitmap) {
                            let mut info: MENUITEMINFOW = std::mem::zeroed();
                            info.cbSize = std::mem::size_of::<MENUITEMINFOW>() as u32;
                            info.fMask = MIIM_BITMAP;
                            info.hbmpItem = bitmap;
                            SetMenuItemInfoW(submenu, (IDM_COLOR_FIRST + index) as u32, 0, &info);
                            swatches.push(bitmap);
                        }
                    }
                    if AppendMenuW(m, MF_POPUP, submenu as usize, win::wide(crate::i18n::choose("Renk", "Colour")).as_ptr()) == 0 {
                        DestroyMenu(submenu);
                    }
                }
            } else if id == IDM_LOOK {
                let submenu = CreatePopupMenu();
                if !submenu.is_null() {
                    append_look_items(submenu, current_look.0, current_look.1, &look::icon_files());
                    if AppendMenuW(m, MF_POPUP, submenu as usize, win::wide(crate::i18n::choose("Görünüm", "Look")).as_ptr()) == 0 {
                        DestroyMenu(submenu);
                    }
                }
            } else if id == IDM_GRID {
                let submenu = CreatePopupMenu();
                if !submenu.is_null() {
                    append_grid_items(submenu);
                    if AppendMenuW(m, MF_POPUP, submenu as usize, win::wide(crate::i18n::text(label)).as_ptr()) == 0 {
                        DestroyMenu(submenu);
                    }
                }
            } else {
                let flags = if id == crate::desktop_view::MENU_ID {
                    crate::desktop_view::menu_flags()
                } else if id == crate::settings::HINTS_ID {
                    let enabled = app().board.try_borrow().map(|b| b.hints).unwrap_or(false);
                    MF_STRING | if enabled { MF_CHECKED } else { 0 }
                } else {
                    MF_STRING
                };
                AppendMenuW(m, flags, id, win::wide(crate::i18n::text(label)).as_ptr());
            }
        }
        let command = track_contents(m, at);
        swatches.into_iter().for_each(|bitmap| {
            DeleteObject(bitmap);
        });
        command
    }
}

/// Ids follow the order of `backup::list`; the newest one is the undo.
unsafe fn append_backup_items(menu: HMENU) {
    let saved = crate::backup::list();
    if saved.is_empty() {
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, win::wide(crate::i18n::text("Bo\u{15f}")).as_ptr());
    }
    for (index, s) in saved.iter().enumerate() {
        let circles = s.board.circles.len();
        let items: usize = (0..circles).map(|ci| view::circle_count(&s.board, ci)).sum();
        let detail = if crate::i18n::english() {
            format!("{circles} circle(s), {items} item(s)")
        } else {
            format!("{circles} çember, {items} öğe")
        };
        let undo = if index == 0 { crate::i18n::choose("Geri al: ", "Undo: ") } else { "" };
        AppendMenuW(menu, MF_STRING, IDM_RESTORE_FIRST + index, win::wide(format!("{undo}{} ({detail})", s.when)).as_ptr());
    }
}

unsafe fn append_circle_items(menu: HMENU) {
    let names: Vec<String> = app().board.try_borrow().map(|b| b.circles.iter().map(|c| c.name.clone()).collect()).unwrap_or_default();
    menu_contents::append_target(menu, crate::i18n::text("Recent"), Target::Recent);
    for (ci, name) in names.iter().enumerate() {
        menu_contents::append_target(menu, name, Target::Circle(ci));
    }
}

unsafe fn track_contents(menu: HMENU, at: POINT) -> usize {
    let owner = app().controller.get();
    SetForegroundWindow(owner);
    let command = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, 0, owner, std::ptr::null()) as usize;
    PostMessageW(owner, WM_NULL, 0, 0);
    DestroyMenu(menu);
    if menu_contents::finish(command) {
        0
    } else {
        command
    }
}

unsafe fn append_grid_items(menu: HMENU) {
    let grid = app().board.try_borrow().map(|b| b.grid).unwrap_or(0);
    for (command, size, caption) in [
        (IDM_GRID_OFF, 0, "Kapal\u{131}"),
        (IDM_GRID_2, 2, "2 × 2"),
        (IDM_GRID_3, 3, "3 × 3"),
        (IDM_GRID_4, 4, "4 × 4"),
        (IDM_GRID_6, 6, "6 × 6"),
        (IDM_GRID_8, 8, "8 × 8"),
    ] {
        AppendMenuW(menu, MF_STRING | if grid == size { MF_CHECKED } else { 0 }, command, win::wide(crate::i18n::text(caption)).as_ptr());
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
    AppendMenuW(
        menu,
        MF_STRING | if grid == 0 { MF_GRAYED } else { 0 },
        IDM_ALIGN,
        win::wide(crate::i18n::choose("Şimdi hizala", "Align now")).as_ptr(),
    );
}

/// The toolbar shortcut opens the grid choices directly below its button.
pub fn grid_menu(at: POINT) {
    crate::hint::hide();
    let owner = app().controller.get();
    let command = unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        append_grid_items(menu);
        SetForegroundWindow(owner);
        let command = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, 0, owner, std::ptr::null()) as usize;
        PostMessageW(owner, WM_NULL, 0, 0);
        DestroyMenu(menu);
        command
    };
    circle_command(Which::Recent, command);
}

fn set_look(ci: usize, command: usize) {
    if command == IDM_LOOK_FOLDER {
        if let Some(dir) = look::icon_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = crate::items::open(&dir, std::ptr::null_mut());
        }
        return;
    }
    let files = if command >= IDM_ICON_FIRST { look::icon_files() } else { Vec::new() };
    if let Ok(mut b) = app().board.try_borrow_mut() {
        let Some(style) = b.circles.get(ci).map(|c| c.style) else { return };
        match command {
            IDM_LOOK_ALL => b.circles.iter_mut().for_each(|c| c.style = style),
            IDM_LOOK_DEPTH => b.circles[ci].style = look::DEPTH,
            IDM_LOOK_CONTENT => b.circles[ci].style = look::CONTENT,
            _ => {
                let Some(file) = files.get(command - IDM_ICON_FIRST) else { return };
                b.circles[ci].style = look::ICON;
                b.circles[ci].icon = file.clone();
            }
        }
    }
    app().save_config();
    refresh_all();
}

pub fn circle_menu(which: Which, at: POINT) {
    let mut entries = vec![(IDM_NEW_CIRCLE, "&New circle")];
    if let Which::User(_) = which {
        entries.push((IDM_SORT, "Sırala"));
        entries.push((IDM_COLOR, "Renk"));
        entries.push((IDM_LOOK, "Görünüm"));
        entries.extend([(IDM_NEW_GROUP, "New &group"), (IDM_RENAME, "&Rename..."), (IDM_DELETE, "&Delete circle")]);
    }
    entries.extend(global_entries());
    let color = match which {
        Which::User(ci) => app().board.try_borrow().ok().and_then(|b| b.circles.get(ci).map(|c| c.color)).unwrap_or(0),
        Which::Recent => 0,
    };
    let current = match which {
        Which::User(ci) => app().board.try_borrow().ok().and_then(|b| b.circles.get(ci).map(|c| (c.style, c.icon.clone()))),
        Which::Recent => None,
    }
    .unwrap_or_default();
    circle_command(which, popup_coloured(&entries, at, color, (current.0, &current.1)));
}

fn global_entries() -> Vec<(usize, &'static str)> {
    vec![
        (0, ""),
        (IDM_SETUP, crate::i18n::choose("Masaüstünü çemberlere ayır...", "Sort desktop into circles...")),
        (IDM_BACKUPS, crate::i18n::choose("Düzen yedekleri", "Layout backups")),
        (IDM_GRID, "&Izgara"),
        (crate::settings::MENU_ID, crate::settings::label()),
        (crate::settings::HELP_ID, crate::settings::help_label()),
        (crate::desktop_view::MENU_ID, crate::desktop_view::MENU_LABEL),
        (IDM_EXIT, "E&xit DeskTuk"),
    ]
}

pub fn dock_menu(at: POINT) {
    let (expand, lock) = crate::dock::context_labels();
    let mut entries = vec![
        (IDM_DOCK_EXPAND, expand),
        (IDM_DOCK_LOCK, lock),
        (crate::settings::HINTS_ID, crate::settings::hints_label()),
        (0, ""),
        (IDM_NEW_CIRCLE, "&New circle"),
        (IDM_CIRCLE_ACTIONS, "\u{c7}emberler"),
    ];
    entries.extend(global_entries());
    dock_command(popup(&entries, at));
}

fn dock_command(command: usize) {
    match command {
        IDM_DOCK_EXPAND => crate::dock::context_action(false),
        IDM_DOCK_LOCK => crate::dock::context_action(true),
        crate::settings::HINTS_ID => crate::settings::toggle_hints(),
        command if command >= CIRCLE_ACTION_BASE => {
            let ci = (command - CIRCLE_ACTION_BASE) / 8;
            let action = (command - CIRCLE_ACTION_BASE) % 8;
            let command = match action {
                0 => IDM_NEW_GROUP,
                1 => IDM_RENAME,
                2 => IDM_DELETE,
                3 => IDM_SORT_NAME,
                4 => IDM_SORT_TYPE,
                5 => IDM_SORT_ADDED,
                _ => return,
            };
            circle_command(Which::User(ci), command);
        }
        _ => circle_command(Which::Recent, command),
    }
}

fn circle_command(which: Which, command: usize) {
    match (command, which) {
        (crate::settings::MENU_ID, _) => {
            let mut at = POINT { x: 0, y: 0 };
            unsafe { GetCursorPos(&mut at) };
            crate::settings::show(app().controller.get(), at);
        }
        (crate::settings::HELP_ID, _) => crate::settings::guide(app().controller.get()),
        (command @ IDM_SORT_NAME..=IDM_SORT_ADDED, _) => sort_target(which.target(), command),
        (IDM_NEW_CIRCLE, _) => new_circle(which),
        (IDM_NEW_GROUP, Which::User(ci)) => new_group(ci),
        (IDM_RENAME, Which::User(ci)) => begin_rename(rename::RenameTarget::Circle(ci)),
        (IDM_DELETE, Which::User(ci)) => delete_circle(ci),
        (command @ IDM_GRID_OFF..=IDM_GRID_8, _) => {
            let size = match command {
                IDM_GRID_2 => 2,
                IDM_GRID_3 => 3,
                IDM_GRID_4 => 4,
                IDM_GRID_6 => 6,
                IDM_GRID_8 => 8,
                _ => 0,
            };
            if let Ok(mut b) = app().board.try_borrow_mut() {
                b.grid = size;
            }
            app().save_config();
        }
        (IDM_ALIGN, _) => align::now(),
        (IDM_SETUP, _) => offer_setup(true),
        (command, _) if (IDM_RESTORE_FIRST..IDM_RESTORE_FIRST + crate::backup::KEPT).contains(&command) => {
            restore(command - IDM_RESTORE_FIRST)
        }
        (command, Which::User(ci)) if (IDM_COLOR_FIRST..IDM_COLOR_FIRST + crate::theme::CIRCLE_COLORS.len()).contains(&command) => {
            if let Ok(mut b) = app().board.try_borrow_mut() {
                if let Some(c) = b.circles.get_mut(ci) {
                    c.color = (command - IDM_COLOR_FIRST) as u8;
                }
            }
            app().save_config();
            refresh_all();
        }
        (command, Which::User(ci)) if (IDM_LOOK_DEPTH..IDM_ICON_FIRST + ICON_IDS).contains(&command) => set_look(ci, command),
        (IDM_EXIT, _) => crate::app::quit(),
        (crate::desktop_view::MENU_ID, _) => crate::desktop_view::toggle_from_menu(),
        _ => {}
    }
}

/// Replaces the circles with a kept layout; the present one is kept first, so it can return.
fn restore(index: usize) {
    let Some(saved) = crate::backup::list().into_iter().nth(index) else { return };
    crate::backup::keep();
    {
        let Ok(mut b) = app().board.try_borrow_mut() else { return };
        b.circles = saved.board.circles;
        b.added_order = saved.board.added_order;
    }
    layout_replaced();
}

fn layout_replaced() {
    if let Some(st) = state() {
        if let Ok(mut d) = st.dismissed.try_borrow_mut() {
            d.clear(); // circle indices changed
        }
    }
    app().save_config();
    rebuild();
}

/// Previews starter circles for the unsorted Desktop entries and creates them on "Yes".
/// `asked` is false on first run, where having nothing to sort stays silent.
pub fn offer_setup(asked: bool) {
    thread_local! { static OPEN: Cell<bool> = const { Cell::new(false) }; }
    if state().is_none() || OPEN.get() {
        return;
    }
    let english = crate::i18n::english();
    let proposals = setup::propose(&recent_paths(), english, |p| p.is_dir());
    if proposals.is_empty() && !asked {
        return;
    }
    let (text, flags) = if proposals.is_empty() {
        let none = crate::i18n::choose("Masaüstünde ayrılacak yeni öğe yok.", "There is nothing new on the desktop to sort.");
        (none.to_string(), MB_OK | MB_ICONINFORMATION)
    } else {
        (setup::preview(&proposals, english), MB_YESNO | MB_ICONQUESTION)
    };
    ring::close_now();
    OPEN.set(true);
    let answer = unsafe {
        MessageBoxW(std::ptr::null_mut(), win::wide(&text).as_ptr(), win::wide("DeskTuk").as_ptr(), flags | MB_SETFOREGROUND | MB_TOPMOST)
    };
    OPEN.set(false);
    if answer == IDYES {
        create_starters(&proposals);
    }
}

fn create_starters(proposals: &[setup::Proposal]) {
    crate::backup::keep();
    let anchor_window = window_of(Which::Recent);
    let dpi = anchor_window.map(|h| unsafe { GetDpiForWindow(h) }).unwrap_or(96).max(96);
    let d = geom::metrics(dpi).circle_d;
    let anchor = anchor_window.map(win::window_rect).map(|r| (r.left, r.top)).unwrap_or_else(default_recent_pos);
    {
        let Ok(mut b) = app().board.try_borrow_mut() else { return };
        let taken: Vec<_> = b.circles.iter().map(|c| c.pos).collect();
        let mut places = setup::free_places(anchor, d, win::scale(24, dpi), &taken, proposals.len()).into_iter();
        for p in proposals {
            let ci = match b.find_circle(p.name) {
                Some(ci) => ci,
                None => {
                    let pos = circle_win::clamp_to_work(places.next().unwrap_or(anchor), d);
                    let ci = b.add_circle(p.name, pos);
                    b.circles[ci].color = (ci % crate::theme::CIRCLE_COLORS.len()) as u8;
                    ci
                }
            };
            for path in &p.paths {
                if !b.is_assigned(path) {
                    b.assign(path, Place::Circle(ci));
                }
            }
        }
    }
    layout_replaced();
}

/// Adds "New circle" to the left of `from` and starts renaming it.
fn new_circle(from: Which) {
    let anchor = window_of(from);
    let dpi = anchor.map(|h| unsafe { GetDpiForWindow(h) }).unwrap_or(96).max(96);
    let m = geom::metrics(dpi);
    let r = anchor.map(win::window_rect).unwrap_or_else(|| win::rect(400, 200, 400 + m.circle_d, 200 + m.circle_d));
    let pos = circle_win::clamp_to_work((r.left - m.circle_d - win::scale(24, dpi), r.top), m.circle_d);
    let ci = {
        let Ok(mut b) = app().board.try_borrow_mut() else { return };
        b.add_circle(crate::i18n::text("New circle"), pos)
    };
    app().save_config();
    rebuild();
    begin_rename(rename::RenameTarget::Circle(ci));
}

fn new_group(ci: usize) {
    let gi = {
        let Ok(mut b) = app().board.try_borrow_mut() else { return };
        b.add_group(ci, crate::i18n::text("New group"))
    };
    let Some(gi) = gi else { return };
    app().save_config();
    refresh_all();
    begin_rename(rename::RenameTarget::Group(ci, gi));
}

pub fn begin_rename(target: rename::RenameTarget) {
    let ci = match target {
        rename::RenameTarget::Circle(ci) | rename::RenameTarget::Group(ci, _) => ci,
    };
    let initial = {
        let Ok(b) = app().board.try_borrow() else { return };
        match target {
            rename::RenameTarget::Circle(ci) => b.circles.get(ci).map(|c| c.name.clone()),
            rename::RenameTarget::Group(ci, gi) => b.circles.get(ci).and_then(|c| c.groups.get(gi)).map(|g| g.name.clone()),
        }
    };
    let (Some(initial), Some(h)) = (initial, window_of(Which::User(ci))) else { return };
    rename::begin(target, win::window_rect(h), &initial);
}

pub fn commit_rename(target: rename::RenameTarget, text: &str) {
    {
        let Ok(mut b) = app().board.try_borrow_mut() else { return };
        match target {
            rename::RenameTarget::Circle(ci) => b.rename_circle(ci, text),
            rename::RenameTarget::Group(ci, gi) => b.rename_group(ci, gi, text),
        }
    }
    app().save_config();
    refresh_all();
}

fn delete_circle(ci: usize) {
    let (name, count) = match app().board.try_borrow() {
        Ok(b) => match b.circles.get(ci) {
            Some(c) => (c.name.clone(), view::circle_count(&b, ci)),
            None => return,
        },
        Err(_) => return,
    };
    let text = if crate::i18n::english() {
        format!("Delete the circle \"{name}\"?\n\nIts {count} item(s) go back to Recent. No files are changed or deleted.")
    } else {
        format!("\"{name}\" çemberi silinsin mi?\n\n{count} öğe Son öğeler bölümüne döner. Dosyalar değiştirilmez veya silinmez.")
    };
    let ok = unsafe {
        MessageBoxW(std::ptr::null_mut(), win::wide(&text).as_ptr(), win::wide("DeskTuk").as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES
    };
    if !ok {
        return;
    }
    crate::backup::keep();
    if let Ok(mut b) = app().board.try_borrow_mut() {
        b.remove_circle(ci);
    }
    if let Some(st) = state() {
        if let Ok(mut d) = st.dismissed.try_borrow_mut() {
            d.clear(); // circle indices shifted
        }
    }
    app().save_config();
    rebuild();
}

pub fn delete_group(ci: usize, gi: usize) {
    crate::backup::keep();
    if let Ok(mut b) = app().board.try_borrow_mut() {
        b.remove_group(ci, gi);
    }
    app().save_config();
    refresh_all();
}

#[cfg(test)]
mod tests {
    use super::is_switch;

    #[test]
    fn only_the_users_own_window_change_sends_circles_back() {
        assert!(is_switch(2, 1, false, false));
        assert!(!is_switch(1, 1, false, false), "focus returning after a drag");
        assert!(!is_switch(2, 1, true, false), "the window DeskTuk just opened");
        assert!(is_switch(1, 1, false, true), "desktop focus is always honoured");
    }
}
