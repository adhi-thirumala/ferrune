//! Dates and times in the active language. Month and weekday names and the order of a date's
//! parts are messages like any other, so a language needs nothing but its PO file.

use jiff::civil::{Date, Time, Weekday};

use crate::tr;

/// Hours and minutes: "14:05", or "2:05 PM".
pub fn time(at: Time, hour_24: bool) -> String {
    let minute = at.minute();
    if hour_24 {
        return format!("{:02}:{minute:02}", at.hour());
    }
    let hour = match at.hour() % 12 {
        0 => 12,
        hour => hour,
    };
    let minute = format_args!("{minute:02}");
    if at.hour() < 12 {
        tr!("{hour}:{minute} AM", hour, minute)
    } else {
        tr!("{hour}:{minute} PM", hour, minute)
    }
}

/// "Wed".
pub fn short_weekday(date: Date) -> &'static str {
    match date.weekday() {
        Weekday::Monday => tr!(ctx: "short weekday", "Mon"),
        Weekday::Tuesday => tr!(ctx: "short weekday", "Tue"),
        Weekday::Wednesday => tr!(ctx: "short weekday", "Wed"),
        Weekday::Thursday => tr!(ctx: "short weekday", "Thu"),
        Weekday::Friday => tr!(ctx: "short weekday", "Fri"),
        Weekday::Saturday => tr!(ctx: "short weekday", "Sat"),
        Weekday::Sunday => tr!(ctx: "short weekday", "Sun"),
    }
}

/// "5 Mar".
pub fn short(date: Date) -> String {
    tr!(ctx: "short date", "{day} {month}", day = date.day(), month = short_month(date))
}

/// "5 Mar 2025".
pub fn short_with_year(date: Date) -> String {
    tr!(ctx: "short date", "{day} {month} {year}", day = date.day(), month = short_month(date), year = date.year())
}

/// "5 March 2025".
pub fn long(date: Date) -> String {
    tr!(ctx: "date", "{day} {month} {year}", day = date.day(), month = month_in_date(date), year = date.year())
}

/// "Wednesday, 5 March".
pub fn weekday(date: Date) -> String {
    tr!(ctx: "date", "{weekday}, {day} {month}", weekday = weekday_name(date), day = date.day(), month = month_in_date(date))
}

/// "Wednesday, 5 March 2025".
pub fn weekday_with_year(date: Date) -> String {
    tr!(
        ctx: "date",
        "{weekday}, {day} {month} {year}",
        weekday = weekday_name(date),
        day = date.day(),
        month = month_in_date(date),
        year = date.year(),
    )
}

/// "March 2025".
pub fn month(date: Date) -> String {
    let month = match date.month() {
        1 => tr!(ctx: "month and year", "January"),
        2 => tr!(ctx: "month and year", "February"),
        3 => tr!(ctx: "month and year", "March"),
        4 => tr!(ctx: "month and year", "April"),
        5 => tr!(ctx: "month and year", "May"),
        6 => tr!(ctx: "month and year", "June"),
        7 => tr!(ctx: "month and year", "July"),
        8 => tr!(ctx: "month and year", "August"),
        9 => tr!(ctx: "month and year", "September"),
        10 => tr!(ctx: "month and year", "October"),
        11 => tr!(ctx: "month and year", "November"),
        _ => tr!(ctx: "month and year", "December"),
    };
    tr!(ctx: "month and year", "{month} {year}", month, year = date.year())
}

fn weekday_name(date: Date) -> &'static str {
    match date.weekday() {
        Weekday::Monday => tr!(ctx: "date", "Monday"),
        Weekday::Tuesday => tr!(ctx: "date", "Tuesday"),
        Weekday::Wednesday => tr!(ctx: "date", "Wednesday"),
        Weekday::Thursday => tr!(ctx: "date", "Thursday"),
        Weekday::Friday => tr!(ctx: "date", "Friday"),
        Weekday::Saturday => tr!(ctx: "date", "Saturday"),
        Weekday::Sunday => tr!(ctx: "date", "Sunday"),
    }
}

/// The month as it stands next to a day, which some languages inflect.
fn month_in_date(date: Date) -> &'static str {
    match date.month() {
        1 => tr!(ctx: "date", "January"),
        2 => tr!(ctx: "date", "February"),
        3 => tr!(ctx: "date", "March"),
        4 => tr!(ctx: "date", "April"),
        5 => tr!(ctx: "date", "May"),
        6 => tr!(ctx: "date", "June"),
        7 => tr!(ctx: "date", "July"),
        8 => tr!(ctx: "date", "August"),
        9 => tr!(ctx: "date", "September"),
        10 => tr!(ctx: "date", "October"),
        11 => tr!(ctx: "date", "November"),
        _ => tr!(ctx: "date", "December"),
    }
}

fn short_month(date: Date) -> &'static str {
    match date.month() {
        1 => tr!(ctx: "short date", "Jan"),
        2 => tr!(ctx: "short date", "Feb"),
        3 => tr!(ctx: "short date", "Mar"),
        4 => tr!(ctx: "short date", "Apr"),
        5 => tr!(ctx: "short date", "May"),
        6 => tr!(ctx: "short date", "Jun"),
        7 => tr!(ctx: "short date", "Jul"),
        8 => tr!(ctx: "short date", "Aug"),
        9 => tr!(ctx: "short date", "Sep"),
        10 => tr!(ctx: "short date", "Oct"),
        11 => tr!(ctx: "short date", "Nov"),
        _ => tr!(ctx: "short date", "Dec"),
    }
}
