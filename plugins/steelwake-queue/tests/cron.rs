//! Cron parsing and DST behaviour, pinned with fixtures for several zones. Pure: no database.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use jiff::Timestamp;
use steelwake_queue::cron::{CronExpr, zone};

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn next(expr: &str, tz: &str, after: &str) -> String {
    CronExpr::parse(expr)
        .unwrap()
        .next_after(ts(after), &zone(tz).unwrap())
        .map(|t| t.to_string())
        .unwrap_or_else(|| "none".to_owned())
}

/// The first `n` fire times after `after`.
fn series(expr: &str, tz: &str, after: &str, n: usize) -> Vec<String> {
    let expr = CronExpr::parse(expr).unwrap();
    let zone = zone(tz).unwrap();
    let mut cursor = ts(after);
    let mut out = Vec::new();
    for _ in 0..n {
        let Some(t) = expr.next_after(cursor, &zone) else {
            break;
        };
        out.push(t.to_string());
        cursor = t;
    }
    out
}

#[test]
fn spring_forward_gap_fires_once_after_the_gap() {
    // 2024-03-10 02:30 does not exist in New York (02:00 EST jumps to 03:00 EDT).
    assert_eq!(
        series("30 2 * * *", "America/New_York", "2024-03-09T12:00:00Z", 3),
        [
            "2024-03-10T07:30:00Z",
            "2024-03-11T06:30:00Z",
            "2024-03-12T06:30:00Z"
        ],
        "gap day: 03:30 EDT = 07:30Z, exactly once; the following days are the normal 02:30 EDT"
    );
}

#[test]
fn fall_back_fold_fires_once_at_the_first_occurrence() {
    // 2024-11-03 01:30 happens twice in New York (05:30Z EDT, then 06:30Z EST).
    assert_eq!(
        series("30 1 * * *", "America/New_York", "2024-11-02T12:00:00Z", 3),
        [
            "2024-11-03T05:30:00Z",
            "2024-11-04T06:30:00Z",
            "2024-11-05T06:30:00Z"
        ],
        "fold day fires at the first 01:30 only; the repeated 06:30Z of the same day is not used"
    );
}

#[test]
fn an_hourly_schedule_loses_the_repeated_hour() {
    assert_eq!(
        series("0 * * * *", "America/New_York", "2024-11-03T03:30:00Z", 4),
        [
            "2024-11-03T04:00:00Z",
            "2024-11-03T05:00:00Z",
            "2024-11-03T07:00:00Z",
            "2024-11-03T08:00:00Z"
        ],
        "01:00 EST (06:00Z) is the repeated hour and is skipped by design (documented)"
    );
}

#[test]
fn a_gap_with_several_local_times_never_goes_backwards() {
    // 02:00 and 02:30 both resolve into the gap (03:00 and 03:30 EDT); 03:00 and 03:30 exist too.
    let fires = series(
        "0,30 2,3 * * *",
        "America/New_York",
        "2024-03-10T00:00:00Z",
        4,
    );
    assert_eq!(
        fires,
        [
            "2024-03-10T07:00:00Z",
            "2024-03-10T07:30:00Z",
            "2024-03-11T06:00:00Z",
            "2024-03-11T06:30:00Z"
        ]
    );
    let mut sorted = fires.clone();
    sorted.sort();
    assert_eq!(fires, sorted, "strictly increasing");
}

#[test]
fn europe_london_spring_gap() {
    // 2024-03-31 01:30 does not exist (01:00 GMT jumps to 02:00 BST); fires at 02:30 BST = 01:30Z.
    assert_eq!(
        next("30 1 * * *", "Europe/London", "2024-03-30T12:00:00Z"),
        "2024-03-31T01:30:00Z"
    );
    assert_eq!(
        next("30 1 * * *", "Europe/London", "2024-03-31T01:30:00Z"),
        "2024-04-01T00:30:00Z"
    );
}

#[test]
fn europe_istanbul_has_no_dst() {
    // Permanent UTC+3 since 2016: 09:00 local is 06:00Z in both summer and winter.
    assert_eq!(
        next("0 9 * * *", "Europe/Istanbul", "2024-03-30T12:00:00Z"),
        "2024-03-31T06:00:00Z"
    );
    assert_eq!(
        next("0 9 * * *", "Europe/Istanbul", "2024-10-26T12:00:00Z"),
        "2024-10-27T06:00:00Z"
    );
    assert_eq!(
        next("0 9 * * *", "Europe/Istanbul", "2024-12-31T12:00:00Z"),
        "2025-01-01T06:00:00Z"
    );
}

#[test]
fn lord_howe_half_hour_dst() {
    // DST ends 2024-04-07: +11:00 → +10:30. 12:00 local is 01:00Z on 04-06 and 01:30Z on 04-07.
    assert_eq!(
        series(
            "0 12 * * *",
            "Australia/Lord_Howe",
            "2024-04-05T00:00:00Z",
            3
        ),
        [
            "2024-04-05T01:00:00Z",
            "2024-04-06T01:00:00Z",
            "2024-04-07T01:30:00Z"
        ]
    );
}

