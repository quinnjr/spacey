// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Date` and `Date.prototype` (ES5 15.9).
//!
//! A date holds a time value: milliseconds since 1970-01-01T00:00:00Z as a
//! double, NaN for an invalid date, kept within ±8.64e15 by TimeClip. The
//! day and time arithmetic is ES5 15.9.1's, on a proleptic Gregorian
//! calendar.
//!
//! Local time is UTC shifted by the context's local offset, which is UTC
//! itself unless the embedder sets one with [`Context::set_local_offset`]
//! (the engine has no time-zone database and adds no dependency to read
//! the system's; the old engine was UTC-only too). The current time comes
//! from the system clock unless [`Context::set_clock`] replaces it.
//!
//! The string forms are those of the major browsers of the ES5 era
//! (`Thu Jan 01 1970 00:00:00 GMT+0000` and so on), and `Date.parse`
//! reads them back, besides the ES5 15.9.1.15 format (whose date-only and
//! offset-less forms are UTC, as ES5 says) and a few common legacy forms
//! (`12/25/1995`, `Dec 25, 1995 13:30`).

use std::time::{SystemTime, UNIX_EPOCH};

use crate::machine::builtins::{
    define_constructor, define_hidden, define_method, define_symbol_method, range_error, type_error,
};
use crate::machine::realm::Intrinsic;
use crate::machine::{
    CallArgs, Context, Gc, Hint, JsResult, NativeFn, Object, ObjectKind, Value, WellKnown,
};

const MS_PER_SECOND: f64 = 1000.0;
const MS_PER_MINUTE: f64 = 60_000.0;
const MS_PER_HOUR: f64 = 3_600_000.0;
const MS_PER_DAY: f64 = 86_400_000.0;

const DAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The fields of a date, in the order the setters take them.
const YEAR: usize = 0;
const MONTH: usize = 1;
const DATE: usize = 2;
const HOURS: usize = 3;
const MINUTES: usize = 4;
const SECONDS: usize = 5;
const MILLISECONDS: usize = 6;
/// The day of the week; read-only.
const WEEKDAY: usize = 7;

/// The names of the fields in the `get`/`set` methods, by field index.
const FIELD_NAMES: [&str; 8] = [
    "FullYear",
    "Month",
    "Date",
    "Hours",
    "Minutes",
    "Seconds",
    "Milliseconds",
    "Day",
];

/// The largest offset of local time from UTC `set_local_offset` may give:
/// a day, in minutes.
const MAX_OFFSET_MINUTES: f64 = 24.0 * 60.0;

impl Context {
    /// Sets the clock `Date` reads: `clock` returns the current time in
    /// milliseconds since the epoch, which goes through TimeClip (ES5
    /// 15.9.1.14: whole milliseconds, NaN beyond ±8.64e15 or when not
    /// finite). `None` restores the system clock. Like every callback the
    /// context keeps, it must not hold `Gc` values.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.set_clock(Some(Box::new(|| 86_400_000.0)));
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// let v = cx.scope(|s| {
    ///     let v = s.evaluate("Date.now() + new Date().getTime();", &origin).unwrap();
    ///     s.as_number(v)
    /// });
    /// assert_eq!(v, Some(172_800_000.0));
    /// ```
    pub fn set_clock(&mut self, clock: Option<Box<dyn FnMut() -> f64>>) {
        self.clock = clock;
    }

    /// Sets the local time zone: `offset(t)` is the offset of local time
    /// from UTC in minutes (positive east of Greenwich, daylight saving
    /// included) at the time value `t`. The value is rounded to whole
    /// minutes and clamped to ±24 hours; one that is not finite counts as 0.
    /// `None`, the default, makes local time UTC. Like every callback the
    /// context keeps, it must not hold `Gc` values.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.set_local_offset(Some(Box::new(|_t| 60.0)));
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// let src = "new Date(0).getHours() * 1000 + new Date(0).getTimezoneOffset();";
    /// let v = cx.scope(|s| {
    ///     let v = s.evaluate(src, &origin).unwrap();
    ///     s.as_number(v)
    /// });
    /// assert_eq!(v, Some(1000.0 - 60.0));
    /// ```
    pub fn set_local_offset(&mut self, offset: Option<Box<dyn Fn(f64) -> f64>>) {
        self.local_offset = offset;
    }
}

/// The current time value.
fn now(cx: &mut Context) -> f64 {
    match cx.clock.as_mut() {
        Some(clock) => time_clip(clock()),
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_millis() as f64),
    }
}

/// LocalTZA + DaylightSavingTA(`t`) in milliseconds: 0 without an offset,
/// otherwise the offset rounded to whole minutes and clamped to ±24 hours.
fn offset_ms(cx: &Context, t: f64) -> f64 {
    let minutes = cx.local_offset.as_ref().map_or(0.0, |f| f(t));
    if minutes.is_finite() {
        minutes
            .round()
            .clamp(-MAX_OFFSET_MINUTES, MAX_OFFSET_MINUTES)
            * MS_PER_MINUTE
    } else {
        0.0
    }
}

/// LocalTime(`t`) (ES5 15.9.1.9).
fn local_time(cx: &Context, t: f64) -> f64 {
    if t.is_finite() {
        t + offset_ms(cx, t)
    } else {
        t
    }
}

/// UTC(`t`) (ES5 15.9.1.9): the offset is looked up at the UTC time `t`
/// probably stands for.
fn utc(cx: &Context, t: f64) -> f64 {
    if !t.is_finite() {
        return t;
    }
    let guess = t - offset_ms(cx, t);
    t - offset_ms(cx, guess)
}

fn day(t: f64) -> f64 {
    (t / MS_PER_DAY).floor()
}

fn days_in_year(y: f64) -> f64 {
    if y.rem_euclid(4.0) != 0.0 {
        365.0
    } else if y.rem_euclid(100.0) != 0.0 {
        366.0
    } else if y.rem_euclid(400.0) != 0.0 {
        365.0
    } else {
        366.0
    }
}

fn day_from_year(y: f64) -> f64 {
    365.0 * (y - 1970.0) + ((y - 1969.0) / 4.0).floor() - ((y - 1901.0) / 100.0).floor()
        + ((y - 1601.0) / 400.0).floor()
}

fn year_from_time(t: f64) -> f64 {
    let mut y = (t / (MS_PER_DAY * 365.2425)).floor() + 1970.0;
    while day_from_year(y) * MS_PER_DAY > t {
        y -= 1.0;
    }
    while day_from_year(y + 1.0) * MS_PER_DAY <= t {
        y += 1.0;
    }
    y
}

/// The day of the year on which each month starts.
fn month_starts(leap: bool) -> [f64; 13] {
    let l = if leap { 1.0 } else { 0.0 };
    [
        0.0,
        31.0,
        59.0 + l,
        90.0 + l,
        120.0 + l,
        151.0 + l,
        181.0 + l,
        212.0 + l,
        243.0 + l,
        273.0 + l,
        304.0 + l,
        334.0 + l,
        365.0 + l,
    ]
}

/// The seven fields of the finite time value `t` and its weekday:
/// `[year, month, date, hours, minutes, seconds, ms, weekday]`.
fn fields(t: f64) -> [f64; 8] {
    let year = year_from_time(t);
    let within_year = day(t) - day_from_year(year);
    let starts = month_starts(days_in_year(year) == 366.0);
    let month = (0..12)
        .rfind(|&m| starts[m] <= within_year)
        .expect("a day of the year falls in a month");
    let time = t.rem_euclid(MS_PER_DAY);
    [
        year,
        month as f64,
        within_year - starts[month] + 1.0,
        (time / MS_PER_HOUR).floor(),
        (time / MS_PER_MINUTE).floor() % 60.0,
        (time / MS_PER_SECOND).floor() % 60.0,
        time % MS_PER_SECOND,
        (day(t) + 4.0).rem_euclid(7.0),
    ]
}

