//! Local-time helpers: day boundaries for the timeline and short labels.

use chrono::{Local, LocalResult, NaiveTime, TimeZone};

const DAY: i64 = 24 * 3600;

/// Unix seconds of local midnight starting the day that contains `now`.
pub fn local_day_start(now: i64) -> i64 {
    let (LocalResult::Single(t) | LocalResult::Ambiguous(t, _)) = Local.timestamp_opt(now, 0)
    else {
        return now - now.rem_euclid(DAY);
    };
    let midnight = t.date_naive().and_time(NaiveTime::MIN);
    match Local.from_local_datetime(&midnight) {
        LocalResult::Single(m) | LocalResult::Ambiguous(m, _) => m.timestamp(),
        LocalResult::None => now - now.rem_euclid(DAY),
    }
}

/// Timeline groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Period {
    Today,
    Yesterday,
    ThisWeek,
}

impl Period {
    pub fn title(self) -> &'static str {
        match self {
            Period::Today => "Today",
            Period::Yesterday => "Yesterday",
            Period::ThisWeek => "This week",
        }
    }
}

/// Which group `modified` falls in, given the start of today; `None` if
/// older than the 7-day window (or in the future by more than a day).
pub fn period(modified: i64, today_start: i64) -> Option<Period> {
    if modified >= today_start + 2 * DAY {
        None
    } else if modified >= today_start {
        Some(Period::Today)
    } else if modified >= today_start - DAY {
        Some(Period::Yesterday)
    } else if modified >= today_start - 6 * DAY {
        Some(Period::ThisWeek)
    } else {
        None
    }
}

/// `14:32` for today, `Mon 09:10` within the week, else `2026-12-01`.
/// `2026-12-25 14:32`, local time.
pub fn full_time(secs: i64) -> String {
    match Local.timestamp_opt(secs, 0) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => {
            t.format("%Y-%m-%d %H:%M").to_string()
        }
        LocalResult::None => String::new(),
    }
}

pub fn short_time(secs: i64, today_start: i64) -> String {
    let (LocalResult::Single(t) | LocalResult::Ambiguous(t, _)) = Local.timestamp_opt(secs, 0)
    else {
        return String::new();
    };
    if secs >= today_start {
        t.format("%H:%M").to_string()
    } else if secs >= today_start - 6 * DAY {
        t.format("%a %H:%M").to_string()
    } else {
        t.format("%Y-%m-%d").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_by_day() {
        let today = 100 * DAY;
        assert_eq!(period(today + 5, today), Some(Period::Today));
        assert_eq!(period(today - 1, today), Some(Period::Yesterday));
        assert_eq!(period(today - DAY, today), Some(Period::Yesterday));
        assert_eq!(period(today - DAY - 1, today), Some(Period::ThisWeek));
        assert_eq!(period(today - 6 * DAY, today), Some(Period::ThisWeek));
        assert_eq!(period(today - 6 * DAY - 1, today), None);
        assert_eq!(period(today + 3 * DAY, today), None);
    }

    #[test]
    fn day_start_is_a_local_midnight_before_now() {
        let now = 1_766_000_000; // December 2025
        let start = local_day_start(now);
        assert!(start <= now && now - start < DAY + 3600);
        assert_eq!(local_day_start(start), start);
        assert_eq!(short_time(start + 61, start).len(), 5);
    }
}
