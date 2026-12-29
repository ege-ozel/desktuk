//! The three closed-circle looks and the user's icon folder. Nothing is kept loaded:
//! icons are read when a circle is painted and destroyed right after.

use std::path::PathBuf;

use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, LoadImageW, HICON, IMAGE_ICON, LR_LOADFROMFILE};

use super::model::Board;
use crate::items::Item;

pub const DEPTH: u8 = 0;
pub const CONTENT: u8 = 1;
pub const ICON: u8 = 2;

/// `%APPDATA%\DeskTuk\icons`: every `.ico` in it can be a circle's picture.
pub fn icon_dir() -> Option<PathBuf> {
    crate::config::config_path().and_then(|p| p.parent().map(|d| d.join("icons")))
}

/// File names in the icon folder, sorted; bounded so the menu stays usable.
pub fn icon_files() -> Vec<String> {
    let Some(entries) = icon_dir().and_then(|d| std::fs::read_dir(d).ok()) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.to_ascii_lowercase().ends_with(".ico") && !n.contains('|'))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.truncate(40);
    names
}

/// "Music-Projects.ico" reads as "Music Projects".
pub fn icon_label(file: &str) -> String {
    file.rsplit_once('.').map_or(file, |(stem, _)| stem).replace(['-', '_'], " ")
}

/// Icons for one paint, released on drop.
pub enum Art {
    None,
    Items(Vec<Item>, Vec<HICON>),
    File(HICON),
}

impl Drop for Art {
    fn drop(&mut self) {
        match self {
            Art::None => {}
            Art::Items(items, _) => items.iter_mut().for_each(Item::release_icon),
            Art::File(icon) => {
                unsafe { DestroyIcon(*icon) };
            }
        }
    }
}

/// Loads what circle `ci` shows at diameter `d`. `None` falls back to name and count:
/// an empty circle, or a picture that was moved or deleted.
pub fn art(board: &Board, ci: usize, d: i32) -> Art {
    let Some(c) = board.circles.get(ci) else { return Art::None };
    match c.style {
        CONTENT => {
            let px = d * CONTENT_PERCENT / 100;
            let mut items: Vec<Item> =
                c.items.iter().chain(c.groups.iter().flat_map(|g| &g.items)).take(4).map(|p| Item::load(p.clone())).collect();
            let icons: Vec<HICON> = items.iter_mut().map(|i| i.icon(px)).filter(|h| !h.is_null()).collect();
            if icons.is_empty() {
                Art::None
            } else {
                Art::Items(items, icons)
            }
        }
        ICON if !c.icon.is_empty() && !c.icon.contains(['\\', '/']) => {
            let Some(path) = icon_dir().map(|dir| dir.join(&c.icon)) else { return Art::None };
            let px = d * ICON_PERCENT / 100;
            let path = crate::win::wide_path(&path);
            let icon = unsafe { LoadImageW(std::ptr::null_mut(), path.as_ptr(), IMAGE_ICON, px, px, LR_LOADFROMFILE) };
            if icon.is_null() {
                Art::None
            } else {
                Art::File(icon.cast())
            }
        }
        _ => Art::None,
    }
}

pub const CONTENT_PERCENT: i32 = 22;
pub const ICON_PERCENT: i32 = 46;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_labels_drop_extension_and_separators() {
        assert_eq!(icon_label("Music-Projects.ico"), "Music Projects");
        assert_eq!(icon_label("plain"), "plain");
    }
}
