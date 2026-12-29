//! The last few circle layouts, kept as small text files next to the configuration.
//! Only references are stored; no user file is read or changed.

use std::path::{Path, PathBuf};

use windows_sys::Win32::System::SystemInformation::GetLocalTime;

use crate::app::app;
use crate::circles::model::Board;
use crate::{config, dlog};

/// Number of layouts kept; `layout-1.cfg` is the newest.
pub const KEPT: usize = 5;

pub struct Saved {
    /// Local time the layout was kept, `YYYY-MM-DD HH:MM`.
    pub when: String,
    pub board: Board,
}

fn dir() -> Option<PathBuf> {
    Some(config::config_path()?.parent()?.join("backups"))
}

fn file(dir: &Path, n: usize) -> PathBuf {
    dir.join(format!("layout-{n}.cfg"))
}

fn read(path: &Path) -> Option<Saved> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut saved = Saved { when: String::new(), board: Board::default() };
    for line in text.lines() {
        if let Some(when) = line.strip_prefix("# saved=") {
            saved.when = when.trim().to_string();
        } else if let Some((k, v)) = line.split_once('=') {
            saved.board.parse_line(k.trim(), v.trim());
        }
    }
    Some(saved)
}

/// Keeps `board` as the newest layout, unless the newest one already has the same circles.
fn keep_in(dir: &Path, board: &Board, when: &str) -> std::io::Result<()> {
    if read(&file(dir, 1)).is_some_and(|newest| newest.board.circles == board.circles) {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join("layout.tmp");
    std::fs::write(&tmp, format!("# saved={when}\n{}", board.render()))?;
    for n in (1..KEPT).rev() {
        if file(dir, n).exists() {
            std::fs::rename(file(dir, n), file(dir, n + 1))?;
        }
    }
    std::fs::rename(tmp, file(dir, 1))
}

fn list_in(dir: &Path) -> Vec<Saved> {
    (1..=KEPT).filter_map(|n| read(&file(dir, n))).collect()
}

/// Call before anything that reshapes the circles. Does nothing for `--no-save` runs.
pub fn keep() {
    if app().args.no_save {
        return;
    }
    let Ok(board) = app().board.try_borrow().map(|b| b.clone()) else { return };
    let Some(dir) = dir() else { return };
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    let when = format!("{:04}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute);
    if let Err(e) = keep_in(&dir, &board, &when) {
        dlog!("layout backup failed: {e}");
    }
}

/// Kept layouts that differ from the current circles, newest first.
pub fn list() -> Vec<Saved> {
    let Some(dir) = dir() else { return Vec::new() };
    let Ok(board) = app().board.try_borrow() else { return Vec::new() };
    list_in(&dir).into_iter().filter(|s| s.board.circles != board.circles).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_few_distinct_layouts() {
        let dir = std::env::temp_dir().join(format!("desktuk-backup-{}", std::process::id()));
        let mut board = Board::default();
        for n in 0..KEPT + 2 {
            board.add_circle(&format!("C{n}"), (n as i32, 0));
            keep_in(&dir, &board, &format!("time {n}")).unwrap();
            keep_in(&dir, &board, "again").unwrap();
        }
        let saved = list_in(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(saved.len(), KEPT);
        assert_eq!(saved[0].when, "time 6");
        assert_eq!(saved[0].board.circles, board.circles);
        assert_eq!(saved[KEPT - 1].board.circles.len(), 3);
    }
}
