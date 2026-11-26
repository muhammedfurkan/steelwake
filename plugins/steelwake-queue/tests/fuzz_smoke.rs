//! Property-based fuzz smoke for the cron parser and zone lookup (not coverage-guided fuzzing): arbitrary text never panics,
//! errors never echo the expression, and a computed fire time is strictly after the reference instant and matches the fields.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use jiff::Timestamp;
use proptest::prelude::*;
use steelwake_queue::cron::{CronExpr, zone};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn arbitrary_expressions_never_panic_and_errors_do_not_echo(text in "\\PC{0,80}") {
        match CronExpr::parse(&text) {
            Ok(expr) => {
                let utc = zone("UTC").unwrap();
                if let Some(next) = expr.next_after(Timestamp::from_second(1_700_000_000).unwrap(), &utc) {
                    prop_assert!(next > Timestamp::from_second(1_700_000_000).unwrap());
                }
            }
            Err(error) => {
                let shown = format!("{error:?}");
                if text.trim().len() > 6 {
                    prop_assert!(!shown.contains(text.trim()), "the error echoed the expression: {shown}");
                }
            }
        }
    }

    #[test]
    fn structured_expressions_fire_in_the_requested_minute(
        minute in 0u8..60, hour in 0u8..24, after in 1_600_000_000i64..2_000_000_000,
    ) {
        let expr = CronExpr::parse(&format!("{minute} {hour} * * *")).unwrap();
        let utc = zone("UTC").unwrap();
        let after = Timestamp::from_second(after).unwrap();
        let next = expr.next_after(after, &utc).unwrap();
        prop_assert!(next > after);
        prop_assert!(next.as_second() - after.as_second() <= 86_400);
        let local = utc.to_datetime(next);
        prop_assert_eq!((i64::from(local.hour()), i64::from(local.minute())), (i64::from(hour), i64::from(minute)));
    }

    #[test]
    fn arbitrary_zone_names_never_panic(name in "\\PC{0,80}") {
        let _ = zone(&name);
    }
}