/// ToInteger of the number `n` (ES2015 7.1.4): 0 for NaN, else `n`
/// truncated toward zero; the infinities stay.
pub(crate) fn to_integer(n: f64) -> f64 {
    if n.is_nan() { 0.0 } else { n.trunc() }
}

/// MakeTime (ES5 15.9.1.11).
fn make_time(hour: f64, min: f64, sec: f64, ms: f64) -> f64 {
    if !(hour.is_finite() && min.is_finite() && sec.is_finite() && ms.is_finite()) {
        return f64::NAN;
    }
    to_integer(hour) * MS_PER_HOUR
        + to_integer(min) * MS_PER_MINUTE
        + to_integer(sec) * MS_PER_SECOND
        + to_integer(ms)
}

/// MakeDay (ES5 15.9.1.12): months outside 0-11 carry into the year.
fn make_day(year: f64, month: f64, date: f64) -> f64 {
    if !(year.is_finite() && month.is_finite() && date.is_finite()) {
        return f64::NAN;
    }
    let (y, m, dt) = (to_integer(year), to_integer(month), to_integer(date));
    let ym = y + (m / 12.0).floor();
    let mn = m.rem_euclid(12.0);
    let start = day_from_year(ym) + month_starts(days_in_year(ym) == 366.0)[mn as usize];
    let result = start + dt - 1.0;
    if result.is_finite() { result } else { f64::NAN }
}

/// MakeDate (ES5 15.9.1.13).
fn make_date(day: f64, time: f64) -> f64 {
    if !(day.is_finite() && time.is_finite()) {
        return f64::NAN;
    }
    day * MS_PER_DAY + time
}

/// TimeClip (ES5 15.9.1.14), with `-0` made `+0`.
fn time_clip(t: f64) -> f64 {
    if !t.is_finite() || t.abs() > 8.64e15 {
        f64::NAN
    } else {
        t.trunc() + 0.0
    }
}

/// The time value of `fields` (year, month, date, hours, minutes, seconds,
/// ms), not clipped.
fn from_fields(f: &[f64; 7]) -> f64 {
    make_date(
        make_day(f[YEAR], f[MONTH], f[DATE]),
        make_time(f[HOURS], f[MINUTES], f[SECONDS], f[MILLISECONDS]),
    )
}

fn pad2(n: f64) -> String {
    format!("{:02}", n as i64)
}

/// The year as `toString` and `toUTCString` write it: at least four
/// digits, with a `-` before a negative one (`-0001`).
fn year_string(y: f64) -> String {
    if y >= 0.0 {
        format!("{:04}", y as i64)
    } else {
        format!("-{:04}", -y as i64)
    }
}

/// `+0100`-style offset of local time from UTC at `t`.
fn offset_string(cx: &Context, t: f64) -> String {
    let minutes = (offset_ms(cx, t) / MS_PER_MINUTE).round() as i64;
    let sign = if minutes < 0 { '-' } else { '+' };
    let minutes = minutes.abs();
    format!("GMT{sign}{:02}{:02}", minutes / 60, minutes % 60)
}

fn date_part(f: &[f64; 8]) -> String {
    format!(
        "{} {} {} {}",
        DAY_NAMES[f[WEEKDAY] as usize],
        MONTH_NAMES[f[MONTH] as usize],
        pad2(f[DATE]),
        year_string(f[YEAR])
    )
}

fn time_part(f: &[f64; 8]) -> String {
    format!(
        "{}:{}:{}",
        pad2(f[HOURS]),
        pad2(f[MINUTES]),
        pad2(f[SECONDS])
    )
}

/// The string forms of a time value.
#[derive(Clone, Copy)]
enum Form {
    /// `toString`, `toLocaleString`, `Date()`.
    Full,
    /// `toDateString`, `toLocaleDateString`.
    Date,
    /// `toTimeString`, `toLocaleTimeString`.
    Time,
    /// `toUTCString`.
    Utc,
}

fn format(cx: &Context, t: f64, form: Form) -> String {
    if t.is_nan() {
        return "Invalid Date".to_owned();
    }
    if let Form::Utc = form {
        let f = fields(t);
        return format!(
            "{}, {} {} {} {} GMT",
            DAY_NAMES[f[WEEKDAY] as usize],
            pad2(f[DATE]),
            MONTH_NAMES[f[MONTH] as usize],
            year_string(f[YEAR]),
            time_part(&f)
        );
    }
    let f = fields(local_time(cx, t));
    match form {
        Form::Full => format!(
            "{} {} {}",
            date_part(&f),
            time_part(&f),
            offset_string(cx, t)
        ),
        Form::Date => date_part(&f),
        Form::Time => format!("{} {}", time_part(&f), offset_string(cx, t)),
        Form::Utc => unreachable!("handled above"),
    }
}

/// The ES5 15.9.1.15 form of `t` (`toISOString`), or `None` when `t` is
/// NaN.
pub(crate) fn iso_string(t: f64) -> Option<String> {
    if !t.is_finite() {
        return None;
    }
    let f = fields(t);
    let year = if (0.0..=9999.0).contains(&f[YEAR]) {
        format!("{:04}", f[YEAR] as i64)
    } else {
        let sign = if f[YEAR] < 0.0 { '-' } else { '+' };
        format!("{sign}{:06}", f[YEAR].abs() as i64)
    };
    Some(format!(
        "{year}-{}-{}T{}:{}:{}.{:03}Z",
        pad2(f[MONTH] + 1.0),
        pad2(f[DATE]),
        pad2(f[HOURS]),
        pad2(f[MINUTES]),
        pad2(f[SECONDS]),
        f[MILLISECONDS] as i64
    ))
}

/// Reads `count` ASCII digits at `*i`.
fn digits(b: &[u8], i: &mut usize, count: usize) -> Option<f64> {
    let s = b.get(*i..*i + count)?;
    if !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    *i += count;
    Some(s.iter().fold(0.0, |n, d| n * 10.0 + f64::from(d - b'0')))
}

