//! A single filesystem entry and the ordering rules used everywhere in the UI.

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    File,
    Symlink,
    Other,
}

impl EntryKind {
    pub fn is_dir(self) -> bool {
        matches!(self, Self::Dir)
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: Box<OsStr>,
    pub path: PathBuf,
    pub kind: EntryKind,
    /// Filled lazily: listing directories does not stat every child.
    pub size: Option<u64>,
    pub mtime: Option<SystemTime>,
    /// Set when the entry is a symlink, to whatever it points at.
    pub link_target: Option<Box<Path>>,
    /// For directories, how many visible children they hold (capped at
    /// [`CHILD_COUNT_CAP`]); filled with the stat pass.
    pub children: Option<u32>,
    /// Tag ids from the `user.quack-tags` xattr, known or not; filled with the stat pass.
    pub tags: Vec<String>,
    /// When the inode last changed: the arrival in the folder, near enough
    /// ("Date added"). Filled with the stat pass, like the two below.
    pub changed: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    /// Picture size and play length, when the list shows them; filled by
    /// the app from the thumbnail cache or the image header.
    pub media: Option<Box<MediaInfo>>,
    /// Minutes the local time was ahead of UTC at each date, filled by the
    /// listing worker.
    pub date_offsets: [i16; 4],
}

/// What a picture or a video measures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaInfo {
    pub size: Option<(u32, u32)>,
    pub length_ms: Option<u64>,
}

/// Counting stops here: a folder this full reads as "10,000+ items".
pub const CHILD_COUNT_CAP: u32 = 10_000;

impl Entry {
    pub fn new(name: OsString, path: PathBuf, kind: EntryKind) -> Self {
        Self {
            name: name.into(),
            path,
            kind,
            size: None,
            mtime: None,
            link_target: None,
            children: None,
            tags: Vec::new(),
            changed: None,
            created: None,
            accessed: None,
            media: None,
            date_offsets: crate::date_labels::UNPREPARED,
        }
    }

    /// Name for display. Lossy on purpose: filesystem bytes are preserved in
    /// [`Entry::path`], which is what every operation uses.
    pub fn display_name(&self) -> std::borrow::Cow<'_, str> {
        self.name.to_string_lossy()
    }

    pub fn is_dir(&self) -> bool {
        self.kind.is_dir()
    }

    pub fn is_hidden(&self) -> bool {
        self.name.to_string_lossy().starts_with('.')
    }

    pub fn extension(&self) -> Option<String> {
        let name = self.name.to_string_lossy();
        let (stem, ext) = name.rsplit_once('.')?;
        if stem.is_empty() || ext.is_empty() {
            return None;
        }
        Some(ext.to_ascii_lowercase())
    }

    /// Attach metadata obtained elsewhere (preview pane, later the background stat pass).
    pub fn with_metadata(mut self, md: &std::fs::Metadata) -> Self {
        self.size = Some(md.len());
        self.mtime = md.modified().ok();
        self
    }
}

/// Directories first, then case-insensitive natural order of names.
pub fn dir_first_then_name(a: &Entry, b: &Entry) -> Ordering {
    b.is_dir()
        .cmp(&a.is_dir())
        .then_with(|| natural_cmp(&a.name.to_string_lossy(), &b.name.to_string_lossy()))
}

/// Case-insensitive comparison where digit runs compare numerically:
/// `file2` sorts before `file10`, `Foto 9` before `Foto 10`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut ac, mut bc) = (a, b);
    loop {
        match (ac.chars().next(), bc.chars().next()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let an = ac.bytes().take_while(u8::is_ascii_digit).count();
                let bn = bc.bytes().take_while(u8::is_ascii_digit).count();
                let ord = cmp_digit_run(&ac[..an], &bc[..bn]);
                if ord != Ordering::Equal { return ord; }
                ac = &ac[an..];
                bc = &bc[bn..];
            }
            (Some(x), Some(y)) => {
                let ord = fold(x).cmp(&fold(y));
                if ord != Ordering::Equal { return ord; }
                ac = &ac[x.len_utf8()..];
                bc = &bc[y.len_utf8()..];
            }
        }
    }
}

