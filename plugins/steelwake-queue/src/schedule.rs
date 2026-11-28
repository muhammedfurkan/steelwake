//! The cron scheduler: turns fire times into queue jobs, idempotently.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::Value;
use steelwake_core::{AppError, FieldIssue, Result};
use tokio_util::sync::CancellationToken;

use crate::cron::{CronExpr, zone};
use crate::store::invalid;
use crate::{EnqueueOptions, Queue, valid_queue_name};

/// Most fire times one `tick` enqueues per schedule; a longer gap (a long outage) is cut off at this many and logged.
const MAX_FIRES_PER_TICK: usize = 1000;

/// Longest `max_age` a [`MissedPolicy::CatchUpLatest`] may look back (7 days). A longer look-back only makes the startup walk
/// slower: the schedule exists to catch up after a restart, not to replay history.
pub const MAX_CATCH_UP_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// Most fire times the catch-up walk at startup steps through per schedule (a per-minute schedule over
/// [`MAX_CATCH_UP_AGE`] needs 10 080). Past it the catch-up is skipped and logged rather than blocking startup.
const MAX_CATCH_UP_STEPS: usize = 20_000;

/// What to do about fire times that passed while the scheduler was not running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MissedPolicy {
    /// Ignore them: only fire times after the scheduler started are enqueued. The default.
    #[default]
    Skip,
    /// Enqueue the **latest** missed fire time of each schedule if it is at most `max_age` old (once, not every missed one).
    CatchUpLatest {
        /// How far back a missed fire time is still worth running (at most [`MAX_CATCH_UP_AGE`], 7 days).
        max_age: Duration,
    },
}

/// One recurring job.
#[derive(Debug, Clone)]
pub struct Schedule {
    /// Unique name (`a-z`, `0-9`, `_`, `-`, 1–64): part of the idempotency key of every fire.
    pub name: String,
    /// Five-field cron expression (see [`crate::cron`]).
    pub cron: String,
    /// IANA zone the expression is evaluated in, e.g. `Europe/Istanbul`. Required: there is no default and no "local" zone.
    pub timezone: String,
    /// Queue that receives the jobs.
    pub queue: String,
    /// Payload of every job.
    pub payload: Value,
    /// Attempt budget of the jobs (default: the queue's).
    pub max_attempts: Option<u32>,
    /// Missed fire times.
    pub missed: MissedPolicy,
}

impl Schedule {
    /// A schedule with an empty-object payload, [`MissedPolicy::Skip`] and the queue's attempt budget.
    pub fn new(
        name: impl Into<String>,
        cron: impl Into<String>,
        timezone: impl Into<String>,
        queue: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            cron: cron.into(),
            timezone: timezone.into(),
            queue: queue.into(),
            payload: Value::Object(serde_json::Map::new()),
            max_attempts: None,
            missed: MissedPolicy::Skip,
        }
    }

    pub(crate) fn validate(&self) -> Result<(CronExpr, TimeZone)> {
        let name_ok = !self.name.is_empty()
            && self.name.len() <= 64
            && self
                .name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
        if !name_ok || !valid_queue_name(&self.queue) {
            let mut error = invalid("The schedule is invalid.");
            if !name_ok {
                error = error.with_issue(FieldIssue::new(
                    "schedule.name",
                    "invalid",
                    "must be 1-64 characters of a-z, 0-9, '_' and '-'",
                ));
            }
            if !valid_queue_name(&self.queue) {
                error = error.with_issue(FieldIssue::new(
                    "schedule.queue",
                    "invalid",
                    "must be a valid queue name",
                ));
            }
            return Err(error);
        }
        if let MissedPolicy::CatchUpLatest { max_age } = self.missed {
            if max_age > MAX_CATCH_UP_AGE {
                return Err(
                    invalid("The schedule is invalid.").with_issue(FieldIssue::new(
                        "schedule.missed.max_age",
                        "range",
                        "must be at most 7 days",
                    )),
                );
            }
        }
        Ok((CronExpr::parse(&self.cron)?, zone(&self.timezone)?))
    }
}

struct Compiled {
    schedule: Schedule,
    expr: CronExpr,
    zone: TimeZone,
}

/// Enqueues the jobs of a set of schedules.
///
/// Every fire time becomes a job with the idempotency key `schedule:<name>:<unix seconds>`, so any number of scheduler
/// instances (replicas, restarts) produce **one** job per fire time. Processing remains at-least-once.
pub struct Scheduler {
    queue: Queue,
    schedules: Vec<Compiled>,
}

impl Scheduler {
    /// Compiles `schedules`.
    ///
    /// # Errors
    /// `SWK-E004` for a bad name, cron expression or time zone, or duplicate names.
    pub fn new(queue: Queue, schedules: Vec<Schedule>) -> Result<Self> {
        let mut compiled: Vec<Compiled> = Vec::with_capacity(schedules.len());
        for schedule in schedules {
            let (expr, zone) = schedule.validate()?;
            if compiled.iter().any(|c| c.schedule.name == schedule.name) {
                return Err(
                    invalid("Schedule names must be unique.").with_issue(FieldIssue::new(
                        "schedule.name",
                        "duplicate",
                        "is used twice",
                    )),
                );
            }
            compiled.push(Compiled {
                schedule,
                expr,
                zone,
            });
        }
        Ok(Self {
            queue,
            schedules: compiled,
        })
    }

