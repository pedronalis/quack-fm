//! Date text of a listing. The local timezone is looked up in workers, so
//! drawing a date never touches the disk.
use std::time::SystemTime;

use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveDateTime, TimeDelta, Utc};

use crate::format::{full, relative_to};
use crate::{DateStyle, Entry, ListColumn, SortKey};

/// Current timezone offset, sampled by the status worker (also across DST changes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateClock(FixedOffset);

impl Default for DateClock {
    fn default() -> Self {
        Self(FixedOffset::east_opt(0).unwrap())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayDay(pub(crate) NaiveDate);

fn utc_datetime(time: SystemTime) -> Option<DateTime<Utc>> {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => DateTime::from_timestamp(i64::try_from(d.as_secs()).ok()?, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let secs = i64::try_from(d.as_secs()).ok()?;
            if d.subsec_nanos() == 0 {
                DateTime::from_timestamp(secs.checked_neg()?, 0)
            } else {
                DateTime::from_timestamp(secs.checked_neg()?.checked_sub(1)?, 1_000_000_000 - d.subsec_nanos())
            }
        }
    }
}

fn local(time: SystemTime, offset: i16) -> Option<NaiveDateTime> {
    utc_datetime(time)?.naive_utc().checked_add_signed(TimeDelta::minutes(offset.into()))
}

impl DateClock {
    pub fn capture() -> Self {
        Self(*Local::now().offset())
    }

    /// Pure arithmetic: never asks chrono's Local timezone cache to touch disk.
    pub fn day(self, now: SystemTime) -> DisplayDay {
        DisplayDay(
            utc_datetime(now)
                .map(|dt| dt.with_timezone(&self.0).date_naive())
                .unwrap_or_default(),
        )
    }
}

/// An entry that no worker has prepared shows no date.
pub const UNPREPARED: [i16; 4] = [i16::MIN; 4];

/// Look up, in the worker, how many minutes the local time was ahead of UTC at
/// each of the four dates.
pub fn prepare(entries: &mut [Entry]) {
    for entry in entries {
        entry.date_offsets =
            [entry.changed, entry.mtime, entry.created, entry.accessed].map(|time| {
                time.and_then(utc_datetime).map_or(0, |utc| {
                    (utc.with_timezone(&Local).offset().local_minus_utc() / 60) as i16
                })
            });
    }
}

impl Entry {
    /// The local day of the date `sort` goes by; of the last change to the contents for the others.
    pub(crate) fn day(&self, sort: SortKey) -> Option<NaiveDate> {
        let (index, time) = match sort {
            SortKey::Added => (0, self.changed),
            SortKey::Created => (2, self.created),
            SortKey::Accessed => (3, self.accessed),
            _ => (1, self.mtime),
        };
        let offset = self.date_offsets[index];
        (offset != i16::MIN).then_some(())?;
        Some(local(time?, offset)?.date())
    }

    pub fn date_text(&self, column: ListColumn, style: DateStyle, day: DisplayDay) -> String {
        let (index, time) = match column {
            ListColumn::Added => (0, self.changed),
            ListColumn::Modified => (1, self.mtime),
            ListColumn::Created => (2, self.created),
            ListColumn::Accessed => (3, self.accessed),
            _ => return String::new(),
        };
        let (Some(time), offset @ -1439..) = (time, self.date_offsets[index]) else {
            return String::new();
        };
        match (local(time, offset), style) {
            (None, _) => "—".to_string(),
            (Some(local), DateStyle::Full) => full(local),
            (Some(local), DateStyle::Relative) => relative_to(local, day.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{format_datetime, format_relative, EntryKind};
    use chrono::TimeZone;
    use std::time::Duration;

    #[test]
    fn a_prepared_date_reads_like_one_asked_of_the_system() {
        let mut entry = Entry::new("a".into(), "/a".into(), EntryKind::File);
        let day = DateClock::capture().day(SystemTime::now());
        // Half hours across two years take in every change of the local clock.
        let times = (0..2 * 365 * 48).map(|n| SystemTime::now() - Duration::from_secs(n * 1800));
        for time in times.chain([SystemTime::UNIX_EPOCH, SystemTime::UNIX_EPOCH - Duration::from_millis(1)]) {
            entry.mtime = Some(time);
            entry.changed = Some(time);
            prepare(std::slice::from_mut(&mut entry));
            assert_eq!(entry.date_text(ListColumn::Modified, DateStyle::Full, day), format_datetime(time));
            assert_eq!(entry.date_text(ListColumn::Added, DateStyle::Relative, day), format_relative(time));
        }
        assert_eq!(entry.date_text(ListColumn::Created, DateStyle::Full, day), "");
    }

    #[test]
    fn the_day_picks_the_words() {
        let mut entry = Entry::new("a".into(), "/a".into(), EntryKind::File);
        entry.mtime = Some(Local.with_ymd_and_hms(2026, 10, 20, 14, 23, 0).unwrap().into());
        let text = |entry: &Entry, style, n| {
            entry.date_text(ListColumn::Modified, style, DisplayDay(NaiveDate::from_ymd_opt(2026, 10, n).unwrap()))
        };
        assert_eq!(text(&entry, DateStyle::Full, 20), "", "no worker looked at it yet");
        prepare(std::slice::from_mut(&mut entry));
        assert_eq!(text(&entry, DateStyle::Relative, 20), "Today, 14:23");
        assert_eq!(text(&entry, DateStyle::Relative, 21), "Yesterday, 14:23");
        assert_eq!(text(&entry, DateStyle::Relative, 22), "2026-10-20");
        assert_eq!(text(&entry, DateStyle::Full, 20), "2026-10-20 14:23");
        assert_eq!(text(&entry, DateStyle::Full, 22), "2026-10-20 14:23");
    }

    #[test]
    fn extreme_timestamps_never_panic() {
        let far_future = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10_000_000_000_000);
        let far_past = SystemTime::UNIX_EPOCH
            .checked_sub(std::time::Duration::from_secs(10_000_000_000_000))
            .unwrap();
        let clock = DateClock::capture();
        let mut entry = Entry::new("a".into(), "/a".into(), EntryKind::File);
        for time in [far_future, far_past] {
            let _ = clock.day(time);
            entry.mtime = Some(time);
            prepare(std::slice::from_mut(&mut entry));
            assert_eq!(
                entry.date_text(ListColumn::Modified, DateStyle::Full, clock.day(SystemTime::now())),
                "—"
            );
        }
    }
}
