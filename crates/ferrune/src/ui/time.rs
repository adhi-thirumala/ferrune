//! Element's timestamp formats in the system time zone and the active language.

use std::sync::atomic::{AtomicBool, Ordering};

use ferrune_l10n::{date, tr};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};

/// Whether clocks are written in 24-hour time; set once per frame from the preference
/// (or the system's format when the preference follows it).
static HOUR_24: AtomicBool = AtomicBool::new(true);

/// Chooses the clock used by every timestamp this process draws.
pub fn set_24_hour(on: bool) {
    HOUR_24.store(on, Ordering::Relaxed);
}

/// The clock the preference chose.
pub fn is_24_hour() -> bool {
    HOUR_24.load(Ordering::Relaxed)
}

fn zoned(ms: i64) -> Option<ZonedDateTime> {
    Timestamp::from_millisecond(ms).ok().map(|ts| ts.to_zoned_datetime(TimeZone::system()))
}

/// Hours and minutes in the active clock: "14:05" or "2:05 PM".
fn hour_minute(at: &ZonedDateTime) -> String {
    date::time(at.time(), is_24_hour())
}

/// Room list: time today, "Yesterday", weekday within a week, else day and month.
pub fn list(ms: i64) -> String {
    let Some(at) = zoned(ms) else { return String::new() };
    let now = ZonedDateTime::now();
    let days = (now.date() - at.date()).get_days();
    match days {
        ..=0 => hour_minute(&at),
        1 => tr!("Yesterday").into(),
        2..=6 => date::short_weekday(at.date()).into(),
        _ if at.year() == now.year() => date::short(at.date()),
        _ => date::short_with_year(at.date()),
    }
}

/// Message timestamps: hours and minutes.
pub fn clock(ms: i64) -> String {
    zoned(ms).map(|at| hour_minute(&at)).unwrap_or_default()
}

/// Read receipts: time today, else the day and time.
pub fn seen(ms: i64) -> String {
    let Some(at) = zoned(ms) else { return String::new() };
    let now = ZonedDateTime::now();
    let time = hour_minute(&at);
    let date = match (now.date() - at.date()).get_days() {
        ..=0 => return time,
        1 => return tr!("Yesterday, {time}", time),
        _ if at.year() == now.year() => date::short(at.date()),
        _ => date::short_with_year(at.date()),
    };
    tr!("{date}, {time}", date, time)
}

/// Date dividers: "Today", "Yesterday", or the full date.
pub fn divider(ms: i64) -> String {
    let Some(at) = zoned(ms) else { return String::new() };
    let now = ZonedDateTime::now();
    match (now.date() - at.date()).get_days() {
        0 => tr!("Today").into(),
        1 => tr!("Yesterday").into(),
        _ if at.year() == now.year() => date::weekday(at.date()),
        _ => date::weekday_with_year(at.date()),
    }
}

/// A length or position in a recording: minutes and seconds, with hours when it has any.
pub fn length(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    match (total / 3600, total / 60 % 60, total % 60) {
        (0, m, s) => format!("{m}:{s:02}"),
        (h, m, s) => format!("{h}:{m:02}:{s:02}"),
    }
}

/// A day in full: "3 March 2025".
pub fn day(ms: i64) -> String {
    zoned(ms).map(|at| date::long(at.date())).unwrap_or_default()
}

/// Month headings: "March 2025".
pub fn month(ms: i64) -> String {
    zoned(ms).map(|at| date::month(at.date())).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twelve_hour_clock_is_unpadded_with_meridiem() {
        set_24_hour(false);
        let twelve = clock(0);
        assert!(twelve.ends_with(" AM") || twelve.ends_with(" PM"), "{twelve}");
        let hour = twelve.split(':').next().expect("an hour");
        assert!(hour != "00" && !hour.starts_with('0'), "unpadded hour: {twelve}");
        set_24_hour(true);
        let twenty_four = clock(0);
        assert_eq!(twenty_four.len(), 5, "{twenty_four}");
        assert_eq!(twenty_four.as_bytes()[2], b':');
    }
}
