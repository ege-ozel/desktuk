//! Local filename index. All directory and metadata work happens on workers.
use crate::{app::app, items, win};
use std::collections::{HashMap, HashSet, VecDeque};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

#[cfg(test)]
mod benchmark;
mod changes;

pub const READY: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 8;
pub const HOTKEY_ID: usize = 18;
// F first: dictation tools often hold Ctrl+Alt+Space.
pub const KEYS: [u32; 4] = [0x46, 0x4A, 0x4B, 0x20];

fn roots(extra: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut roots: Vec<_> =
        [&FOLDERID_Desktop, &FOLDERID_Documents, &FOLDERID_Downloads, &FOLDERID_Pictures, &FOLDERID_Music, &FOLDERID_Videos]
            .into_iter()
            .filter_map(items::known_folder)
            .chain(extra)
            .collect();
    roots.sort_by_key(|p| p.components().count());
    let mut unique = Vec::new();
    for path in roots {
        if path.is_absolute() && !unique.iter().any(|p: &PathBuf| path.starts_with(p)) {
            unique.push(path);
        }
    }
    unique
}

pub(crate) fn fold(value: &str) -> String {
    value
        .chars()
        .flat_map(|c| {
            match c {
                'İ' | 'ı' => 'i',
                'Ş' | 'ş' => 's',
                'Ğ' | 'ğ' => 'g',
                'Ç' | 'ç' => 'c',
                'Ö' | 'ö' => 'o',
                'Ü' | 'ü' => 'u',
                '/' => '\\',
                _ => c,
            }
            .to_lowercase()
        })
        .filter(|&c| c != '\u{307}')
        .collect()
}

/// A watched folder that is there and is neither hidden nor reached through a link.
fn usable(root: &Path) -> bool {
    let linked = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0);
    std::fs::symlink_metadata(root).is_ok_and(|m| m.is_dir() && allowed(root, m.file_attributes())) && !root.ancestors().any(linked)
}

fn allowed(path: &Path, attrs: u32) -> bool {
    if attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return false;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    !["node_modules", ".git", ".cache", "cache", "caches", "__pycache__", "thumbs.db", "desktop.ini"]
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n))
}

struct Entry {
    path: PathBuf,
    name: String,
    parent: usize,
    letters: u64,
    stem_len: usize,
    opened: u64,
    directory: bool,
}

#[derive(Default)]
struct Index {
    entries: Vec<Entry>,
    parents: HashMap<PathBuf, usize>,
    paths: Vec<String>,
    recent: VecDeque<PathBuf>,
    clock: u64,
}

// A cheap rejection filter for names missing any query character.
fn letters(text: &str) -> u64 {
    text.bytes().fold(0, |mask, b| mask | (1 << (b & 63)))
}

impl Index {
    fn add(&mut self, path: PathBuf, attrs: u32) {
        let name = fold(&path.file_name().unwrap_or_default().to_string_lossy());
        let dir = path.parent().unwrap_or_else(|| Path::new(""));
        let parent = match self.parents.get(dir) {
            Some(&id) => id,
            None => {
                let id = self.paths.len();
                self.paths.push(fold(&dir.to_string_lossy()));
                self.parents.insert(dir.to_owned(), id);
                id
            }
        };
        let letters = letters(&name);
        let stem_len = name.rsplit_once('.').map_or(name.len(), |(s, _)| s.len());
        let opened = self.recent.iter().position(|p| p == &path).map_or(0, |n| self.clock - n as u64);
        self.entries.push(Entry { path, name, parent, letters, stem_len, opened, directory: attrs & FILE_ATTRIBUTE_DIRECTORY != 0 });
    }