/// The ES5 15.9.1.15 format: `YYYY[-MM[-DD]][THH:mm[:ss[.sss]][Z|±HH:mm]]`,
/// with `±YYYYYY` years. An absent offset is UTC. As browsers do, a space
/// may stand for the `T` (`2020-01-15 12:30:00`).
fn parse_iso(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = 0;
    let year = match b.first()? {
        sign @ (b'+' | b'-') => {
            i = 1;
            let y = digits(b, &mut i, 6)?;
            if *sign == b'-' { -y } else { y }
        }
        _ => digits(b, &mut i, 4)?,
    };
    let (mut month, mut date) = (1.0, 1.0);
    if b.get(i) == Some(&b'-') {
        i += 1;
        month = digits(b, &mut i, 2)?;
        if b.get(i) == Some(&b'-') {
            i += 1;
            date = digits(b, &mut i, 2)?;
        }
    }
    let leap = days_in_year(year) == 366.0;
    let starts = month_starts(leap);
    if !(1.0..=12.0).contains(&month) {
        return None;
    }
    let month_length = starts[month as usize] - starts[month as usize - 1];
    if !(1.0..=month_length).contains(&date) {
        return None;
    }
    let (mut h, mut m, mut sec, mut ms, mut offset) = (0.0, 0.0, 0.0, 0.0, 0.0);
    if b.get(i) == Some(&b'T') || b.get(i) == Some(&b' ') && i + 1 < b.len() {
        i += 1;
        h = digits(b, &mut i, 2)?;
        if b.get(i) != Some(&b':') {
            return None;
        }
        i += 1;
        m = digits(b, &mut i, 2)?;
        if b.get(i) == Some(&b':') {
            i += 1;
            sec = digits(b, &mut i, 2)?;
            if b.get(i) == Some(&b'.') {
                i += 1;
                let start = i;
                while b.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                let frac = format!("{:0<3}", &s[start..(start + 3).min(i)]);
                ms = frac.parse::<f64>().ok()?;
            }
        }
        if h > 24.0 || m > 59.0 || sec > 59.0 || (h == 24.0 && (m, sec, ms) != (0.0, 0.0, 0.0)) {
            return None;
        }
        match b.get(i) {
            Some(b'Z') => i += 1,
            Some(&sign @ (b'+' | b'-')) => {
                i += 1;
                let oh = digits(b, &mut i, 2)?;
                if b.get(i) != Some(&b':') {
                    return None;
                }
                i += 1;
                let om = digits(b, &mut i, 2)?;
                if oh > 23.0 || om > 59.0 {
                    return None;
                }
                offset = (oh * 60.0 + om) * MS_PER_MINUTE;
                if sign == b'-' {
                    offset = -offset;
                }
            }
            _ => {}
        }
    }
    if i != b.len() {
        return None;
    }
    let t = from_fields(&[year, month - 1.0, date, h, m, sec, ms]);
    Some(t - offset)
}

/// One token of a legacy date string.
#[derive(Debug, PartialEq)]
enum Token<'a> {
    Number(f64, usize),
    Word(&'a str),
    Punct(u8),
}

fn tokenize(s: &str) -> Option<Vec<Token<'_>>> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_digit() {
            let start = i;
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            if i - start > 9 {
                return None;
            }
            out.push(Token::Number(s[start..i].parse().ok()?, i - start));
        } else if c.is_ascii_alphabetic() {
            let start = i;
            while b.get(i).is_some_and(u8::is_ascii_alphabetic) {
                i += 1;
            }
            out.push(Token::Word(&s[start..i]));
        } else if c == b'(' {
            // A parenthesised comment, such as a zone name.
            let mut depth = 0;
            while i < b.len() {
                depth += match b[i] {
                    b'(' => 1,
                    b')' => -1,
                    _ => 0,
                };
                i += 1;
                if depth == 0 {
                    break;
                }
            }
        } else if c.is_ascii_whitespace() || c == b',' {
            i += 1;
        } else if matches!(c, b':' | b'/' | b'-' | b'+' | b'.') {
            out.push(Token::Punct(c));
            i += 1;
        } else {
            return None;
        }
    }
    Some(out)
}

/// The legacy forms: what `toString`, `toDateString` and `toUTCString`
/// produce, and the common `M/D/Y`, `Y/M/D` and `Mon D, Y [h:m[:s]]`
/// forms. Without a zone they are local time.
fn parse_legacy(cx: &Context, s: &str) -> Option<f64> {
    let tokens = tokenize(s)?;
    let mut month: Option<f64> = None;
    let mut numbers: Vec<(f64, usize, bool)> = Vec::new();
    let mut time: Option<[f64; 4]> = None;
    let mut offset: Option<f64> = None;
    let mut pm: Option<bool> = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            Token::Word(w) => {
                let lower = w.to_ascii_lowercase();
                let named = |names: &[&str]| {
                    (lower.len() >= 3)
                        .then(|| {
                            names
                                .iter()
                                .position(|n| lower.starts_with(&n.to_ascii_lowercase()))
                        })
                        .flatten()
                };
                if let Some(m) = named(&MONTH_NAMES) {
                    if month.replace(m as f64).is_some() {
                        return None;
                    }
                } else if matches!(lower.as_str(), "gmt" | "utc" | "ut" | "z") {
                    offset.get_or_insert(0.0);
                } else if lower == "am" || lower == "pm" {
                    pm = Some(lower == "pm");
                } else if named(&DAY_NAMES).is_none() {
                    return None;
                }
                i += 1;
            }
            Token::Number(n, len) if matches!(tokens.get(i + 1), Some(Token::Punct(b':'))) => {
                // h:m[:s[.ms]]
                let mut parts = [n, 0.0, 0.0, 0.0];
                i += 2;
                let Some(&Token::Number(m, _)) = tokens.get(i) else {
                    return None;
                };
                parts[1] = m;
                i += 1;
                if tokens.get(i) == Some(&Token::Punct(b':')) {
                    let Some(&Token::Number(sec, _)) = tokens.get(i + 1) else {
                        return None;
                    };
                    parts[2] = sec;
                    i += 2;
                    if tokens.get(i) == Some(&Token::Punct(b'.')) {
                        let Some(&Token::Number(ms, digits)) = tokens.get(i + 1) else {
                            return None;
                        };
                        parts[3] = (ms * 10f64.powi(3 - digits as i32)).floor();
                        i += 2;
                    }
                }
                if len > 2 || time.replace(parts).is_some() {
                    return None;
                }
            }
            Token::Number(n, len) => {
                numbers.push((n, len, false));
                i += 1;
                if tokens.get(i) == Some(&Token::Punct(b'/')) {
                    numbers.last_mut().expect("just pushed").2 = true;
                    i += 1;
                }
            }
            Token::Punct(sign @ (b'+' | b'-')) if offset.is_some() || time.is_some() => {
                // +hhmm or +hh:mm after GMT or a time.
                let Some(&Token::Number(n, len)) = tokens.get(i + 1) else {
                    return None;
                };
                let minutes = if tokens.get(i + 2) == Some(&Token::Punct(b':')) {
                    let Some(&Token::Number(m, _)) = tokens.get(i + 3) else {
                        return None;
                    };
                    i += 4;
                    n * 60.0 + m
                } else {
                    i += 2;
                    if len <= 2 {
                        n * 60.0
                    } else {
                        (n / 100.0).floor() * 60.0 + n % 100.0
                    }
                };
                let minutes = if sign == b'-' { -minutes } else { minutes };
                offset = Some(minutes * MS_PER_MINUTE);
            }
            Token::Punct(b'-') if matches!(tokens.get(i + 1), Some(Token::Number(..))) => {
                // A negative year, as `toString` writes it.
                let Some(&Token::Number(n, len)) = tokens.get(i + 1) else {
                    return None;
                };
                numbers.push((-n, len.max(3), false));
                i += 2;
            }
            Token::Punct(_) => return None,
        }
    }
    // The year is the number with three digits or more, or above 31.
    let ((year, year_digits), month, date) = match (month, numbers.as_slice()) {
        (Some(m), &[(a, la, false), (b, lb, false)]) => {
            if la >= 3 || a > 31.0 {
                ((a, la), m, b)
            } else {
                ((b, lb), m, a)
            }
        }
        (None, &[(a, la, true), (b, _, true), (c, lc, false)]) => {
            if la >= 3 || a > 31.0 {
                ((a, la), b - 1.0, c)
            } else {
                ((c, lc), a - 1.0, b)
            }
        }
        _ => return None,
    };
    // Two-digit years: 00-49 are 2000-2049, 50-99 are 1950-1999.
    let year = match year_digits {
        ..=2 if year < 50.0 => year + 2000.0,
        ..=2 => year + 1900.0,
        _ => year,
    };
    if !(0.0..=11.0).contains(&month) || !(1.0..=31.0).contains(&date) {
        return None;
    }
    let [mut h, min, sec, ms] = time.unwrap_or([0.0; 4]);
    match pm {
        Some(_) if !(1.0..=12.0).contains(&h) => return None,
        Some(true) if h < 12.0 => h += 12.0,
        Some(false) if h == 12.0 => h = 0.0,
        _ => {}
    }
    if h > 24.0 || min > 59.0 || sec > 59.0 {
        return None;
    }
    let local = from_fields(&[year, month, date, h, min, sec, ms]);
    Some(match offset {
        Some(offset) => local - offset,
        None => utc(cx, local),
    })
}

