//! Commands typed (or dictated with Win+H) into file search: move an item to a circle,
//! or open a new circle. Pure text matching; nothing is read from disk.

use std::path::PathBuf;

#[derive(Debug, PartialEq)]
pub enum Command {
    Move { item: PathBuf, to: usize },
    Create { name: String, item: Option<PathBuf> },
}

/// A word as typed, and its matching form (lower case, Turkish letters folded to ASCII).
struct Word {
    raw: String,
    key: String,
}

fn fold(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .map(|c| match c {
            'İ' | 'I' | 'ı' => 'i',
            'ç' | 'Ç' => 'c',
            'ğ' | 'Ğ' => 'g',
            'ö' | 'Ö' => 'o',
            'ş' | 'Ş' => 's',
            'ü' | 'Ü' => 'u',
            other => other.to_lowercase().next().unwrap_or(other),
        })
        .collect()
}

/// Splits into words; a suffix after an apostrophe ("codespace'i") is dropped.
fn words(text: &str) -> Vec<Word> {
    text.split_whitespace()
        .map(|w| {
            let raw = w.split(['\'', '’']).next().unwrap_or(w).trim_matches(['.', ',', '!', '?', ':']).to_owned();
            Word { key: fold(&raw), raw }
        })
        .filter(|w| !w.key.is_empty())
        .collect()
}

fn joined(words: &[Word]) -> String {
    words.iter().map(|w| w.key.as_str()).collect()
}

/// Whether `spoken` is `name`, possibly with a Turkish case ending ("müziğe", "kitaba").
fn names(spoken: &str, name: &str) -> bool {
    const ENDINGS: [&str; 9] = ["", "i", "u", "e", "a", "yi", "yu", "ye", "ya"];
    let Some(last) = name.chars().last() else { return false };
    let soft = match last {
        'k' => Some('g'),
        'p' => Some('b'),
        't' => Some('d'),
        _ => None,
    };
    let softened = soft.map(|s| format!("{}{s}", &name[..name.len() - 1]));
    spoken.strip_prefix(name).is_some_and(|rest| ENDINGS.contains(&rest))
        || softened.is_some_and(|s| spoken.strip_prefix(&s).is_some_and(|rest| !rest.is_empty() && ENDINGS.contains(&rest)))
}

fn circle(spoken: &[Word], circles: &[String]) -> Option<usize> {
    let spoken = match spoken.split_last() {
        Some((last, rest)) if ["cemberine", "cembere", "klasorune", "klasore", "circle"].contains(&last.key.as_str()) => rest,
        _ => spoken,
    };
    let spoken = joined(spoken);
    circles.iter().position(|name| names(&spoken, &fold(name)))
}

/// The one item called `spoken`: by full file name, else without extension or "Shortcut".
fn item(spoken: &[Word], items: &[PathBuf]) -> Option<PathBuf> {
    let spoken = joined(spoken);
    let file = |p: &PathBuf| p.file_name().map(|n| fold(&n.to_string_lossy()));
    let stem = |p: &PathBuf| p.file_stem().map(|n| fold(&n.to_string_lossy()));
    let plain = |p: &PathBuf| {
        let s = stem(p)?;
        Some(s.strip_suffix("shortcut").or_else(|| s.strip_suffix("kisayol")).unwrap_or(&s).to_owned())
    };
    for key in [&file as &dyn Fn(&PathBuf) -> Option<String>, &stem, &plain] {
        let mut found = items.iter().filter(|p| key(p).is_some_and(|k| names(&spoken, &k)));
        if let Some(first) = found.next() {
            // Two different files by this name: do not guess.
            return found.all(|other| other == first).then(|| first.clone());
        }
    }
    None
}

fn raw(words: &[Word]) -> String {
    words.iter().map(|w| w.raw.as_str()).collect::<Vec<_>>().join(" ")
}

