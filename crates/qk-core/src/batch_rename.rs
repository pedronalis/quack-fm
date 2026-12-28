//! Renaming many items at once: the new names, checked before anything moves.
//!
//! Pure: the caller passes the names and the rest of the folder, and gets the
//! new names in the same order or why they cannot be used. Names stay bytes
//! (`OsString`), so one that is not UTF-8 keeps what it has.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenameMode {
    /// Every `find` in the name becomes `with`.
    Replace { find: String, with: String },
    /// `base` and a counter from `start` ("01" counts with two digits), then
    /// the item's own extension.
    Number { base: String, start: String },
    /// `text` before the name, or between the name and its extension.
    Append { text: String, at_start: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchError {
    /// A new name would be empty, "." or "..".
    Empty,
    Slash,
    /// "Start at" is not a number (or too big to count from).
    BadStart,
    /// A new name would pass the 255 bytes a file name can hold.
    TooLong,
    /// Two items would get this name.
    Twice(OsString),
    /// An item outside the batch already has this name.
    Exists(OsString),
}

impl BatchError {
    pub fn message(&self) -> String {
        match self {
            Self::Empty => tr!("One of the names would be empty", "Um dos nomes ficaria vazio").into(),
            Self::Slash => tr!("Names can't contain /", "O nome não pode conter /").into(),
            Self::BadStart => tr!("“Start at” must be a number", "“Começa em” precisa ser um número").into(),
            Self::TooLong => tr!("One of the names would be too long", "Um dos nomes ficaria longo demais").into(),
            Self::Twice(name) => trf!("Two items would be named “{}”", "Dois itens ficariam com o nome “{}”", name.to_string_lossy()),
            Self::Exists(name) => trf!("“{}” already exists in this folder", "Já existe “{}” nesta pasta", name.to_string_lossy()),
        }
    }
}

/// The new name of each item, in order. `items` are the names and whether
/// each is a folder (a folder has no extension to keep); `existing` the names
/// in the folder outside the batch. Items may trade names among themselves.
pub fn plan(items: &[(OsString, bool)], mode: &RenameMode, existing: &HashSet<OsString>) -> Result<Vec<OsString>, BatchError> {
    let (first, width) = match mode {
        RenameMode::Number { start, .. } => {
            let digits = start.trim();
            let first: u64 = digits.parse().map_err(|_| BatchError::BadStart)?;
            (first, digits.len().min(32))
        }
        _ => (0, 0),
    };
    let mut names = Vec::with_capacity(items.len());
    for (index, (name, is_dir)) in items.iter().enumerate() {
        let bytes = name.as_bytes();
        let new = match mode {
            RenameMode::Replace { find, with } => replace(bytes, find.as_bytes(), with.as_bytes()),
            RenameMode::Number { base, .. } => {
                let (_, ext) = split_ext(bytes, *is_dir);
                let number = first.checked_add(index as u64).ok_or(BatchError::BadStart)?;
                let mut out = base.as_bytes().to_vec();
                out.extend_from_slice(format!("{number:0width$}").as_bytes());
                out.extend_from_slice(ext);
                out
            }
            RenameMode::Append { text, at_start: true } => [text.as_bytes(), bytes].concat(),
            RenameMode::Append { text, at_start: false } => {
                let (stem, ext) = split_ext(bytes, *is_dir);
                [stem, text.as_bytes(), ext].concat()
            }
        };
        if new.is_empty() || new == b"." || new == b".." {
            return Err(BatchError::Empty);
        }
        if new.contains(&b'/') || new.contains(&0) {
            return Err(BatchError::Slash);
        }
        if new.len() > 255 {
            return Err(BatchError::TooLong);
        }
        names.push(OsString::from_vec(new));
    }
    let mut seen = HashSet::with_capacity(names.len());
    for name in &names {
        if !seen.insert(name.as_os_str()) {
            return Err(BatchError::Twice(name.clone()));
        }
        if existing.contains(name) {
            return Err(BatchError::Exists(name.clone()));
        }
    }
    Ok(names)
}

/// The name and its extension (with the dot); a folder or a dotfile has none,
/// and a compressed tar keeps both parts (".tar.gz").
pub(crate) fn split_ext(bytes: &[u8], is_dir: bool) -> (&[u8], &[u8]) {
    let at = (!is_dir).then(|| bytes.iter().rposition(|b| *b == b'.')).flatten().filter(|at| *at > 0);
    let at = at.map(|at| match bytes[..at].to_ascii_lowercase().strip_suffix(b".tar") {
        Some(stem) if !stem.is_empty() => at - 4,
        _ => at,
    });
    bytes.split_at(at.unwrap_or(bytes.len()))
}

fn replace(bytes: &[u8], find: &[u8], with: &[u8]) -> Vec<u8> {
    if find.is_empty() {
        return bytes.to_vec();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some(at) = rest.windows(find.len()).position(|w| w == find) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(with);
        rest = &rest[at + find.len()..];
    }
    out.extend_from_slice(rest);
    out
}

/// "Café Olé" → "cafe-ole-": a starting point for numbered names.
pub fn base_for(folder: &OsStr) -> String {
    let mut out = String::new();
    for c in folder.to_string_lossy().chars().map(crate::entry::fold) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    if !out.is_empty() && !out.ends_with('-') {
        out.push('-');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(names: &[&str]) -> Vec<(OsString, bool)> {
        names.iter().map(|n| (OsString::from(n), false)).collect()
    }

    fn strings(names: Vec<OsString>) -> Vec<String> {
        names.into_iter().map(|n| n.into_string().unwrap()).collect()
    }

    #[test]
    fn numbers_keep_each_extension_and_the_typed_width() {
        let mut list = items(&["backup.tar.zst", "briefing.pdf", "capa.png", ".bashrc"]);
        list.push(("Fotos.2024".into(), true));
        let mode = RenameMode::Number { base: "qm-".into(), start: "01".into() };
        let names = strings(plan(&list, &mode, &HashSet::new()).unwrap());
        assert_eq!(names, ["qm-01.tar.zst", "qm-02.pdf", "qm-03.png", "qm-04", "qm-05"]);
        let mode = RenameMode::Number { base: "x".into(), start: "9".into() };
        assert_eq!(strings(plan(&items(&["a", "b"]), &mode, &HashSet::new()).unwrap()), ["x9", "x10"]);
        let mode = RenameMode::Number { base: "x".into(), start: "um".into() };
        assert_eq!(plan(&items(&["a"]), &mode, &HashSet::new()), Err(BatchError::BadStart));
        // Counting past the largest number is refused, never a crash.
        let mode = RenameMode::Number { base: "x".into(), start: u64::MAX.to_string() };
        assert_eq!(plan(&items(&["a", "b"]), &mode, &HashSet::new()), Err(BatchError::BadStart));
        let mode = RenameMode::Number { base: "x".repeat(254), start: "01".into() };
        assert_eq!(plan(&items(&["a"]), &mode, &HashSet::new()), Err(BatchError::TooLong));
    }

    #[test]
    fn replace_and_append_work_on_bytes_and_keep_the_extension() {
        let odd = OsString::from_vec(b"caf\xe9-v1.txt".to_vec());
        let list = vec![(odd, false), ("nota-v1.md".into(), false)];
        let mode = RenameMode::Replace { find: "v1".into(), with: "v2".into() };
        let names = plan(&list, &mode, &HashSet::new()).unwrap();
        assert_eq!(names[0].as_bytes(), b"caf\xe9-v2.txt");
        assert_eq!(names[1], "nota-v2.md");
        let after = RenameMode::Append { text: " final".into(), at_start: false };
        assert_eq!(strings(plan(&items(&["a.txt", "b"]), &after, &HashSet::new()).unwrap()), ["a final.txt", "b final"]);
        let before = RenameMode::Append { text: "2026 ".into(), at_start: true };
        assert_eq!(strings(plan(&items(&["a.txt"]), &before, &HashSet::new()).unwrap()), ["2026 a.txt"]);
    }

    #[test]
    fn bad_names_and_collisions_are_refused_but_a_swap_is_not() {
        let replace = |find: &str, with: &str| RenameMode::Replace { find: find.into(), with: with.into() };
        assert_eq!(plan(&items(&["a"]), &replace("a", ""), &HashSet::new()), Err(BatchError::Empty));
        assert_eq!(plan(&items(&["a"]), &replace("a", "x/y"), &HashSet::new()), Err(BatchError::Slash));
        assert_eq!(plan(&items(&["a1", "a2"]), &replace("1", "2"), &HashSet::new()), Err(BatchError::Twice("a2".into())));
        let existing = HashSet::from([OsString::from("b1")]);
        assert_eq!(plan(&items(&["a1"]), &replace("a", "b"), &existing), Err(BatchError::Exists("b1".into())));
        // a ↔ b: each takes the other's name, inside the batch.
        let swap = plan(&items(&["a-b", "b-a"]), &replace("a-b", "tmp"), &HashSet::new()).unwrap();
        assert_eq!(strings(swap), ["tmp", "b-a"]);
        let mode = RenameMode::Number { base: "".into(), start: "1".into() };
        assert_eq!(strings(plan(&items(&["2", "1"]), &mode, &HashSet::new()).unwrap()), ["1", "2"]);
    }

    #[test]
    fn a_folder_name_becomes_a_base() {
        assert_eq!(base_for("Meu Mangá".as_ref()), "meu-manga-");
        assert_eq!(base_for("  Fotos 2024!".as_ref()), "fotos-2024-");
        assert_eq!(base_for("".as_ref()), "");
    }
}