/// `Date.parse` on `s`, clipped; NaN when no format fits.
fn parse(cx: &Context, s: &str) -> f64 {
    let s = s.trim();
    let t = parse_iso(s)
        .or_else(|| parse_legacy(cx, s))
        .unwrap_or(f64::NAN);
    time_clip(t)
}

/// The time value of `args` taken as year, month and the optional date,
/// hours, minutes, seconds and ms (ES5 15.9.3.1 steps 1-8 and 15.9.4.3),
/// all converted in order; a year 0-99 means 1900-1999. A missing month is
/// 0, as ES2017 has it (ES5 made `Date.UTC(2020)` NaN).
fn from_components(cx: &mut Context, args: &[Value]) -> JsResult<f64> {
    let mut f = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    for (i, &v) in args.iter().take(7).enumerate() {
        f[i] = cx.to_number(v)?;
    }
    if !f[YEAR].is_nan() {
        let y = to_integer(f[YEAR]);
        if (0.0..=99.0).contains(&y) {
            f[YEAR] = 1900.0 + y;
        }
    }
    Ok(from_fields(&f))
}

/// Defines `Date`, its functions and the methods of `Date.prototype`.
pub(crate) fn install(cx: &mut Context) {
    let date = define_constructor(
        cx,
        "Date",
        7,
        date_constructor,
        &[],
        Intrinsic::DatePrototype,
        Intrinsic::Date,
    );
    define_method(cx, date, "parse", 1, date_parse);
    define_method(cx, date, "UTC", 7, date_utc);
    define_method(cx, date, "now", 0, date_now);
    let proto = cx.realm.intrinsic(Intrinsic::DatePrototype);
    let methods: [(&str, u32, NativeFn); 13] = [
        ("toString", 0, to_string),
        ("toDateString", 0, to_date_string),
        ("toTimeString", 0, to_time_string),
        ("toLocaleString", 0, to_string),
        ("toLocaleDateString", 0, to_date_string),
        ("toLocaleTimeString", 0, to_time_string),
        ("toUTCString", 0, to_utc_string),
        ("toISOString", 0, to_iso_string),
        ("toJSON", 1, to_json),
        ("valueOf", 0, get_time),
        ("getTime", 0, get_time),
        ("getTimezoneOffset", 0, get_timezone_offset),
        ("setTime", 1, set_time),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
    define_symbol_method(
        cx,
        proto,
        WellKnown::ToPrimitive,
        1,
        to_primitive,
        false,
        true,
    );
    let getters = [
        ("FullYear", YEAR),
        ("Month", MONTH),
        ("Date", DATE),
        ("Day", WEEKDAY),
        ("Hours", HOURS),
        ("Minutes", MINUTES),
        ("Seconds", SECONDS),
        ("Milliseconds", MILLISECONDS),
    ];
    for (name, field) in getters {
        for (prefix, local) in [("get", true), ("getUTC", false)] {
            let slots = [Value::number(field as f64), Value::boolean(local)];
            let f = cx.new_native_method(&format!("{prefix}{name}"), 0, date_get, &slots);
            define_hidden(cx, proto, &format!("{prefix}{name}"), Value::object(f));
        }
    }
    // (name, first field, how many fields it may set)
    let setters = [
        ("Milliseconds", MILLISECONDS, 1),
        ("Seconds", SECONDS, 2),
        ("Minutes", MINUTES, 3),
        ("Hours", HOURS, 4),
        ("Date", DATE, 1),
        ("Month", MONTH, 2),
        ("FullYear", YEAR, 3),
    ];
    for (name, first, count) in setters {
        for (prefix, local) in [("set", true), ("setUTC", false)] {
            let slots = [
                Value::number(first as f64),
                Value::number(f64::from(count)),
                Value::boolean(local),
            ];
            let full = format!("{prefix}{name}");
            let f = cx.new_native_method(&full, count, date_set, &slots);
            define_hidden(cx, proto, &full, Value::object(f));
        }
    }
}

/// A new `Date` object holding `t`.
fn new_date(cx: &mut Context, t: f64) -> Value {
    let proto = Some(cx.realm.intrinsic(Intrinsic::DatePrototype));
    Value::object(cx.heap.alloc(Object::new(proto, ObjectKind::Date(t))))
}

/// The time value of `v` if it is a `Date` object.
fn date_value(v: Value) -> Option<f64> {
    match *v.as_object()?.kind() {
        ObjectKind::Date(t) => Some(t),
        _ => None,
    }
}

/// `Date(...)` returns the current time as a string (ES5 15.9.2.1);
/// `new Date(...)` makes a date (15.9.3).
fn date_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if args.new_target.is_none() {
        let t = now(cx);
        let s = format(cx, t, Form::Full);
        return Ok(cx.new_string(&s));
    }
    let t = match args.args {
        [] => time_clip(now(cx)),
        // A date is copied whole, as ES2015 does (ES5 would go through its
        // string and lose the milliseconds).
        &[v] => match date_value(v) {
            Some(t) => t,
            None => {
                let primitive = cx.to_primitive(v, Hint::Default)?;
                if primitive.is_string() {
                    let s = cx.to_rust_string(primitive)?;
                    parse(cx, &s)
                } else {
                    time_clip(cx.to_number(primitive)?)
                }
            }
        },
        all => {
            let local = from_components(cx, all)?;
            time_clip(utc(cx, local))
        }
    };
    Ok(new_date(cx, t))
}

/// `Date.parse(string)` (ES5 15.9.4.2).
fn date_parse(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let s = cx.to_rust_string(args.get(0))?;
    Ok(Value::number(parse(cx, &s)))
}

/// `Date.UTC(year, month, ...)` (ES5 15.9.4.3).
fn date_utc(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let t = from_components(cx, args.args)?;
    Ok(Value::number(time_clip(t)))
}

/// `Date.now()` (ES5 15.9.4.4).
fn date_now(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
    Ok(Value::number(now(cx)))
}

/// The `Date` object `this` is and its time value; a `TypeError` for
/// anything else.
fn this_date(cx: &mut Context, this: Value, method: &str) -> JsResult<(Gc<Object>, f64)> {
    match (this.as_object(), date_value(this)) {
        (Some(o), Some(t)) => Ok((o, t)),
        _ => Err(type_error(
            cx,
            &format!("Date.prototype.{method} called on an object that is not a Date"),
        )),
    }
}

fn string_method(cx: &mut Context, args: &CallArgs, method: &str, form: Form) -> JsResult<Value> {
    let (_, t) = this_date(cx, args.this, method)?;
    let s = format(cx, t, form);
    Ok(cx.new_string(&s))
}

