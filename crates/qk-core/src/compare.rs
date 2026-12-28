//! Two folders side by side: what differs, and which way a copy would go.
//!
//! Folders on both sides are walked; a folder on one side only is one row
//! (it is copied whole). Two files are equal with the same size and date
//! (two seconds apart at most: FAT keeps even seconds).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub is_dir: bool,
    /// A link, compared as itself: never copied (a copy would follow it).
    pub is_link: bool,
    pub size: u64,
    pub mtime: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Same,
    /// The left one is newer, or alone.
    ToRight,
    ToLeft,
    /// A file against a folder, the same date with other contents, or a
    /// link: never copied.
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffRow {
    /// Below both folders.
    pub rel: PathBuf,
    pub left: Option<Meta>,
    pub right: Option<Meta>,
    pub dir: Direction,
}

/// Every difference (and every equal file) below `left` and `right`, in
/// name order, folders first walked. Stops early when `cancelled`.
pub fn compare_dirs(left: &Path, right: &Path, cancelled: &dyn Fn() -> bool) -> Vec<DiffRow> {
    let mut rows = Vec::new();
    walk(left, right, Path::new(""), cancelled, &mut rows);
    rows
}

fn walk(left: &Path, right: &Path, rel: &Path, cancelled: &dyn Fn() -> bool, rows: &mut Vec<DiffRow>) {
    if cancelled() {
        return;
    }
    let (a, b) = match (listing(&left.join(rel)), listing(&right.join(rel))) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(_), _) | (_, Err(_)) => {
            rows.push(DiffRow { rel: rel.to_path_buf(), left: None, right: None, dir: Direction::Conflict });
            return;
        }
    };
    let mut names: Vec<&OsString> = a.keys().chain(b.keys().filter(|n| !a.contains_key(*n))).collect();
    names.sort_by(|x, y| crate::natural_cmp(&x.to_string_lossy(), &y.to_string_lossy()));
    for name in names {
        let here = rel.join(name);
        let (l, r) = (a.get(name).copied(), b.get(name).copied());
        let dir = match (l, r) {
            (Some(l), Some(r)) if l.is_dir && r.is_dir => {
                walk(left, right, &here, cancelled, rows);
                continue;
            }
            (Some(m), None) | (None, Some(m)) if m.is_link => Direction::Conflict,
            (Some(_), None) => Direction::ToRight,
            (None, Some(_)) => Direction::ToLeft,
            (Some(l), Some(r)) => direction(l, r),
            (None, None) => continue,
        };
        rows.push(DiffRow { rel: here, left: l, right: r, dir });
    }
}

fn direction(l: Meta, r: Meta) -> Direction {
    if l.is_dir != r.is_dir || l.is_link || r.is_link {
        return Direction::Conflict;
    }
    let secs = |m: Meta| m.mtime.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let (a, b) = (secs(l), secs(r));
    match (a.abs_diff(b) <= 2, l.size == r.size) {
        (true, true) => Direction::Same,
        (true, false) => Direction::Conflict,
        (false, _) if a > b => Direction::ToRight,
        (false, _) => Direction::ToLeft,
    }
}

/// A folder's names and what they are; links as themselves, never followed.
fn listing(dir: &Path) -> std::io::Result<BTreeMap<OsString, Meta>> {
    let entries = fs::read_dir(dir)?;
    Ok(entries
        .flatten()
        .filter_map(|entry| {
            let meta = fs::symlink_metadata(entry.path()).ok()?;
            let is_link = meta.file_type().is_symlink();
            Some((entry.file_name(), Meta { is_dir: meta.is_dir(), is_link, size: meta.len(), mtime: meta.modified().ok() }))
        })
        .collect())
}