/// Lowercase and strip common Latin diacritics, so `área` sorts near `area`
/// instead of after `z` (codepoint order would put it there).
pub(crate) fn fold(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' | 'Á' | 'À' | 'Â' | 'Ã' | 'Ä' | 'Å' => 'a',
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => 'u',
        'ç' | 'Ç' => 'c',
        'ñ' | 'Ñ' => 'n',
        'ý' | 'ÿ' | 'Ý' => 'y',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

/// Type to find: whether `name` starts with what was typed, ignoring case
/// and accents ("pla" finds "Planilha", "are" finds "Área").
pub fn name_starts_with(name: &str, typed: &str) -> bool {
    let mut name = name.chars().map(fold);
    typed.chars().map(fold).all(|t| name.next() == Some(t))
}

fn cmp_digit_run(a: &str, b: &str) -> Ordering {
    let ta = a.trim_start_matches('0');
    let tb = b.trim_start_matches('0');
    let ta = if ta.is_empty() { "0" } else { ta };
    let tb = if tb.is_empty() { "0" } else { tb };
    ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_letters_find_a_name_by_its_start_without_case_or_accents() {
        assert!(name_starts_with("planilha-cpl.csv", "pla"));
        assert!(name_starts_with("Planilha", "PLA"));
        assert!(name_starts_with("Área de trabalho", "are"));
        assert!(name_starts_with("acao.txt", "açã"));
        assert!(!name_starts_with("proposta.odt", "pla"));
        assert!(!name_starts_with("pl", "pla"), "shorter than what was typed");
        assert!(name_starts_with("x", ""));
    }

    #[test]
    fn natural_order_puts_numbers_in_numeric_order() {
        let mut names = vec!["file10.txt", "file2.txt", "file1.txt"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["file1.txt", "file2.txt", "file10.txt"]);
    }

    #[test]
    fn natural_order_ignores_leading_zeros_and_case() {
        assert_eq!(natural_cmp("Foto 09", "foto 10"), Ordering::Less);
        // Leading zeros compare numerically; the case-only difference is
        // broken deterministically by the final whole-string tiebreak.
        assert_eq!(natural_cmp("IMG_002", "img_0002"), Ordering::Less);
        // Case-only difference: the raw-string tiebreak puts uppercase first.
        assert_eq!(natural_cmp("Relatório", "relatorio"), Ordering::Less);
        // Diacritics fold to the base letter instead of sorting after `z`.
        assert_eq!(natural_cmp("área", "Bola"), Ordering::Less);
        assert_eq!(natural_cmp("musicas", "Músicas"), Ordering::Greater);
    }

    #[test]
    fn natural_order_handles_digit_runs_of_different_length() {
        assert_eq!(natural_cmp("v1.2.10", "v1.2.9"), Ordering::Greater);
        assert_eq!(natural_cmp("a9999999999999999999", "a10000000000000000000"), Ordering::Less);
    }

    #[test]
    fn directories_come_before_files() {
        let dir = Entry::new("zdir".into(), "/tmp/zdir".into(), EntryKind::Dir);
        let file = Entry::new("afile".into(), "/tmp/afile".into(), EntryKind::File);
        assert_eq!(dir_first_then_name(&dir, &file), Ordering::Less);
        assert_eq!(dir_first_then_name(&file, &dir), Ordering::Greater);
    }

    #[test]
    fn extension_and_hidden() {
        let e = Entry::new("Arquivo.PDF".into(), "/tmp/Arquivo.PDF".into(), EntryKind::File);
        assert_eq!(e.extension().as_deref(), Some("pdf"));
        let h = Entry::new(".bashrc".into(), "/tmp/.bashrc".into(), EntryKind::File);
        assert!(h.is_hidden());
        assert_eq!(h.extension(), None);
    }
}