    fn scan(&mut self, root: &Path, stop: &changes::Stop) {
        let mut stack = vec![root.to_owned()];
        while let Some(dir) = stack.pop() {
            if stop.cancelled() {
                return;
            }
            let Ok(iter) = std::fs::read_dir(dir) else { continue };
            for entry in iter.flatten() {
                if self.entries.len().is_multiple_of(1024) && stop.cancelled() {
                    return;
                }
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_symlink() {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                let path = entry.path();
                let attrs = meta.file_attributes();
                if allowed(&path, attrs) {
                    if meta.is_dir() {
                        stack.push(path.clone());
                    }
                    self.add(path, attrs);
                }
            }
        }
    }

    fn update(&mut self, root: &Path, changed: &[PathBuf], stop: &changes::Stop) {
        if changed.is_empty() {
            self.entries.retain(|e| !e.path.starts_with(root));
            if usable(root) {
                self.scan(root, stop);
            }
            return;
        }
        // A directory move can also report descendants. Reconcile each subtree once.
        let mut changed = changed.to_vec();
        changed.sort_unstable();
        let mut last: Option<PathBuf> = None;
        for path in &changed {
            if last.as_ref().is_some_and(|p| path.starts_with(p)) {
                continue;
            }
            last = Some(path.clone());
            self.entries.retain(|e| !e.path.starts_with(path));
            let Ok(meta) = std::fs::symlink_metadata(path) else { continue };
            let attrs = meta.file_attributes();
            if !allowed(path, attrs) {
                continue;
            }
            if path
                .ancestors()
                .skip(1)
                .take_while(|p| *p != root)
                .any(|p| std::fs::symlink_metadata(p).map_or(true, |m| !allowed(p, m.file_attributes())))
            {
                continue;
            }
            self.add(path.clone(), attrs);
            if meta.is_dir() {
                self.scan(path, stop);
            }
        }
    }

    fn opened(&mut self, path: PathBuf) {
        self.recent.retain(|p| p != &path);
        self.recent.push_front(path);
        self.recent.truncate(32);
        self.clock = self.clock.saturating_add(1);
        for entry in &mut self.entries {
            if self.recent.front() == Some(&entry.path) {
                entry.opened = self.clock;
            } else if self.clock.saturating_sub(entry.opened) >= 32 {
                entry.opened = 0;
            }
        }
    }

    fn search(&self, input: &str, folder: Option<&Path>) -> Vec<(PathBuf, bool)> {
        const LIMIT: usize = 100;
        let q = fold(input.trim());
        let mut buckets: [Vec<&Entry>; 6] = Default::default();
        let mask = letters(&q);
        let folder_id = folder.and_then(|p| self.parents.get(p).copied());
        if folder.is_some() && folder_id.is_none() {
            return Vec::new();
        }
        let path_hits: Vec<_> = self.paths.iter().map(|p| folder.is_none() && p.contains(&q)).collect();
        let cross = q.contains('\\');
        let any_path = path_hits.iter().any(|v| *v);

        let mut recent = Vec::new();
        let mut count = 0;
        for entry in &self.entries {
            if folder_id.is_some_and(|id| entry.parent != id) {
                continue;
            }
            let possible = entry.letters & mask == mask;
            let rank = if !possible && !cross {
                if !any_path || !path_hits[entry.parent] {
                    continue;
                }
                4
            } else if entry.name == q {
                0
            } else if entry.name.starts_with(&q) {
                1
            } else if let Some(offset) = entry.name.find(&q) {
                if entry.name[..offset].ends_with(|c: char| !c.is_alphanumeric())
                    || entry.name[offset..]
                        .match_indices(&q)
                        .skip(1)
                        .any(|(i, _)| entry.name[..offset + i].ends_with(|c: char| !c.is_alphanumeric()))
                {
                    2
                } else {
                    3
                }
            } else if path_hits[entry.parent] || (cross && fold(&entry.path.to_string_lossy()).contains(&q)) {
                4
            } else {
                continue;
            };
            if entry.opened != 0 {
                recent.push(entry);
            } else if buckets[rank].len() < LIMIT {
                buckets[rank].push(entry);
                count += 1;
            }
        }
        if count + recent.len() < LIMIT && q.len() >= 4 && !q.contains('\\') {
            for entry in &self.entries {
                if folder_id.is_some_and(|id| entry.parent != id) {
                    continue;
                }
                if entry.stem_len.abs_diff(q.len()) > 1
                    || path_hits[entry.parent]
                    || (entry.letters & mask == mask && entry.name.contains(&q))
                {
                    continue;
                }
                let stem = &entry.name[..entry.stem_len];
                if typo(stem.as_bytes(), q.as_bytes()) {
                    buckets[5].push(entry);
                    if buckets[5].len() == LIMIT {
                        break;
                    }
                }
            }
        }
        recent.sort_by_key(|e| std::cmp::Reverse(e.opened));
        recent.into_iter().chain(buckets.into_iter().flatten()).take(LIMIT).map(|e| (e.path.clone(), e.directory)).collect()
    }
}

// One insertion, deletion, substitution or adjacent swap on folded ASCII names.
fn typo(a: &[u8], b: &[u8]) -> bool {
    let i = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    match (a.get(i..), b.get(i..)) {
        (Some([x, y, tail @ ..]), Some([u, v, rest @ ..])) if x == v && y == u && tail == rest => true,
        (Some([_, tail @ ..]), Some(rest)) if a.len() > b.len() => tail == rest,
        (Some(rest), Some([_, tail @ ..])) if a.len() < b.len() => tail == rest,
        (Some([_, tail @ ..]), Some([_, rest @ ..])) => tail == rest,
        _ => false,
    }
}

enum Request {
    Search,
    Opened(PathBuf),
    Changed(PathBuf, Vec<PathBuf>),
    Stop,
}

#[derive(Default)]
struct Shared {
    query: Option<(String, Option<PathBuf>)>,
    result: Option<Vec<(PathBuf, bool)>>,
    queued: bool,
    roots: Vec<PathBuf>,
}

struct Service {
    send: mpsc::Sender<Request>,
    shared: Arc<Mutex<Shared>>,
    stop: changes::Stop,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop.cancel();
        let _ = self.send.send(Request::Stop);
    }
}

