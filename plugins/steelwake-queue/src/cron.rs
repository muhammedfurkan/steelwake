//! Five-field cron expressions evaluated in an explicit IANA time zone, with a documented DST policy.
//!
//! Fields: `minute hour day-of-month month day-of-week` (no seconds, no `@daily`-style macros, no `?`, `L`, `W`, `#`).
//! Each field is a comma list of `*`, `n`, `a-b`, optionally with `/step`; months and weekdays accept three-letter names;
//! day-of-week is `0–7` (both `0` and `7` are Sunday). As in Vixie cron, when **both** day-of-month and day-of-week are
//! restricted a day matches if **either** matches.
//!
//! # Daylight-saving time
//! An expression names *local wall-clock times* and each matching local time fires **at most once**:
//! * **Gap** (spring forward; the local time does not exist, e.g. 02:30 on 2024-03-10 in New York): it fires once, at the
//!   instant the clock would have shown it had the transition not happened, i.e. 03:30 local on that day.
//! * **Fold** (fall back; the local time happens twice, e.g. 01:30 on 2024-11-03 in New York): it fires once, at its **first**
//!   occurrence. A schedule that is meant to run in *both* repetitions of an hour (for example `0 * * * *`) therefore loses
//!   the repeated hour; use a UTC schedule for interval-style jobs.
//! * Zones without DST (UTC, `Europe/Istanbul`, `Asia/Kolkata`) have neither case.
//!
//! Both rules are jiff's "compatible" disambiguation; the fixtures in `tests/cron.rs` pin them for several zones.

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use steelwake_core::{AppError, FieldIssue, Result, codes};

/// Longest search, in days, for the next fire time (covers a Feb 29 schedule across a non-leap century gap such as 2096→2104).
const MAX_SEARCH_DAYS: i32 = 366 * 9;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Field {
    values: Vec<u8>,
    /// Whether the field began with `*` (matters for the day-of-month / day-of-week rule).
    star: bool,
}

/// A parsed cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    minutes: Field,
    hours: Field,
    days: Field,
    months: Field,
    weekdays: Field,
    source: String,
}

fn name_value(token: &str, names: &[&str], offset: u8) -> Option<u8> {
    let lower = token.to_ascii_lowercase();
    names
        .iter()
        .position(|n| *n == lower)
        .map(|i| u8::try_from(i).unwrap_or(0) + offset)
}

const MONTHS: &[&str] = &[
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: &[&str] = &["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

fn parse_field(
    text: &str,
    min: u8,
    max: u8,
    names: &[&str],
    names_offset: u8,
) -> std::result::Result<Field, &'static str> {
    let number = |token: &str| -> std::result::Result<u8, &'static str> {
        if let Some(v) = name_value(token, names, names_offset) {
            return Ok(v);
        }
        if token.is_empty() || token.len() > 3 || !token.bytes().all(|b| b.is_ascii_digit()) {
            return Err("not a number");
        }
        token.parse::<u8>().map_err(|_| "not a number")
    };
    let mut values = Vec::new();
    for item in text.split(',') {
        let (range, step) = match item.split_once('/') {
            Some((range, step)) => (range, Some(step)),
            None => (item, None),
        };
        let step = match step {
            None => 1u8,
            Some(s) => match s.parse::<u8>() {
                Ok(0) | Err(_) => return Err("the step must be a positive number"),
                Ok(n) => n,
            },
        };
        let (lo, hi) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (number(a)?, number(b)?)
        } else {
            let n = number(range)?;
            (n, if step > 1 { max } else { n })
        };
        if lo < min || hi > max || lo > hi {
            return Err("a value is out of range");
        }
        let mut v = lo;
        loop {
            values.push(v);
            match v.checked_add(step) {
                Some(next) if next <= hi => v = next,
                _ => break,
            }
        }
    }
    values.sort_unstable();
    values.dedup();
    Ok(Field {
        values,
        star: text.starts_with('*'),
    })
}

