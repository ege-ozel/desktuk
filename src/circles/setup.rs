//! Starter circles: group the unsorted Desktop entries by kind. Pure; the preview is
//! shown and applied by `circles`. Items are references, nothing is moved.

use std::path::{Path, PathBuf};

const KINDS: [(&str, &str, &[&str]); 3] = [
    ("Uygulamalar", "Apps", &["lnk", "url", "exe", "appref-ms"]),
    ("Belgeler", "Documents", &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "md", "csv"]),
    ("Görseller", "Images", &["png", "jpg", "jpeg", "gif", "bmp", "webp", "svg", "heic", "tif", "tiff", "psd"]),
];
const FOLDERS: (&str, &str) = ("Klasörler", "Folders");
/// Names shown per circle in the preview.
const SAMPLE: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub name: &'static str,
    pub paths: Vec<PathBuf>,
}

/// One proposal per kind that has at least one entry; other files stay in Recent.
pub fn propose(paths: &[PathBuf], english: bool, is_dir: impl Fn(&Path) -> bool) -> Vec<Proposal> {
    let mut found: [Vec<PathBuf>; 4] = Default::default();
    for path in paths {
        let slot = if is_dir(path) {
            Some(KINDS.len())
        } else {
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            KINDS.iter().position(|(_, _, list)| list.contains(&ext.as_str()))
        };
        if let Some(slot) = slot {
            found[slot].push(path.clone());
        }
    }
    let names = KINDS.iter().map(|&(tr, en, _)| (tr, en)).chain([FOLDERS]);
    names
        .zip(found)
        .filter(|(_, paths)| !paths.is_empty())
        .map(|((tr, en), paths)| Proposal { name: if english { en } else { tr }, paths })
        .collect()
}

/// The question the user answers before anything is created.
pub fn preview(proposals: &[Proposal], english: bool) -> String {
    let mut text = String::from(if english {
        "DeskTuk can sort your desktop into these circles:\n\n"
    } else {
        "DeskTuk masaüstünü şu çemberlere ayırabilir:\n\n"
    });
    for p in proposals {
        let names: Vec<String> =
            p.paths.iter().take(SAMPLE).map(|p| p.file_stem().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()).collect();
        let rest = p.paths.len().saturating_sub(SAMPLE);
        let rest = if rest > 0 { format!(" +{rest}") } else { String::new() };
        text += &format!("{} ({}): {}{rest}\n", p.name, p.paths.len(), names.join(", "));
    }
    text += if english {
        "\nYour files stay where they are. Create these circles?\n\nTip: Ctrl+Alt+D searches all files from anywhere."
    } else {
        "\nDosyaların yerinde kalır. Bu çemberler oluşturulsun mu?\n\nİpucu: Ctrl+Alt+D her yerden tüm dosyalarda arar."
    };
    text
}

/// `count` positions in a column left of `anchor`, skipping places a circle already covers.
pub fn free_places(anchor: (i32, i32), d: i32, gap: i32, taken: &[(i32, i32)], count: usize) -> Vec<(i32, i32)> {
    const ROWS: i32 = 4;
    (1..)
        .flat_map(|col| (0..ROWS).map(move |row| (anchor.0 - col * (d + gap), anchor.1 + row * (d + gap))))
        .filter(|p| !taken.iter().any(|t| (t.0 - p.0).abs() < d && (t.1 - p.1).abs() < d))
        .take(count)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposes_only_kinds_that_exist_and_leaves_the_rest() {
        let paths: Vec<PathBuf> = ["Chrome.lnk", "a.PDF", "b.docx", "photo.JPG", "work", "data.bin"].map(PathBuf::from).into();
        let got = propose(&paths, false, |p| p == Path::new("work"));
        let summary: Vec<_> = got.iter().map(|p| (p.name, p.paths.len())).collect();
        assert_eq!(summary, [("Uygulamalar", 1), ("Belgeler", 2), ("Görseller", 1), ("Klasörler", 1)]);
        assert!(propose(&[PathBuf::from("data.bin")], true, |_| false).is_empty());
    }

    #[test]
    fn preview_names_a_few_items_and_counts_the_rest() {
        let proposals = [Proposal { name: "Apps", paths: ["a.lnk", "b.lnk", "c.lnk", "d.lnk"].map(PathBuf::from).into() }];
        assert!(preview(&proposals, true).contains("Apps (4): a, b, c +1\n"));
    }

    #[test]
    fn new_circles_avoid_occupied_places() {
        let places = free_places((500, 0), 50, 10, &[(440, 0)], 4);
        assert_eq!(places, [(440, 60), (440, 120), (440, 180), (380, 0)]);
    }
}