thread_local! {
    static SERVICE: std::cell::RefCell<Option<Service>> = const { std::cell::RefCell::new(None) };
    static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn run(
    extra: Vec<PathBuf>,
    send: mpsc::Sender<Request>,
    rx: mpsc::Receiver<Request>,
    shared: Arc<Mutex<Shared>>,
    stop: changes::Stop,
    hwnd: usize,
) {
    let mut index = Index::default();
    let mut watched = HashSet::new();
    let paths = roots(extra);
    if let Ok(mut state) = shared.lock() {
        state.roots = paths.clone();
    }
    for root in paths {
        if stop.cancelled() {
            return;
        }
        // A folder on a drive that is not connected yet joins when the watcher finds it.
        if root.exists() && !usable(&root) {
            continue;
        }
        if changes::watch(root.clone(), send.clone(), stop.clone()) {
            watched.insert(root.clone());
        }
        if !usable(&root) {
            continue;
        }
        index.scan(&root, &stop);
    }
    while let Ok(request) = rx.recv() {
        if stop.cancelled() {
            break;
        }
        match request {
            Request::Stop => break,
            Request::Opened(path) => {
                index.opened(path);
                continue;
            }
            Request::Changed(root, paths) => {
                if !watched.contains(&root) {
                    continue;
                }
                index.update(&root, &paths, &stop);
            }
            Request::Search => {}
        }
        let Ok(mut state) = shared.lock() else { break };
        state.queued = false;
        let Some(query) = state.query.clone() else { continue };
        drop(state);
        let results = index.search(&query.0, query.1.as_deref());
        let Ok(mut state) = shared.lock() else { break };
        if state.query.as_ref() == Some(&query) {
            state.result = Some(results);
            drop(state);
            unsafe {
                PostMessageW(hwnd as _, READY, 0, 0);
            }
        }
    }
}

pub fn restart() {
    let extra = app().board.borrow().find_folders.clone();
    let hwnd = app().controller.get() as usize;
    let (send, rx) = mpsc::channel();
    let shared = Arc::new(Mutex::new(Shared::default()));
    let stop = changes::Stop::default();
    let service = Service { send: send.clone(), shared: shared.clone(), stop: stop.clone() };
    let started = std::thread::Builder::new().name("fast-find".into()).spawn(move || run(extra, send, rx, shared, stop, hwnd));
    SERVICE.with(|s| *s.borrow_mut() = started.ok().map(|_| service));
}

pub fn parent(folder: &Path) -> Option<PathBuf> {
    SERVICE.with(|s| {
        let borrow = s.borrow();
        let service = borrow.as_ref()?;
        let state = service.shared.lock().ok()?;
        let parent = folder.parent()?;
        state.roots.iter().any(|p| parent.starts_with(p)).then(|| parent.to_owned())
    })
}

pub fn query(text: String, folder: Option<PathBuf>) {
    SERVICE.with(|s| {
        let borrow = s.borrow();
        let Some(service) = borrow.as_ref() else { return };
        let Ok(mut state) = service.shared.lock() else { return };
        state.query = Some((text, folder));
        state.result = None;
        if !state.queued {
            state.queued = service.send.send(Request::Search).is_ok();
        }
    });
}

pub fn clear() {
    SERVICE.with(|s| {
        if let Some(service) = s.borrow().as_ref() {
            if let Ok(mut state) = service.shared.lock() {
                state.query = None;
                state.result = None;
            }
        }
    });
}

pub fn take() -> Option<Vec<(PathBuf, bool)>> {
    SERVICE.with(|s| s.borrow().as_ref()?.shared.lock().ok()?.result.take())
}

pub fn opened(path: &Path) {
    SERVICE.with(|s| {
        if let Some(service) = s.borrow().as_ref() {
            let _ = service.send.send(Request::Opened(path.to_owned()));
        }
    });
}

pub fn register() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let hwnd = app().controller.get();
    let key = app().board.borrow().find_key;
    if REGISTERED.replace(false) {
        unsafe {
            UnregisterHotKey(hwnd, HOTKEY_ID as i32);
        }
    }
    REGISTERED.set(unsafe { RegisterHotKey(hwnd, HOTKEY_ID as i32, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, key) != 0 });
}