/// What copying one way takes: the older copies at the destination, to go to
/// the trash first, and the sources grouped by the folder they go into.
pub fn copy_plan(rows: &[DiffRow], left: &Path, right: &Path, to_right: bool) -> (Vec<PathBuf>, Vec<(PathBuf, Vec<PathBuf>)>) {
    let (from, to, way) = if to_right { (left, right, Direction::ToRight) } else { (right, left, Direction::ToLeft) };
    let mut trash = Vec::new();
    let mut groups: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for row in rows.iter().filter(|row| row.dir == way) {
        let dest = to.join(&row.rel);
        let present = if to_right { row.right.is_some() } else { row.left.is_some() };
        if present {
            trash.push(dest.clone());
        }
        let parent = dest.parent().map(Path::to_path_buf).unwrap_or_else(|| to.to_path_buf());
        groups.entry(parent).or_default().push(from.join(&row.rel));
    }
    (trash, groups.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn file(path: &Path, text: &str, day: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(day * 86_400);
        fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    }

    #[test]
    fn rows_say_which_side_is_newer_alone_or_equal() {
        let root = std::env::temp_dir().join(format!("quack-compare-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (l, r) = (root.join("l"), root.join("r"));
        file(&l.join("igual.txt"), "a", 10);
        file(&r.join("igual.txt"), "a", 10);
        file(&l.join("novo-esquerda.md"), "v2", 20);
        file(&r.join("novo-esquerda.md"), "v1", 10);
        file(&l.join("so-esquerda.pdf"), "x", 5);
        file(&r.join("Pasta só direita/a.txt"), "x", 5);
        file(&l.join("Comum/dentro.txt"), "velho", 1);
        file(&r.join("Comum/dentro.txt"), "novo!", 30);
        file(&l.join("mesmo-dia.txt"), "curto", 7);
        file(&r.join("mesmo-dia.txt"), "comprido", 7);
        fs::create_dir_all(l.join("conflito")).unwrap();
        std::os::unix::fs::symlink("igual.txt", l.join("link")).unwrap();
        file(&r.join("conflito"), "file", 3);
        let rows = compare_dirs(&l, &r, &|| false);
        let got: Vec<(String, Direction)> = rows.iter().map(|row| (row.rel.to_string_lossy().into_owned(), row.dir)).collect();
        let want = [
            ("Comum/dentro.txt", Direction::ToLeft),
            ("conflito", Direction::Conflict),
            ("igual.txt", Direction::Same),
            ("link", Direction::Conflict),
            ("mesmo-dia.txt", Direction::Conflict),
            ("novo-esquerda.md", Direction::ToRight),
            ("Pasta só direita", Direction::ToLeft),
            ("so-esquerda.pdf", Direction::ToRight),
        ];
        assert_eq!(got, want.map(|(n, d)| (n.to_string(), d)));
        // To the left: the old copy there goes to the trash, both arrive.
        let (trash, groups) = copy_plan(&rows, &l, &r, false);
        assert_eq!(trash, [l.join("Comum/dentro.txt")]);
        assert_eq!(groups, [(l.clone(), vec![r.join("Pasta só direita")]), (l.join("Comum"), vec![r.join("Comum/dentro.txt")])]);
        let (trash, groups) = copy_plan(&rows, &l, &r, true);
        assert_eq!(trash, [r.join("novo-esquerda.md")]);
        assert_eq!(groups, [(r.clone(), vec![l.join("novo-esquerda.md"), l.join("so-esquerda.pdf")])]);
        // Cancelled before it starts: nothing.
        assert!(compare_dirs(&l, &r, &|| true).is_empty());
        // A copy keeps the date, so a copied file compares equal, even a
        // read-only one.
        let mut mode = fs::metadata(l.join("so-esquerda.pdf")).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o444);
        fs::set_permissions(l.join("so-esquerda.pdf"), mode).unwrap();
        crate::fsutil::copy_tree(&l.join("so-esquerda.pdf"), &r.join("so-esquerda.pdf")).unwrap();
        let again = compare_dirs(&l, &r, &|| false);
        assert!(again.iter().any(|row| row.rel == Path::new("so-esquerda.pdf") && row.dir == Direction::Same));
        fs::remove_dir_all(root).unwrap();
    }
}