/// `Date.prototype[@@toPrimitive](hint)` (ES2015 20.3.4.45): `"default"`
/// and `"string"` try `toString` first, `"number"` tries `valueOf` first.
fn to_primitive(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(o) = args.this.as_object() else {
        return Err(type_error(
            cx,
            "Date.prototype[Symbol.toPrimitive] called on non-object",
        ));
    };
    let hint = args.get(0);
    let hint = match hint
        .as_string()
        .map(|h| h.to_rust_string_lossy())
        .as_deref()
    {
        Some("default" | "string") => Hint::String,
        Some("number") => Hint::Number,
        _ => {
            return Err(type_error(
                cx,
                "Invalid hint for Date.prototype[Symbol.toPrimitive]",
            ));
        }
    };
    cx.ordinary_to_primitive(o, hint)
}

/// `Date.prototype.toString()` and `toLocaleString()` (ES5 15.9.5.2, 5).
fn to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    string_method(cx, args, "toString", Form::Full)
}

/// `Date.prototype.toDateString()` and `toLocaleDateString()` (ES5
/// 15.9.5.3, 6).
fn to_date_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    string_method(cx, args, "toDateString", Form::Date)
}

/// `Date.prototype.toTimeString()` and `toLocaleTimeString()` (ES5
/// 15.9.5.4, 7).
fn to_time_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    string_method(cx, args, "toTimeString", Form::Time)
}

/// `Date.prototype.toUTCString()` (ES5 15.9.5.42).
fn to_utc_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    string_method(cx, args, "toUTCString", Form::Utc)
}

/// `Date.prototype.toISOString()` (ES5 15.9.5.43): a `RangeError` for an
/// invalid date.
fn to_iso_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (_, t) = this_date(cx, args.this, "toISOString")?;
    match iso_string(t) {
        Some(s) => Ok(cx.new_string(&s)),
        None => Err(range_error(cx, "Invalid time value")),
    }
}

/// `Date.prototype.toJSON(key)` (ES5 15.9.5.44): generic; `null` for a
/// non-finite time value, otherwise whatever `this.toISOString()` gives.
fn to_json(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = cx.to_object(args.this)?;
        cx.root(Value::object(o));
        let tv = cx.to_primitive(Value::object(o), Hint::Number)?;
        if tv.as_number().is_some_and(|n| !n.is_finite()) {
            return Ok(Value::NULL);
        }
        let key = cx.key("toISOString");
        let to_iso = cx.get(o, key)?;
        if !cx.is_callable(to_iso) {
            return Err(type_error(cx, "toISOString is not a function"));
        }
        cx.call(to_iso, Value::object(o), &[])
    })
}

/// `Date.prototype.getTime()` and `valueOf()` (ES5 15.9.5.8-9).
fn get_time(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (_, t) = this_date(cx, args.this, "getTime")?;
    Ok(Value::number(t))
}

/// `Date.prototype.getTimezoneOffset()` (ES5 15.9.5.26): minutes west of
/// UTC.
fn get_timezone_offset(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (_, t) = this_date(cx, args.this, "getTimezoneOffset")?;
    Ok(Value::number((t - local_time(cx, t)) / MS_PER_MINUTE))
}

/// `Date.prototype.setTime(time)` (ES5 15.9.5.27).
fn set_time(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (o, _) = this_date(cx, args.this, "setTime")?;
    let t = time_clip(cx.to_number(args.get(0))?);
    *o.kind_mut() = ObjectKind::Date(t);
    Ok(Value::number(t))
}

/// The name of the `get`/`set` method for `field`, local or UTC.
fn accessor_name(prefix: &str, field: usize, local: bool) -> String {
    let utc = if local { "" } else { "UTC" };
    format!("{prefix}{utc}{}", FIELD_NAMES[field])
}

/// The `get[UTC]X` methods (ES5 15.9.5.10-25); slot 0 is the field, slot 1
/// whether it is read in local time.
fn date_get(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let field = args.slot(0).as_number().unwrap_or(0.0) as usize;
    let local = args.slot(1) == Value::TRUE;
    let Some(t) = date_value(args.this) else {
        let name = accessor_name("get", field, local);
        return this_date(cx, args.this, &name).map(|_| Value::UNDEFINED);
    };
    if t.is_nan() {
        return Ok(Value::number(f64::NAN));
    }
    let t = if local { local_time(cx, t) } else { t };
    Ok(Value::number(fields(t)[field]))
}

