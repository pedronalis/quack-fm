//! Headings over a listing: its entries gathered by type or by date.

use std::cmp::Reverse;
use std::time::SystemTime;

use chrono::Datelike;
use serde::{Deserialize, Serialize};

use crate::date_labels::{DateClock, DisplayDay};
use crate::format::{is_archive, is_audio, is_magick_picture, is_native_picture, is_video};
use crate::search_query::QueryKind;
use crate::{Entry, EntryKind, SortKey};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupBy {
    #[default]
    None,
    Kind,
    Date,
}

/// In the order they show.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Folders,
    Images,
    Videos,
    Audio,
    Documents,
    Archives,
    Other,
    Today,
    Yesterday,
    Week,
    Month,
    ThisYear,
    Year(Reverse<i32>),
    Undated,
}

impl Group {
    fn label(self) -> String {
        match self {
            Self::Folders => tr!("Folders", "Pastas"),
            Self::Images => tr!("Images", "Imagens"),
            Self::Videos => tr!("Videos", "Vídeos"),
            Self::Audio => tr!("Audio", "Áudio"),
            Self::Documents => tr!("Documents", "Documentos"),
            Self::Archives => tr!("Archives", "Compactados"),
            Self::Other => tr!("Other", "Outros"),
            Self::Today => tr!("Today", "Hoje"),
            Self::Yesterday => tr!("Yesterday", "Ontem"),
            Self::Week => tr!("Last 7 days", "Últimos 7 dias"),
            Self::Month => tr!("Last 30 days", "Últimos 30 dias"),
            Self::ThisYear => tr!("This year", "Este ano"),
            Self::Year(Reverse(year)) => return year.to_string(),
            Self::Undated => tr!("No date", "Sem data"),
        }
        .into()
    }

    /// By date, it is the one the listing is sorted by, or else when the contents changed.
    fn of(entry: &Entry, by: GroupBy, sort: SortKey, today: DisplayDay) -> Self {
        if by == GroupBy::Date {
            let Some(day) = entry.day(sort) else { return Self::Undated };
            return match (today.0 - day).num_days() {
                // A clock set ahead, or another time zone.
                ..=0 => Self::Today,
                1 => Self::Yesterday,
                2..=7 => Self::Week,
                8..=30 => Self::Month,
                _ if day.year() == today.0.year() => Self::ThisYear,
                _ => Self::Year(Reverse(day.year())),
            };
        }
        if entry.kind == EntryKind::Dir {
            return Self::Folders;
        }
        if entry.path.file_name().is_some_and(is_archive) {
            return Self::Archives;
        }
        match entry.extension().unwrap_or_default().as_str() {
            ext if is_native_picture(ext) || is_magick_picture(ext) || ext == "svg" => Self::Images,
            ext if is_video(ext) => Self::Videos,
            ext if is_audio(ext) => Self::Audio,
            ext if QueryKind::Documents.extensions().contains(&ext) => Self::Documents,
            _ => Self::Other,
        }
    }
}

/// Gathers a sorted listing, in the worker: each group keeps the order it had.
pub fn arrange(entries: &mut [Entry], by: GroupBy, sort: SortKey) {
    if by != GroupBy::None {
        let today = DateClock::capture().day(SystemTime::now());
        entries.sort_by_cached_key(|entry| Group::of(entry, by, sort, today));
    }
}

/// What each heading of an arranged listing says, and over how many entries.
/// Cheap enough for every frame: it looks at a few entries per group.
pub fn headings(entries: &[Entry], by: GroupBy, sort: SortKey, today: DisplayDay) -> Vec<(String, usize)> {
    let mut headings = vec![];
    let mut rest = if by == GroupBy::None { &[] } else { entries };
    while let Some(first) = rest.first() {
        let group = Group::of(first, by, sort, today);
        // One at least: past midnight the listing is still in yesterday's order.
        let len = rest.partition_point(|entry| Group::of(entry, by, sort, today) <= group).max(1);
        headings.push((group.label(), len));
        rest = &rest[len..];
    }
    headings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{sort_entries, SortOrder};
    use std::time::Duration;

    fn listing(names: &[(&str, u64)]) -> Vec<Entry> {
        let mut entries: Vec<_> = names
            .iter()
            .map(|(name, days_ago)| {
                let kind = if name.ends_with('/') { EntryKind::Dir } else { EntryKind::File };
                let name = name.trim_end_matches('/');
                let mut entry = Entry::new(name.into(), format!("/x/{name}").into(), kind);
                entry.mtime = Some(SystemTime::now() - Duration::from_secs(days_ago * 86_400));
                entry
            })
            .collect();
        crate::date_labels::prepare(&mut entries);
        entries
    }

    fn shown(entries: &[Entry], by: GroupBy) -> Vec<String> {
        let today = DateClock::capture().day(SystemTime::now());
        let mut left = entries.iter();
        let mut lines = vec![];
        for (label, len) in headings(entries, by, SortKey::Name, today) {
            let names: Vec<_> = left.by_ref().take(len).map(|e| e.name.to_string_lossy()).collect();
            lines.push(format!("{label}: {}", names.join(" ")));
        }
        assert!(left.next().is_none(), "every entry is under a heading");
        lines
    }

    #[test]
    fn types_come_in_a_fixed_order_and_keep_the_sort() {
        let mut entries = listing(&[
            ("b.zip", 0),
            ("a.mkv", 0),
            ("z.png", 0),
            ("notes.tar.gz", 0),
            ("sub/", 0),
            ("c.heic", 0),
            ("t.txt", 0),
            ("s.flac", 0),
            ("noext", 0),
            ("disc.iso", 0),
        ]);
        sort_entries(&mut entries, SortKey::Name, SortOrder::Descending, true);
        arrange(&mut entries, GroupBy::Kind, SortKey::Name);
        assert_eq!(
            shown(&entries, GroupBy::Kind),
            [
                "Folders: sub",
                "Images: z.png c.heic",
                "Videos: a.mkv",
                "Audio: s.flac",
                "Documents: t.txt",
                "Archives: notes.tar.gz b.zip",
                "Other: noext disc.iso",
            ]
        );
        assert!(shown(&[], GroupBy::Kind).is_empty());
        let today = DateClock::capture().day(SystemTime::now());
        assert!(headings(&entries, GroupBy::None, SortKey::Name, today).is_empty());
    }

    #[test]
    fn dates_go_from_today_back_with_folders_first_in_each() {
        let mut entries = listing(&[
            ("old.txt", 800),
            ("older.txt", 1200),
            ("b.txt", 0),
            ("z/", 0),
            ("y.txt", 1),
            ("w.txt", 7),
            ("m.txt", 8),
            ("m2/", 30),
            ("lost", 0),
        ]);
        entries[8].mtime = None;
        sort_entries(&mut entries, SortKey::Name, SortOrder::Ascending, true);
        arrange(&mut entries, GroupBy::Date, SortKey::Name);
        let shown = shown(&entries, GroupBy::Date);
        assert_eq!(
            shown[..4],
            ["Today: z b.txt", "Yesterday: y.txt", "Last 7 days: w.txt", "Last 30 days: m2 m.txt"]
        );
        let years: Vec<_> = shown[4..].iter().map(|line| line.split_once(": ").unwrap()).collect();
        assert_eq!((years[0].1, years[1].1, years[2]), ("old.txt", "older.txt", ("No date", "lost")));
        assert!(years[0].0.parse::<i32>().unwrap() > years[1].0.parse().unwrap());
    }
}