/// `None` means the text is an ordinary search.
pub fn parse(text: &str, items: &[PathBuf], circles: &[String]) -> Option<Command> {
    if let Some((left, right)) = text.split_once('>') {
        return Some(Command::Move { item: item(&words(left), items)?, to: circle(&words(right), circles)? });
    }
    let all = words(text);
    let key = |i: usize| all.get(i).map_or("", |w| w.key.as_str());
    let new_circle = |name: &[Word], subject: Option<&[Word]>| {
        if name.is_empty() {
            return None;
        }
        let item = match subject {
            Some(words) if !words.is_empty() => Some(item(words, items)?),
            _ => None,
        };
        Some(Command::Create { name: raw(name), item })
    };

    // "yeni [çember] Kodlama[: codespace]", "new circle Coding".
    if matches!(key(0), "yeni" | "new") && matches!(key(1), "cember" | "circle") {
        let after = text.splitn(3, char::is_whitespace).nth(2).unwrap_or("");
        let (name, subject) = after.split_once(':').map_or((after, ""), |(a, b)| (a, b));
        return new_circle(&words(name), Some(&words(subject)));
    }
    // "codespace kodlama diye yeni bir çember aç": the item comes first, then the name.
    if let Some(at) = all.iter().position(|w| w.key == "diye") {
        let ends = matches!(key(all.len() - 1), "ac" | "olustur" | "yap");
        if ends && all[at..].iter().any(|w| matches!(w.key.as_str(), "cember" | "klasor")) {
            return (1..=at)
                .filter_map(|split| new_circle(&all[split..at], (split < at).then(|| &all[..split])))
                .find(|c| matches!(c, Command::Create { item: Some(_), .. }))
                .or_else(|| new_circle(&all[..at], None));
        }
        return None;
    }
    // "move codespace to music", "codespace'i müziğe al".
    let (body, split_word) = if key(0) == "move" {
        (&all[1..], "to")
    } else if matches!(key(all.len().saturating_sub(1)), "al" | "tasi" | "ekle" | "koy" | "at") {
        (&all[..all.len() - 1], "")
    } else {
        return None;
    };
    (1..body.len()).find_map(|split| {
        let target = &body[split..];
        let target = match target.split_first() {
            Some((first, rest)) if !split_word.is_empty() && first.key == split_word => rest,
            _ if !split_word.is_empty() => return None,
            _ => target,
        };
        Some(Command::Move { item: item(&body[..split], items)?, to: circle(target, circles)? })
    })
}

#[cfg(test)]
mod tests {
    use super::{parse, Command};
    use std::path::PathBuf;

    fn items() -> Vec<PathBuf> {
        [r"D:\CodeSpace", r"C:\Desktop\TrackMesh - Shortcut.lnk", r"C:\Desktop\notes.txt", r"C:\Other\notes.md"].map(PathBuf::from).into()
    }

    fn circles() -> Vec<String> {
        ["MUZIK", "Kitap", "Code"].map(String::from).into()
    }

    fn run(text: &str) -> Option<Command> {
        parse(text, &items(), &circles())
    }

    fn moved(item: usize, to: usize) -> Option<Command> {
        Some(Command::Move { item: items()[item].clone(), to })
    }

    #[test]
    fn moves_by_arrow_or_sentence() {
        assert_eq!(run("codespace > müzik"), moved(0, 0));
        assert_eq!(run("Code Space'i müziğe al."), moved(0, 0));
        assert_eq!(run("trackmesh kitaba taşı"), moved(1, 1));
        assert_eq!(run("codespace code çemberine ekle"), moved(0, 2));
        assert_eq!(run("move codespace to music"), None, "no circle called music");
        assert_eq!(run("move code space to muzik"), moved(0, 0));
        assert_eq!(run("notes.txt > code"), moved(2, 2));
    }

    #[test]
    fn opens_new_circles() {
        let create = |name: &str, item: Option<usize>| Some(Command::Create { name: name.into(), item: item.map(|i| items()[i].clone()) });
        assert_eq!(run("yeni çember Kodlama: codespace"), create("Kodlama", Some(0)));
        assert_eq!(run("new circle Coding"), create("Coding", None));
        assert_eq!(run("code space'i Kodlama diye yeni bir çember aç"), create("Kodlama", Some(0)));
        assert_eq!(run("Kodlama diye yeni bir çember aç"), create("Kodlama", None));
    }

    #[test]
    fn ordinary_searches_are_not_commands() {
        for text in ["codespace", "notes al", "yeni rapor", "notes > müzik", "mix al", ""] {
            assert_eq!(run(text), None, "{text}");
        }
    }
}