/// The `set[UTC]X` methods (ES5 15.9.5.28-41): slot 0 is the first field
/// set, slot 1 how many fields the method takes, slot 2 whether they are
/// in local time. Every argument is converted, even when the date is
/// invalid; `setFullYear` starts an invalid date from `+0`.
fn date_set(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let first = args.slot(0).as_number().unwrap_or(0.0) as usize;
    let count = args.slot(1).as_number().unwrap_or(1.0) as usize;
    let local = args.slot(2) == Value::TRUE;
    let (o, t) = this_date(cx, args.this, &accessor_name("set", first, local))?;
    let t = if local { local_time(cx, t) } else { t };
    let t = if first == YEAR && t.is_nan() { 0.0 } else { t };
    let given = args.args.len().clamp(1, count);
    let mut values = [0.0; 7];
    for (i, value) in values.iter_mut().enumerate().take(given) {
        *value = cx.to_number(args.get(i))?;
    }
    let result = if t.is_nan() {
        f64::NAN
    } else {
        let all = fields(t);
        let mut f = [all[0], all[1], all[2], all[3], all[4], all[5], all[6]];
        f[first..first + given].copy_from_slice(&values[..given]);
        let date = from_fields(&f);
        time_clip(if local { utc(cx, date) } else { date })
    };
    *o.kind_mut() = ObjectKind::Date(result);
    Ok(Value::number(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::interp::tests::{eval, eval_in, ok};

    fn error_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    #[test]
    fn test_date_day_arithmetic_follows_es5() {
        assert_eq!(fields(0.0), [1970.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 4.0]);
        assert_eq!(make_day(1970.0, 0.0, 1.0), 0.0);
        assert_eq!(make_day(2000.0, 1.0, 29.0), 11016.0);
        assert_eq!(make_day(1969.0, 12.0, 1.0), 0.0);
        assert_eq!(make_day(1971.0, -12.0, 1.0), 0.0);
        assert_eq!(make_day(1970.0, 0.0, 0.0), -1.0);
        assert!(make_day(f64::NAN, 0.0, 1.0).is_nan());
        assert!(make_time(f64::INFINITY, 0.0, 0.0, 0.0).is_nan());
        assert!(make_date(1.0, f64::NAN).is_nan());
        let t = from_fields(&[-1.0, 11.0, 31.0, 23.0, 59.0, 59.0, 999.0]);
        assert_eq!(fields(t)[..7], [-1.0, 11.0, 31.0, 23.0, 59.0, 59.0, 999.0]);
        assert_eq!(fields(-1.0)[..4], [1969.0, 11.0, 31.0, 23.0]);
        assert_eq!(year_from_time(day_from_year(2400.0) * MS_PER_DAY), 2400.0);
        assert_eq!(days_in_year(1900.0), 365.0);
        assert_eq!(days_in_year(2000.0), 366.0);
        assert!(time_clip(8.64e15 + 1.0).is_nan());
        assert_eq!(time_clip(8.64e15), 8.64e15);
        assert!(time_clip(-0.0).is_sign_positive());
        assert_eq!(time_clip(1.7), 1.0);
    }

    #[test]
    fn test_date_constructor_forms() {
        assert_eq!(ok("new Date(0).getTime();"), "0");
        assert_eq!(ok("new Date(1.9).getTime();"), "1");
        assert_eq!(ok("new Date(8.64e15 + 1).getTime();"), "NaN");
        assert_eq!(ok("new Date(NaN).getTime();"), "NaN");
        assert_eq!(ok("new Date(\"1970-01-02\").getTime();"), "86400000");
        assert_eq!(ok("new Date(\"nonsense\").getTime();"), "NaN");
        assert_eq!(ok("new Date(true).getTime();"), "1");
        assert_eq!(
            ok("new Date({valueOf: function () { return 5; }}).getTime();"),
            "5"
        );
        assert_eq!(ok("var d = new Date(1234); new Date(d).getTime();"), "1234");
        // Local time is UTC by default.
        assert_eq!(ok("new Date(2020, 0).getTime();"), "1577836800000");
        assert_eq!(
            ok("new Date(2020, 0, 15, 12, 30, 15, 500).toISOString();"),
            "2020-01-15T12:30:15.500Z"
        );
        assert_eq!(ok("new Date(99, 0).getFullYear();"), "1999");
        assert_eq!(ok("new Date(100, 0).getFullYear();"), "100");
        assert_eq!(ok("new Date(2020, 13, 1).getMonth();"), "1");
        assert_eq!(ok("new Date(2020, 0, 0).getDate();"), "31");
        assert_eq!(ok("new Date(2020, NaN).getTime();"), "NaN");
        assert_eq!(ok("typeof Date();"), "string");
        assert_eq!(ok("typeof new Date();"), "object");
        assert_eq!(
            ok("Object.prototype.toString.call(new Date(0));"),
            "[object Date]"
        );
        assert_eq!(ok("Date.length;"), "7");
        assert_eq!(
            ok("Object.getPrototypeOf(new Date(0)) === Date.prototype;"),
            "true"
        );
        // ES2015 20.3.4: the prototype is an ordinary object, not a Date.
        assert!(eval("Date.prototype.getTime();").is_err());
        assert_eq!(
            ok("Object.prototype.toString.call(Date.prototype);"),
            "[object Object]"
        );
        assert_eq!(ok("new Date(0) + 0;"), "Thu Jan 01 1970 00:00:00 GMT+00000");
        assert_eq!(ok("new Date(5) - 0;"), "5");
        // Arguments convert in order, all of them.
        assert_eq!(
            ok("var log = []; function v(x) { return {valueOf: function () { log.push(x); return x; }}; }
                new Date(v(2000), v(1), v(2), v(3), v(4), v(5), v(6)); log.join();"),
            "2000,1,2,3,4,5,6"
        );
    }

    #[test]
    fn test_date_now_and_clock() {
        let mut cx = Context::new();
        cx.set_clock(Some(Box::new(|| 1000.75)));
        assert_eq!(eval_in(&mut cx, "Date.now();"), Ok("1000".to_owned()));
        assert_eq!(
            eval_in(&mut cx, "new Date().getTime();"),
            Ok("1000".to_owned())
        );
        assert_eq!(
            eval_in(&mut cx, "Date();"),
            Ok("Thu Jan 01 1970 00:00:01 GMT+0000".to_owned())
        );
        cx.set_clock(None);
        assert_eq!(
            eval_in(&mut cx, "Date.now() > 1.6e12;"),
            Ok("true".to_owned())
        );
        assert_eq!(
            eval_in(&mut cx, "Math.abs(new Date() - Date.now()) < 60000;"),
            Ok("true".to_owned())
        );
    }

    #[test]
    fn test_date_utc_and_parse() {
        assert_eq!(ok("Date.UTC(1970, 0, 1);"), "0");
        assert_eq!(ok("Date.UTC(2000, 1, 29, 12, 0, 0, 1);"), "951825600001");
        assert_eq!(ok("Date.UTC(2020);"), "1577836800000");
        assert_eq!(ok("Date.UTC(99, 0);"), "915148800000");
        assert_eq!(ok("Date.UTC();"), "NaN");
        assert_eq!(ok("Date.UTC.length;"), "7");
        assert_eq!(ok("Date.parse(\"1970-01-01T00:00:00.000Z\");"), "0");
        assert_eq!(ok("Date.parse(\"1970-01-01T00:00:00Z\");"), "0");
        assert_eq!(ok("Date.parse(\"1970-01-01T00:00Z\");"), "0");
        assert_eq!(ok("Date.parse(\"1970-01-01T01:00+01:00\");"), "0");
        assert_eq!(ok("Date.parse(\"1970-01-01T00:00-00:30\");"), "1800000");
        assert_eq!(ok("Date.parse(\"1970-01-01T00:00:00.5Z\");"), "500");
        assert_eq!(ok("Date.parse(\"1970-01-01T00:00:00.1234Z\");"), "123");
        assert_eq!(ok("Date.parse(\"1970\");"), "0");
        assert_eq!(ok("Date.parse(\"1970-02\");"), "2678400000");
        assert_eq!(ok("Date.parse(\"1970-01-01T24:00\");"), "86400000");
        assert_eq!(
            ok("Date.parse(\"+002000-01-01T00:00:00Z\");"),
            "946684800000"
        );
        assert_eq!(
            ok("Date.parse(\"-000001-01-01T00:00:00Z\");"),
            "-62198755200000"
        );
        for bad in [
            "1970-13-01",
            "1970-02-30",
            "1970-01-01T25:00",
            "1970-01-01T24:01",
            "1970-01-01T00:60",
            "1970-01-01T00",
            "1970-01-01T00:00:00.",
            "1970-1-1",
            "",
            "abc",
            "1970-01-01T00:00+0100",
            "Foo 1 1970",
        ] {
            assert_eq!(ok(&format!("Date.parse(\"{bad}\");")), "NaN", "{bad}");
        }
        // Leap days.
        assert_eq!(ok("Date.parse(\"2000-02-29\");"), "951782400000");
        assert_eq!(ok("Date.parse(\"1900-02-29\");"), "NaN");
    }

    #[test]
    fn test_date_parse_reads_its_own_strings_and_legacy_forms() {
        let round_trips = "var d = new Date(2001, 8, 9, 1, 46, 40);
            [Date.parse(d.toString()), Date.parse(d.toUTCString()), Date.parse(d.toISOString()),
             Date.parse(d.toLocaleString())].join() === [d.getTime(), d.getTime(), d.getTime(),
             d.getTime()].join() && Date.parse(d.toDateString()) === new Date(2001, 8, 9).getTime();";
        assert_eq!(ok(round_trips), "true");
        assert_eq!(
            ok("var d = new Date(-1e14); Date.parse(d.toString()) === d.getTime();"),
            "true"
        );
        assert_eq!(
            ok("var d = new Date(-1e14); Date.parse(d.toUTCString()) === d.getTime();"),
            "true"
        );
        assert_eq!(ok("Date.parse(\"Thu, 01 Jan 1970 00:00:00 GMT\");"), "0");
        assert_eq!(
            ok("Date.parse(\"Thu Jan 01 1970 01:00:00 GMT+0100\");"),
            "0"
        );
        assert_eq!(
            ok("Date.parse(\"Thu Jan 01 1970 00:00:00 GMT-01:30 (Somewhere)\");"),
            "5400000"
        );
        assert_eq!(
            ok("Date.parse(\"Mon, 25 Dec 1995 13:30:00 GMT\");"),
            "819898200000"
        );
        assert_eq!(
            ok("Date.parse(\"December 25, 1995 1:30 PM UTC\");"),
            "819898200000"
        );
        assert_eq!(
            ok("Date.parse(\"12/25/1995\") === Date.UTC(1995, 11, 25);"),
            "true"
        );
        assert_eq!(
            ok("Date.parse(\"1995/12/25\") === Date.UTC(1995, 11, 25);"),
            "true"
        );
        assert_eq!(
            ok("Date.parse(\"Dec 25 95\") === Date.UTC(1995, 11, 25);"),
            "true"
        );
        assert_eq!(
            ok("Date.parse(\"Dec 25 10\") === Date.UTC(2010, 11, 25);"),
            "true"
        );
        assert_eq!(ok("Date.parse(\"12:00 AM Jan 1 1970 GMT\");"), "0");
        assert_eq!(ok("Date.parse(\"Jan 1 1970 13:00 PM\");"), "NaN");
        assert_eq!(ok("Date.parse(\"Jan Feb 1 1970\");"), "NaN");
        assert_eq!(ok("Date.parse(\"Jan 1 1970 1:2:3.4\");"), "3723400");
        assert_eq!(ok("Date.parse(\"Jan 1 1970 *\");"), "NaN");
        assert_eq!(ok("Date.parse(\"Jan 32 1970\");"), "NaN");
    }

    #[test]
    fn test_date_getters_local_and_utc() {
        let src = "var d = new Date(Date.UTC(2009, 1, 13, 23, 31, 30, 123));
            [d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCDay(), d.getUTCHours(),
             d.getUTCMinutes(), d.getUTCSeconds(), d.getUTCMilliseconds()].join();";
        assert_eq!(ok(src), "2009,1,13,5,23,31,30,123");
        // Local getters are consistent with the local constructor, whatever
        // the zone.
        let src = "var d = new Date(2020, 0, 15, 12, 5, 6, 7);
            [d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(), d.getHours(), d.getMinutes(),
             d.getSeconds(), d.getMilliseconds(), d.getTimezoneOffset()].join();";
        assert_eq!(ok(src), "2020,0,15,3,12,5,6,7,0");
        // The old engine's assertions.
        assert_eq!(ok("new Date(0).getFullYear();"), "1970");
        assert_eq!(ok("new Date(0).getMonth();"), "0");
        assert_eq!(ok("new Date(0).getDay();"), "4");
        assert_eq!(ok("new Date(3600000).getHours();"), "1");
        assert_eq!(ok("new Date(60000).getMinutes();"), "1");
        assert_eq!(ok("new Date(1000).getSeconds();"), "1");
        assert_eq!(ok("new Date(42).getMilliseconds();"), "42");
        // ES5 15.9.1.15: "1000" is the year 1000 (the old engine read
        // milliseconds).
        assert_eq!(ok("Date.parse(\"1000\") === Date.UTC(1000, 0);"), "true");
        assert_eq!(ok("new Date(NaN).getMonth();"), "NaN");
        assert_eq!(ok("new Date(NaN).getTimezoneOffset();"), "NaN");
        assert_eq!(ok("new Date(-1).getUTCFullYear();"), "1969");
        assert_eq!(error_name("Date.prototype.getTime.call({});"), "TypeError");
        assert_eq!(error_name("Date.prototype.getMonth.call(5);"), "TypeError");
        assert_eq!(ok("Date.prototype.getUTCDay.name;"), "getUTCDay");
    }

    #[test]
    fn test_date_local_offset_is_injectable() {
        let mut cx = Context::new();
        // UTC+05:30, like India.
        cx.set_local_offset(Some(Box::new(|_t| 330.0)));
        let run = |cx: &mut Context, src: &str| eval_in(cx, src).unwrap();
        assert_eq!(run(&mut cx, "new Date(0).getHours();"), "5");
        assert_eq!(run(&mut cx, "new Date(0).getMinutes();"), "30");
        assert_eq!(run(&mut cx, "new Date(0).getTimezoneOffset();"), "-330");
        assert_eq!(run(&mut cx, "new Date(1970, 0, 1, 5, 30).getTime();"), "0");
        assert_eq!(
            run(&mut cx, "new Date(0).toString();"),
            "Thu Jan 01 1970 05:30:00 GMT+0530"
        );
        assert_eq!(
            run(&mut cx, "new Date(0).toTimeString();"),
            "05:30:00 GMT+0530"
        );
        assert_eq!(run(&mut cx, "Date.parse(new Date(0).toString());"), "0");
        assert_eq!(run(&mut cx, "Date.parse(\"Jan 1 1970 05:30\");"), "0");
        assert_eq!(run(&mut cx, "Date.parse(\"1970-01-01\");"), "0");
        assert_eq!(
            run(&mut cx, "var d = new Date(0); d.setHours(0); d.getTime();"),
            "-18000000"
        );
        assert_eq!(
            run(
                &mut cx,
                "var d = new Date(0); d.setUTCHours(1); d.getTime();"
            ),
            "3600000"
        );
        // West of Greenwich.
        cx.set_local_offset(Some(Box::new(|_t| -480.0)));
        assert_eq!(
            run(&mut cx, "new Date(0).toString();"),
            "Wed Dec 31 1969 16:00:00 GMT-0800"
        );
        assert_eq!(run(&mut cx, "new Date(0).getDay();"), "3");
        cx.set_local_offset(Some(Box::new(|_t| f64::NAN)));
        assert_eq!(run(&mut cx, "new Date(0).getHours();"), "0");
    }

    #[test]
    fn test_date_local_offset_is_rounded_and_clamped() {
        let mut cx = Context::new();
        let run = |cx: &mut Context, src: &str| eval_in(cx, src).unwrap();
        cx.set_local_offset(Some(Box::new(|_t| 1e300)));
        assert_eq!(run(&mut cx, "new Date(0).getHours();"), "0");
        assert_eq!(run(&mut cx, "new Date(0).getDate();"), "2");
        assert_eq!(run(&mut cx, "new Date(0).getTimezoneOffset();"), "-1440");
        cx.set_local_offset(Some(Box::new(|_t| -1e300)));
        assert_eq!(run(&mut cx, "new Date(0).getTimezoneOffset();"), "1440");
        cx.set_local_offset(Some(Box::new(|_t| 59.6)));
        assert_eq!(run(&mut cx, "new Date(0).getTimezoneOffset();"), "-60");
        assert_eq!(run(&mut cx, "new Date(0).getSeconds();"), "0");
    }

    #[test]
    fn test_date_clock_goes_through_time_clip() {
        let mut cx = Context::new();
        cx.set_clock(Some(Box::new(|| 1e300)));
        assert_eq!(eval_in(&mut cx, "Date.now();"), Ok("NaN".to_owned()));
        assert_eq!(eval_in(&mut cx, "Date();"), Ok("Invalid Date".to_owned()));
        cx.set_clock(Some(Box::new(|| f64::INFINITY)));
        assert_eq!(
            eval_in(&mut cx, "new Date().getTime();"),
            Ok("NaN".to_owned())
        );
        cx.set_clock(Some(Box::new(|| -1.5)));
        assert_eq!(eval_in(&mut cx, "Date.now();"), Ok("-1".to_owned()));
    }

    #[test]
    fn test_date_setters() {
        let set = |call: &str| {
            ok(&format!(
                "var d = new Date(Date.UTC(2000, 0, 31)); var r = d.{call}; r === d.getTime() ? d.toISOString() : 'mismatch';"
            ))
        };
        assert_eq!(set("setUTCMilliseconds(5)"), "2000-01-31T00:00:00.005Z");
        assert_eq!(set("setUTCSeconds(61, 1)"), "2000-01-31T00:01:01.001Z");
        assert_eq!(set("setUTCMinutes(1, 2, 3)"), "2000-01-31T00:01:02.003Z");
        assert_eq!(set("setUTCHours(-1)"), "2000-01-30T23:00:00.000Z");
        assert_eq!(set("setUTCHours(1, 2, 3, 4)"), "2000-01-31T01:02:03.004Z");
        assert_eq!(set("setUTCDate(0)"), "1999-12-31T00:00:00.000Z");
        assert_eq!(set("setUTCMonth(1)"), "2000-03-02T00:00:00.000Z");
        assert_eq!(set("setUTCMonth(1, 1)"), "2000-02-01T00:00:00.000Z");
        assert_eq!(
            set("setUTCFullYear(2001, 1, 28)"),
            "2001-02-28T00:00:00.000Z"
        );
        assert_eq!(set("setMilliseconds(5)"), "2000-01-31T00:00:00.005Z");
        assert_eq!(set("setSeconds(1)"), "2000-01-31T00:00:01.000Z");
        assert_eq!(set("setMinutes(1)"), "2000-01-31T00:01:00.000Z");
        assert_eq!(set("setHours(25)"), "2000-02-01T01:00:00.000Z");
        assert_eq!(set("setDate(1)"), "2000-01-01T00:00:00.000Z");
        assert_eq!(set("setMonth(11)"), "2000-12-31T00:00:00.000Z");
        assert_eq!(set("setFullYear(1999)"), "1999-01-31T00:00:00.000Z");
        assert_eq!(set("setTime(86400000)"), "1970-01-02T00:00:00.000Z");
        assert_eq!(ok("new Date(0).setMonth();"), "NaN");
        assert_eq!(ok("var d = new Date(0); d.setTime(); d.getTime();"), "NaN");
        // An invalid date stays invalid, except for setFullYear.
        assert_eq!(ok("new Date(NaN).setHours(1);"), "NaN");
        assert_eq!(ok("new Date(NaN).setUTCFullYear(1970);"), "0");
        assert_eq!(
            ok(
                "var log = []; new Date(NaN).setMinutes({valueOf: function () { log.push(1); return 1; }}); log.length;"
            ),
            "1"
        );
        assert_eq!(ok("new Date(0).setUTCFullYear(275761);"), "NaN");
        assert_eq!(
            ok("Date.prototype.setUTCHours.length + Date.prototype.setMonth.length;"),
            "6"
        );
        assert_eq!(
            error_name("Date.prototype.setTime.call({}, 1);"),
            "TypeError"
        );
    }

    #[test]
    fn test_date_string_forms() {
        assert_eq!(
            ok("new Date(0).toString();"),
            "Thu Jan 01 1970 00:00:00 GMT+0000"
        );
        assert_eq!(ok("new Date(0).toDateString();"), "Thu Jan 01 1970");
        assert_eq!(ok("new Date(0).toTimeString();"), "00:00:00 GMT+0000");
        assert_eq!(
            ok("new Date(0).toUTCString();"),
            "Thu, 01 Jan 1970 00:00:00 GMT"
        );
        assert_eq!(
            ok("new Date(0).toLocaleString();"),
            "Thu Jan 01 1970 00:00:00 GMT+0000"
        );
        assert_eq!(ok("new Date(0).toLocaleDateString();"), "Thu Jan 01 1970");
        assert_eq!(ok("new Date(0).toLocaleTimeString();"), "00:00:00 GMT+0000");
        assert_eq!(ok("new Date(0).toISOString();"), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            ok("new Date(-1).toISOString();"),
            "1969-12-31T23:59:59.999Z"
        );
        assert_eq!(
            ok("new Date(8.64e15).toISOString();"),
            "+275760-09-13T00:00:00.000Z"
        );
        assert_eq!(
            ok("new Date(-8.64e15).toISOString();"),
            "-271821-04-20T00:00:00.000Z"
        );
        assert_eq!(
            ok("new Date(-8.64e15).toString();"),
            "Tue Apr 20 -271821 00:00:00 GMT+0000"
        );
        assert_eq!(ok("String(new Date(NaN));"), "Invalid Date");
        assert_eq!(ok("new Date(NaN).toUTCString();"), "Invalid Date");
        assert_eq!(error_name("new Date(NaN).toISOString();"), "RangeError");
        assert_eq!(error_name("Date.prototype.toString.call(1);"), "TypeError");
    }

    #[test]
    fn test_date_negative_years_print_signed_and_round_trip() {
        let src = "var d = new Date(Date.UTC(-1, 0, 1)); d.getUTCFullYear();";
        assert_eq!(ok(src), "-1");
        assert_eq!(
            ok("new Date(Date.UTC(-1, 0, 1)).toUTCString();"),
            "Fri, 01 Jan -0001 00:00:00 GMT"
        );
        assert_eq!(
            ok("new Date(Date.UTC(-1, 0, 1)).toString();"),
            "Fri Jan 01 -0001 00:00:00 GMT+0000"
        );
        assert_eq!(
            ok("new Date(Date.UTC(-12345, 5, 1)).toDateString();"),
            "Tue Jun 01 -12345"
        );
        for form in ["toString", "toUTCString", "toDateString"] {
            let src = format!(
                "var d = new Date(Date.UTC(-1, 6, 4)); Date.parse(d.{form}()) === d.getTime();"
            );
            assert_eq!(ok(&src), "true", "{form}");
        }
        assert_eq!(
            ok(
                "var d = new Date(Date.UTC(-12345, 5, 1)); Date.parse(d.toString()) === d.getTime();"
            ),
            "true"
        );
    }

    #[test]
    fn test_date_parse_accepts_a_space_for_t() {
        assert_eq!(
            ok("Date.parse(\"2020-01-15 12:30:00\") === Date.parse(\"2020-01-15T12:30:00\");"),
            "true"
        );
        assert_eq!(ok("Date.parse(\"2020-01-15 12:30:00\");"), "1579091400000");
        assert_eq!(ok("Date.parse(\"2020-01-15 12:30\");"), "1579091400000");
        assert_eq!(ok("Date.parse(\"2020-01-15 nonsense\");"), "NaN");
    }

    #[test]
    fn test_date_type_errors_name_the_method() {
        let message = |src: &str| eval(src).expect_err(src);
        assert_eq!(
            message("Date.prototype.getHours.call({});"),
            "TypeError: Date.prototype.getHours called on an object that is not a Date"
        );
        assert_eq!(
            message("Date.prototype.getUTCDay.call(1);"),
            "TypeError: Date.prototype.getUTCDay called on an object that is not a Date"
        );
        assert_eq!(
            message("Date.prototype.setUTCMonth.call({}, 1);"),
            "TypeError: Date.prototype.setUTCMonth called on an object that is not a Date"
        );
        assert_eq!(
            message("Date.prototype.setFullYear.call({}, 1);"),
            "TypeError: Date.prototype.setFullYear called on an object that is not a Date"
        );
    }

    #[test]
    fn test_date_to_json() {
        assert_eq!(ok("new Date(0).toJSON();"), "1970-01-01T00:00:00.000Z");
        assert_eq!(ok("new Date(NaN).toJSON();"), "null");
        assert_eq!(
            ok(
                "Date.prototype.toJSON.call({valueOf: function () { return 1; },
                toISOString: function () { return \"iso\"; }});"
            ),
            "iso"
        );
        assert_eq!(
            ok("Date.prototype.toJSON.call({valueOf: function () { return Infinity; }});"),
            "null"
        );
        assert_eq!(
            error_name("Date.prototype.toJSON.call({valueOf: function () { return 1; }});"),
            "TypeError"
        );
        assert_eq!(error_name("Date.prototype.toJSON.call(null);"), "TypeError");
    }
}
