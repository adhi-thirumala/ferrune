//! Element's timestamp formats in the system time zone.

use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};

fn zoned(ms: i64) -> Option<ZonedDateTime> {
    Timestamp::from_millisecond(ms).ok().map(|ts| ts.to_zoned_datetime(TimeZone::system()))
}

/// Room list: time today, "Yesterday", weekday within a week, else day and month.
pub fn list(ms: i64) -> String {
    let Some(at) = zoned(ms) else { return String::new() };
    let now = ZonedDateTime::now();
    let days = (now.date() - at.date()).get_days();
    match days {
        ..=0 => at.strftime("%H:%M").to_string(),
        1 => "Yesterday".into(),
        2..=6 => at.strftime("%a").to_string(),
        _ if at.year() == now.year() => at.strftime("%-d %b").to_string(),
        _ => at.strftime("%-d %b %Y").to_string(),
    }
}

/// Message timestamps: hours and minutes.
pub fn clock(ms: i64) -> String {
    zoned(ms).map(|at| at.strftime("%H:%M").to_string()).unwrap_or_default()
}

/// Read receipts: time today, else the day and time.
pub fn seen(ms: i64) -> String {
    let Some(at) = zoned(ms) else { return String::new() };
    let now = ZonedDateTime::now();
    match (now.date() - at.date()).get_days() {
        ..=0 => at.strftime("%H:%M").to_string(),
        1 => at.strftime("Yesterday, %H:%M").to_string(),
        _ if at.year() == now.year() => at.strftime("%-d %b, %H:%M").to_string(),
        _ => at.strftime("%-d %b %Y, %H:%M").to_string(),
    }
}

/// Date dividers: "Today", "Yesterday", or the full date.
pub fn divider(ms: i64) -> String {
    let Some(at) = zoned(ms) else { return String::new() };
    let now = ZonedDateTime::now();
    match (now.date() - at.date()).get_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ if at.year() == now.year() => at.strftime("%A, %-d %B").to_string(),
        _ => at.strftime("%A, %-d %B %Y").to_string(),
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