pub fn shortcut() -> String {
    let key = app().board.borrow().find_key;
    let name = if key == 0x20 { crate::i18n::choose("Boşluk", "Space").into() } else { (key as u8 as char).to_string() };
    let suffix = if REGISTERED.get() { "" } else { crate::i18n::choose(" (kullanılamıyor)", " (unavailable)") };
    format!("Ctrl+Alt+{name}{suffix}")
}

pub fn shutdown() {
    SERVICE.with(|s| {
        s.borrow_mut().take();
    });
    if REGISTERED.replace(false) {
        unsafe {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(app().controller.get(), HOTKEY_ID as i32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranking_and_turkish_matching() {
        let mut idx = Index::default();
        for name in ["xizmir", "old İzmir", "İzmir.txt", "ızmır", "ŞĞÇÖÜ"] {
            idx.add(PathBuf::from(name), 0);
        }
        let find = |q: &str| idx.search(q, None).into_iter().map(|p| p.0).collect::<Vec<_>>();
        assert_eq!(find("izmir"), ["ızmır", "İzmir.txt", "old İzmir", "xizmir"].map(PathBuf::from));
        assert_eq!(find("sgcou"), find("şğçöü"));
        assert_eq!(find("izimr")[0], PathBuf::from("İzmir.txt"));
        idx.opened("xizmir".into());
        assert_eq!(idx.search("İZMİR", None)[0].0, PathBuf::from("xizmir"));
    }
    #[test]
    fn later_word_starts_outrank_inside_matches() {
        let mut index = Index::default();
        index.add(PathBuf::from("premix"), 0);
        index.add(PathBuf::from("remix mix"), 0);
        assert_eq!(index.search("mix", None)[0].0, PathBuf::from("remix mix"));
    }

    #[test]
    fn recent_items_do_not_displace_unrelated_results() {
        let mut index = Index::default();
        index.add(PathBuf::from("album"), 0);
        index.add(PathBuf::from("report"), 0);
        index.opened(PathBuf::from("album"));
        assert_eq!(index.search("report", None).len(), 1);
        assert_eq!(index.search("", None)[0].0, PathBuf::from("album"));
    }

    #[test]
    fn paths_and_folder_scope() {
        let mut idx = Index::default();
        idx.add(PathBuf::from(r"C:\Work\Music\song.wav"), 0);
        idx.add(PathBuf::from(r"C:\Work\Music album\song.wav"), 0);
        assert_eq!(idx.search("music/song", None).len(), 1);
        assert_eq!(idx.search("song", Some(Path::new(r"C:\Work\Music"))).len(), 1);
        assert_eq!(idx.search("song", Some(Path::new(r"C:\Other"))).len(), 0);
    }

    #[test]
    fn live_folder_rename_and_deletion() {
        use std::time::Duration;
        let root = std::env::temp_dir().join(format!("find-change-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let old = root.join("old");
        let new = root.join("new");
        std::fs::create_dir(&old).unwrap();
        std::fs::File::create_new(old.join("song.txt")).unwrap();
        let stop = changes::Stop::default();
        let (send, rx) = mpsc::channel();
        assert!(changes::watch(root.clone(), send, stop.clone()));
        let mut index = Index::default();
        index.scan(&root, &stop);
        assert_eq!(index.search("song", None)[0].0, old.join("song.txt"));
        std::fs::rename(&old, &new).unwrap();
        let wait = |index: &mut Index, expected: Option<PathBuf>| {
            let limit = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                let Request::Changed(base, paths) = rx.recv_timeout(limit.saturating_duration_since(std::time::Instant::now())).unwrap()
                else {
                    panic!()
                };
                index.update(&base, &paths, &stop);
                let matches = index.search("song", None);
                if matches.len() == usize::from(expected.is_some()) && matches.first().map(|e| &e.0) == expected.as_ref() {
                    break;
                }
            }
        };
        wait(&mut index, Some(new.join("song.txt")));
        std::fs::remove_file(new.join("song.txt")).unwrap();
        wait(&mut index, None);
        stop.cancel();
        std::fs::remove_dir(new).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn folder_that_goes_away_is_dropped_and_found_again() {
        let root = std::env::temp_dir().join(format!("find-return-{}", std::process::id()));
        let file = root.join("song.txt");
        let stop = changes::Stop::default();
        let (send, rx) = mpsc::channel();
        // Not there yet, like a drive that is plugged in after DeskTuk starts.
        assert!(changes::watch(root.clone(), send, stop.clone()));
        let mut index = Index::default();
        let limit = std::time::Instant::now() + Duration::from_secs(20);
        let until = |index: &mut Index, count: usize| {
            while index.search("song", None).len() != count {
                let left = limit.saturating_duration_since(std::time::Instant::now());
                let Ok(Request::Changed(base, paths)) = rx.recv_timeout(left) else { panic!("still waiting for {count}") };
                index.update(&base, &paths, &stop);
            }
        };
        for _ in 0..2 {
            std::fs::create_dir(&root).unwrap();
            std::fs::File::create_new(&file).unwrap();
            until(&mut index, 1);
            std::fs::remove_file(&file).unwrap();
            std::fs::remove_dir(&root).unwrap();
            until(&mut index, 0);
        }
        stop.cancel();
    }

    #[test]
    fn skips_junk_and_reparse_points() {
        assert!(!allowed(Path::new("Node_Modules"), 0));
        assert!(!allowed(Path::new("loop"), FILE_ATTRIBUTE_REPARSE_POINT));
        assert!(!allowed(Path::new("hidden"), FILE_ATTRIBUTE_HIDDEN));
    }
}