impl CronExpr {
    /// Parses `expression`.
    ///
    /// # Errors
    /// `SWK-E004` naming the field that is wrong (the expression itself is not echoed).
    pub fn parse(expression: &str) -> Result<Self> {
        let invalid = |field: &str, why: &'static str| {
            AppError::from_code(&codes::INVALID_CONFIG, "The cron expression is invalid.")
                .with_issue(FieldIssue::new(format!("cron.{field}"), "invalid", why))
        };
        let parts: Vec<&str> = expression.split_whitespace().collect();
        if parts.len() != 5 || expression.len() > 200 {
            return Err(invalid(
                "expression",
                "must have exactly five fields: minute hour day-of-month month day-of-week",
            ));
        }
        let minutes = parse_field(parts[0], 0, 59, &[], 0).map_err(|w| invalid("minute", w))?;
        let hours = parse_field(parts[1], 0, 23, &[], 0).map_err(|w| invalid("hour", w))?;
        let days = parse_field(parts[2], 1, 31, &[], 0).map_err(|w| invalid("day_of_month", w))?;
        let months = parse_field(parts[3], 1, 12, MONTHS, 1).map_err(|w| invalid("month", w))?;
        let mut weekdays =
            parse_field(parts[4], 0, 7, WEEKDAYS, 0).map_err(|w| invalid("day_of_week", w))?;
        // 7 is Sunday too.
        for v in &mut weekdays.values {
            if *v == 7 {
                *v = 0;
            }
        }
        weekdays.values.sort_unstable();
        weekdays.values.dedup();
        Ok(Self {
            minutes,
            hours,
            days,
            months,
            weekdays,
            source: parts.join(" "),
        })
    }

    /// The expression, normalised to single spaces.
    pub fn as_str(&self) -> &str {
        &self.source
    }

    fn day_matches(&self, date: Date) -> bool {
        let month = u8::try_from(date.month()).unwrap_or(0);
        if !self.months.values.contains(&month) {
            return false;
        }
        let dom = u8::try_from(date.day()).unwrap_or(0);
        let dow = u8::try_from(date.weekday().to_sunday_zero_offset()).unwrap_or(0);
        let dom_ok = self.days.values.contains(&dom);
        let dow_ok = self.weekdays.values.contains(&dow);
        if !self.days.star && !self.weekdays.star {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }

    /// The first fire time strictly after `after`, in `zone`, or `None` if there is none within nine years.
    pub fn next_after(&self, after: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
        let start = zone.to_datetime(after).date();
        for offset in 0..=MAX_SEARCH_DAYS {
            let Ok(date) = start.checked_add(Span::new().days(offset)) else {
                return None;
            };
            if !self.day_matches(date) {
                continue;
            }
            // Inside a DST gap two local times can map to the same or to swapped instants, so take the earliest instant of the
            // day that is after `after` instead of trusting the iteration order.
            let mut best: Option<Timestamp> = None;
            for &hour in &self.hours.values {
                for &minute in &self.minutes.values {
                    let local: DateTime =
                        date.at(i8::try_from(hour).ok()?, i8::try_from(minute).ok()?, 0, 0);
                    // "Compatible" disambiguation: a gap resolves to the instant after it, a fold to its first occurrence.
                    let Ok(instant) = zone.to_timestamp(local) else {
                        continue;
                    };
                    if instant > after && best.is_none_or(|b| instant < b) {
                        best = Some(instant);
                    }
                }
            }
            if best.is_some() {
                return best;
            }
        }
        None
    }
}

/// Resolves an IANA zone name (`Europe/Istanbul`); there is deliberately no default and no "local" zone.
///
/// # Errors
/// `SWK-E004` for an unknown or empty name.
pub fn zone(name: &str) -> Result<TimeZone> {
    if name.is_empty() || name.len() > 64 {
        return Err(
            AppError::from_code(&codes::INVALID_CONFIG, "The time zone is invalid.").with_issue(
                FieldIssue::new(
                    "schedule.timezone",
                    "invalid",
                    "an explicit IANA time zone name is required",
                ),
            ),
        );
    }
    TimeZone::get(name).map_err(|_| {
        AppError::from_code(&codes::INVALID_CONFIG, "The time zone is invalid.").with_issue(
            FieldIssue::new(
                "schedule.timezone",
                "invalid",
                "is not a known IANA time zone",
            ),
        )
    })
}