#[test]
fn kolkata_half_hour_offset() {
    assert_eq!(
        next("30 9 * * *", "Asia/Kolkata", "2024-06-01T00:00:00Z"),
        "2024-06-01T04:00:00Z"
    );
}

#[test]
fn leap_day_and_month_end() {
    assert_eq!(
        next("0 0 29 2 *", "UTC", "2024-03-01T00:00:00Z"),
        "2028-02-29T00:00:00Z"
    );
    assert_eq!(
        next("0 0 29 2 *", "UTC", "2024-02-29T00:00:00Z"),
        "2028-02-29T00:00:00Z",
        "strictly after"
    );
    assert_eq!(
        next("0 0 31 * *", "UTC", "2024-04-01T00:00:00Z"),
        "2024-05-31T00:00:00Z"
    );
    assert_eq!(
        next("0 0 30 2 *", "UTC", "2024-01-01T00:00:00Z"),
        "none",
        "February 30th never exists"
    );
}

#[test]
fn day_of_month_or_day_of_week_when_both_are_restricted() {
    // 2024-09: the 13th is a Friday; September 1st is a Sunday.
    assert_eq!(
        series("0 0 13 * 5", "UTC", "2024-09-01T00:00:00Z", 6),
        [
            "2024-09-06T00:00:00Z",
            "2024-09-13T00:00:00Z",
            "2024-09-20T00:00:00Z",
            "2024-09-27T00:00:00Z",
            "2024-10-04T00:00:00Z",
            "2024-10-11T00:00:00Z"
        ]
    );
    assert_eq!(
        next("0 0 13 * 5", "UTC", "2024-10-11T00:00:00Z"),
        "2024-10-13T00:00:00Z",
        "the 13th on a Sunday still matches"
    );
    // A `*` in either field means "and": only Fridays.
    assert_eq!(
        next("0 0 * * 5", "UTC", "2024-09-01T00:00:00Z"),
        "2024-09-06T00:00:00Z"
    );
}

#[test]
fn steps_ranges_lists_and_names() {
    assert_eq!(
        series("*/15 * * * *", "UTC", "2024-01-01T12:00:00Z", 3),
        [
            "2024-01-01T12:15:00Z",
            "2024-01-01T12:30:00Z",
            "2024-01-01T12:45:00Z"
        ]
    );
    assert_eq!(
        series("0 9-17/4 * * mon-fri", "UTC", "2024-01-05T10:00:00Z", 4),
        [
            "2024-01-05T13:00:00Z",
            "2024-01-05T17:00:00Z",
            "2024-01-08T09:00:00Z",
            "2024-01-08T13:00:00Z"
        ],
        "2024-01-05 is a Friday, 01-06/07 the weekend"
    );
    assert_eq!(
        next("0 0 1 JAN,jul *", "UTC", "2024-02-01T00:00:00Z"),
        "2024-07-01T00:00:00Z",
        "names are case-insensitive"
    );
    assert_eq!(
        next("0 0 * * 7", "UTC", "2024-01-01T00:00:00Z"),
        "2024-01-07T00:00:00Z",
        "7 is Sunday"
    );
    assert_eq!(
        next("0 0 * * 0", "UTC", "2024-01-01T00:00:00Z"),
        "2024-01-07T00:00:00Z",
        "0 is Sunday"
    );
}

#[test]
fn invalid_expressions_are_rejected_with_the_field_named() {
    for (expression, field) in [
        ("", "expression"),
        ("* * * *", "expression"),
        ("* * * * * *", "expression"),
        ("@daily", "expression"),
        ("60 * * * *", "minute"),
        ("* 24 * * *", "hour"),
        ("* * 0 * *", "day_of_month"),
        ("* * 32 * *", "day_of_month"),
        ("* * * 13 *", "month"),
        ("* * * 0 *", "month"),
        ("* * * * 8", "day_of_week"),
        ("5-1 * * * *", "minute"),
        ("*/0 * * * *", "minute"),
        ("a * * * *", "minute"),
        ("1,,2 * * * *", "minute"),
        ("* * * foo *", "month"),
    ] {
        let error = CronExpr::parse(expression).expect_err(expression);
        assert_eq!(error.code(), "SWK-E004", "{expression}");
        assert!(
            format!("{:?}", error.issues()).contains(&format!("cron.{field}")),
            "{expression:?} should name cron.{field}, got {:?}",
            error.issues()
        );
    }
}

#[test]
fn a_time_zone_must_be_explicit_and_known() {
    for bad in ["", "Not/AZone", "Europe/Istanbull", "local", "Local"] {
        let error = zone(bad).expect_err(bad);
        assert_eq!(error.code(), "SWK-E004", "{bad:?}");
    }
    for good in [
        "UTC",
        "Europe/Istanbul",
        "America/New_York",
        "Australia/Lord_Howe",
    ] {
        zone(good).expect(good);
    }
}

#[test]
fn the_expression_is_normalised() {
    assert_eq!(
        CronExpr::parse("  0   9 *  * 1 ").unwrap().as_str(),
        "0 9 * * 1"
    );
}