    /// Enqueues every fire time `t` with `from < t <= to` of every schedule. Returns how many jobs were inserted
    /// (duplicates are not counted).
    ///
    /// # Errors
    /// The mapped database error.
    pub async fn tick(&self, from: Timestamp, to: Timestamp) -> Result<usize> {
        let mut inserted = 0;
        for compiled in &self.schedules {
            let mut cursor = from;
            for fired in 0..MAX_FIRES_PER_TICK {
                let Some(next) = compiled.expr.next_after(cursor, &compiled.zone) else {
                    break;
                };
                if next > to {
                    break;
                }
                inserted += usize::from(self.fire(compiled, next).await?);
                cursor = next;
                if fired + 1 == MAX_FIRES_PER_TICK {
                    tracing::warn!(schedule = %compiled.schedule.name, "too many missed fire times; the rest are skipped");
                }
            }
        }
        Ok(inserted)
    }

    async fn fire(&self, compiled: &Compiled, at: Timestamp) -> Result<bool> {
        let key = format!("schedule:{}:{}", compiled.schedule.name, at.as_second());
        let mut options = EnqueueOptions::default().key(key);
        options.max_attempts = compiled.schedule.max_attempts;
        let outcome = self
            .queue
            .enqueue_unchecked(
                &compiled.schedule.queue,
                &compiled.schedule.payload,
                options,
            )
            .await?;
        Ok(!outcome.duplicate)
    }

    /// Runs forever: once per second enqueues what became due since the previous check, until `stop` is cancelled.
    /// The first check starts "now" ([`MissedPolicy::Skip`]) or looks back `max_age` for the latest missed fire time.
    pub fn spawn(self, stop: CancellationToken) -> tokio::task::JoinHandle<()> {
        let scheduler = Arc::new(self);
        tokio::spawn(async move {
            let mut last = Timestamp::now();
            for compiled in &scheduler.schedules {
                if let MissedPolicy::CatchUpLatest { max_age } = compiled.schedule.missed {
                    let since = last
                        .checked_sub(
                            jiff::SignedDuration::try_from(max_age)
                                .unwrap_or(jiff::SignedDuration::ZERO),
                        )
                        .unwrap_or(last);
                    // Only the latest missed fire time: walk forward and keep the last one before now.
                    let Some(latest) = latest_fire(
                        &compiled.expr,
                        &compiled.zone,
                        since,
                        last,
                        MAX_CATCH_UP_STEPS,
                    ) else {
                        tracing::warn!(schedule = %compiled.schedule.name, "too many fire times to walk at startup; catch-up skipped");
                        continue;
                    };
                    if let Some(at) = latest {
                        if let Err(error) = scheduler.fire(compiled, at).await {
                            tracing::warn!(schedule = %compiled.schedule.name, code = error.code(), "catching up a missed fire time failed");
                        }
                    }
                }
            }
            loop {
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
                let now = Timestamp::now();
                if let Err(error) = scheduler.tick(last, now).await {
                    tracing::warn!(
                        code = error.code(),
                        "scheduler tick failed; it will retry the same window"
                    );
                    continue;
                }
                last = now;
            }
        })
    }
}

/// The latest fire time `t` with `since < t <= until`, walking forward from `since`. `None` (outer) when more than
/// `max_steps` fire times lie in the window; `Some(None)` when there is none.
fn latest_fire(
    expr: &CronExpr,
    zone: &TimeZone,
    since: Timestamp,
    until: Timestamp,
    max_steps: usize,
) -> Option<Option<Timestamp>> {
    let mut cursor = since;
    let mut latest = None;
    let mut steps = 0;
    while let Some(next) = expr.next_after(cursor, zone) {
        if next > until {
            break;
        }
        steps += 1;
        if steps > max_steps {
            return None;
        }
        latest = Some(next);
        cursor = next;
    }
    Some(latest)
}

#[allow(dead_code)]
fn _assert_error_type(_: AppError) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catch_up_walk_is_bounded_and_finds_the_latest_fire() {
        let expr = CronExpr::parse("* * * * *").unwrap();
        let zone = zone("UTC").unwrap();
        let until: Timestamp = "2026-01-02T00:00:30Z".parse().unwrap();
        let since: Timestamp = "2026-01-01T23:50:00Z".parse().unwrap();
        // Ten whole minutes lie in the window (23:51 .. 00:00).
        assert_eq!(
            latest_fire(&expr, &zone, since, until, 10),
            Some(Some("2026-01-02T00:00:00Z".parse().unwrap()))
        );
        assert_eq!(latest_fire(&expr, &zone, since, until, 9), None);
        assert_eq!(
            latest_fire(&expr, &zone, until, until, 10),
            Some(None),
            "an empty window"
        );
    }

    #[test]
    fn a_catch_up_look_back_beyond_seven_days_is_a_configuration_error() {
        let with = |max_age: Duration| {
            let mut schedule = Schedule::new("s", "* * * * *", "UTC", "q");
            schedule.missed = MissedPolicy::CatchUpLatest { max_age };
            schedule.validate().map(|_| ())
        };
        assert!(with(MAX_CATCH_UP_AGE).is_ok());
        assert!(with(Duration::ZERO).is_ok());
        let error = with(MAX_CATCH_UP_AGE + Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.code(), "SWK-E004");
        assert!(
            error
                .issues()
                .iter()
                .any(|i| i.path == "schedule.missed.max_age")
        );
        assert!(with(Duration::MAX).is_err());
    }
}
