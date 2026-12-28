//! Listing-owned date text. Local timezone lookup and formatting run in workers.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use chrono::{DateTime, FixedOffset, Local, NaiveDate, Utc};

use crate::{DateStyle, Entry, ListColumn};

/// Current timezone offset, sampled by the status worker (also across DST changes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateClock(FixedOffset);

impl Default for DateClock {
    fn default() -> Self {
        Self(FixedOffset::east_opt(0).unwrap())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayDay(NaiveDate);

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

#[derive(Debug)]
pub struct DateLabels {
    minute: i64,
    day: NaiveDate,
    /// Full, today and yesterday texts back to back in one allocation; the
    /// short style is the date prefix of the full one.
    text: String,
    short: usize,
    full: usize,
    today: usize,
}

/// Labels only show minutes, so every timestamp inside one minute shares them.
fn minute_of(time: SystemTime) -> i64 {
    utc_datetime(time)
        .map(|dt| dt.timestamp().div_euclid(60))
        .unwrap_or(i64::MIN)
}

impl DateLabels {
    fn new(time: SystemTime) -> Self {
        let Some(utc) = utc_datetime(time) else {
            return Self { minute: i64::MIN, day: NaiveDate::default(), text: "—".into(), short: 3, full: 3, today: 3 };
        };
        let dt: DateTime<Local> = utc.with_timezone(&Local);
        use std::fmt::Write;
        let mut text = String::with_capacity(40);
        let _ = write!(text, "{}", dt.format(tr!("%Y-%m-%d", "%d/%m/%Y")));
        let short = text.len();
        let _ = write!(text, "{}", dt.format(" %H:%M"));
        let full = text.len();
        let mut time_of_day = [0u8; 16];
        let clock = &mut time_of_day[..full - short];
        clock.copy_from_slice(&text.as_bytes()[short..full]);
        let clock = std::str::from_utf8(clock).unwrap_or_default();
        text.push_str(tr!("Today,", "Hoje,"));
        text.push_str(clock);
        let today = text.len();
        text.push_str(tr!("Yesterday,", "Ontem,"));
        text.push_str(clock);
        Self { minute: minute_of(time), day: dt.date_naive(), text, short, full, today }
    }

    pub fn text(&self, style: DateStyle, day: DisplayDay) -> &str {
        if style == DateStyle::Full {
            &self.text[..self.full]
        } else if day.0 == self.day {
            &self.text[self.full..self.today]
        } else if day.0.pred_opt() == Some(self.day) {
            &self.text[self.today..]
        } else {
            &self.text[..self.short]
        }
    }
}

/// Cache the four date columns for this listing in the worker. Timestamps in
/// the same minute share one label, so a folder costs one format per distinct
/// minute; day rollover only picks another slice of the same string.
pub fn prepare(entries: &mut [Entry]) {
    let mut labels: HashMap<i64, Arc<DateLabels>> = HashMap::new();
    for entry in entries {
        entry.date_labels =
            [entry.changed, entry.mtime, entry.created, entry.accessed].map(|time| {
                time.map(|time| {
                    Arc::clone(
                        labels
                            .entry(minute_of(time))
                            .or_insert_with(|| Arc::new(DateLabels::new(time))),
                    )
                })
            });
    }
}

impl Entry {
    pub fn date_text(&self, column: ListColumn, style: DateStyle, day: DisplayDay) -> &str {
        let (index, time) = match column {
            ListColumn::Added => (0, self.changed),
            ListColumn::Modified => (1, self.mtime),
            ListColumn::Created => (2, self.created),
            ListColumn::Accessed => (3, self.accessed),
            _ => return "",
        };
        self.date_labels[index]
            .as_ref()
            .filter(|labels| time.map(minute_of) == Some(labels.minute))
            .map_or("", |labels| labels.text(style, day))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{format_datetime, format_relative, EntryKind};
    use chrono::TimeZone;

    #[test]
    fn cached_dates_match_legacy_and_share_equal_timestamps() {
        let mut entry = Entry::new("a".into(), "/a".into(), EntryKind::File);
        for time in [
            SystemTime::now(),
            SystemTime::now() - std::time::Duration::from_secs(86_400),
            SystemTime::UNIX_EPOCH,
            Local
                .with_ymd_and_hms(2010, 1, 3, 23, 58, 0)
                .unwrap()
                .into(),
        ] {
            entry.mtime = Some(time);
            entry.changed = Some(time);
            prepare(std::slice::from_mut(&mut entry));
            let day = DateClock::capture().day(SystemTime::now());
            assert_eq!(
                entry.date_text(ListColumn::Modified, DateStyle::Full, day),
                format_datetime(time)
            );
            assert_eq!(
                entry.date_text(ListColumn::Added, DateStyle::Relative, day),
                format_relative(time)
            );
            assert!(Arc::ptr_eq(
                entry.date_labels[0].as_ref().unwrap(),
                entry.date_labels[1].as_ref().unwrap()
            ));
        }
    }

    #[test]
    fn midnight_and_style_switch_need_no_reformatting() {
        let dt = Local.with_ymd_and_hms(2026, 10, 20, 14, 23, 0).unwrap();
        let labels = DateLabels::new(dt.into());
        let day = |n| DisplayDay(NaiveDate::from_ymd_opt(2026, 10, n).unwrap());
        assert_eq!(labels.text(DateStyle::Relative, day(20)), "Today, 14:23");
        assert_eq!(labels.text(DateStyle::Relative, day(21)), "Yesterday, 14:23");
        assert_eq!(labels.text(DateStyle::Relative, day(22)), "2026-10-20");
        assert_eq!(labels.text(DateStyle::Full, day(20)), "2026-10-20 14:23");
        assert_eq!(labels.text(DateStyle::Full, day(22)), "2026-10-20 14:23");
    }

    #[test]
    fn changed_timestamp_never_uses_old_labels() {
        let mut entry = Entry::new("a".into(), "/a".into(), EntryKind::File);
        entry.mtime = Some(SystemTime::UNIX_EPOCH);
        prepare(std::slice::from_mut(&mut entry));
        entry.mtime = Some(SystemTime::now());
        assert_eq!(
            entry.date_text(
                ListColumn::Modified,
                DateStyle::Full,
                DateClock::capture().day(SystemTime::now())
            ),
            ""
        );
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
