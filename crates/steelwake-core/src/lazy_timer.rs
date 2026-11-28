//! A Hyper [`Timer`] whose `reset` costs nothing until the timer actually fires.
//!
//! Hyper arms its header-read timer once per request on a keep-alive connection: it calls `Timer::reset` with a
//! deadline that is always later than the previous one. With Tokio's own sleep every reset removes the entry from the
//! runtime's timer wheel and inserts it again, under a lock shared by every task on the runtime (about 1 % of the CPU
//! of a busy server, measured). Here a reset only records the new target. The Tokio timer is armed for the first
//! deadline, and when it fires early (the target has moved on since) it is armed again for the target. A connection
//! therefore touches the wheel once per timeout period instead of once per request, and the timeout still fires at
//! the deadline Hyper asked for, not at some coarser tick.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use hyper::rt::{Sleep, Timer};
use tokio::time::Instant as TokioInstant;

/// The wait used instead of one that would overflow the clock: one year, which is "never" for a connection.
const FAR_FUTURE: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// `now + after`, or a deadline far in the future if the sum would overflow the clock (which would panic).
/// Configuration limits timeouts to 24 hours, so this is only a guard.
pub(crate) fn deadline_after(now: TokioInstant, after: Duration) -> TokioInstant {
    now.checked_add(after).unwrap_or_else(|| now + FAR_FUTURE)
}

/// A Tokio timer and the deadline it is currently armed for.
type Armed = (Pin<Box<tokio::time::Sleep>>, TokioInstant);

/// The timer handed to one Hyper HTTP/1 connection.
///
/// Hyper drops its sleep after every request and asks for a new one for the next, so the Tokio timer of a finished
/// sleep is kept here and handed to the next sleep of the same connection instead of being removed from the wheel and
/// inserted again. It is only ever touched by that connection's task, so the lock is never contended.
#[derive(Clone, Debug, Default)]
pub(crate) struct LazyTimer {
    spare: Arc<Mutex<Option<Armed>>>,
}

impl LazyTimer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn sleep_at(&self, target: TokioInstant) -> Pin<Box<dyn Sleep>> {
        Box::pin(LazySleep {
            target,
            armed: None,
            spare: Arc::clone(&self.spare),
        })
    }
}

impl Timer for LazyTimer {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Sleep>> {
        self.sleep_at(deadline_after(TokioInstant::now(), duration))
    }

    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Sleep>> {
        self.sleep_at(TokioInstant::from_std(deadline))
    }

    fn reset(&self, sleep: &mut Pin<Box<dyn Sleep>>, new_deadline: Instant) {
        match sleep.as_mut().downcast_mut_pin::<LazySleep>() {
            Some(lazy) => lazy.get_mut().target = TokioInstant::from_std(new_deadline),
            None => *sleep = self.sleep_until(new_deadline),
        }
    }
}

struct LazySleep {
    /// When the sleep must complete.
    target: TokioInstant,
    /// The Tokio timer, taken on the first poll, with the deadline it is currently armed for.
    armed: Option<Armed>,
    spare: Arc<Mutex<Option<Armed>>>,
}

impl Sleep for LazySleep {}

impl Drop for LazySleep {
    fn drop(&mut self) {
        if let Some(armed) = self.armed.take() {
            *self.spare.lock().unwrap_or_else(PoisonError::into_inner) = Some(armed);
        }
    }
}

impl Future for LazySleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = &mut *self;
        let target = this.target;
        if this.armed.is_none() {
            let spare = this
                .spare
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            this.armed =
                Some(spare.unwrap_or_else(|| (Box::pin(tokio::time::sleep_until(target)), target)));
        }
        let Some((timer, armed_for)) = this.armed.as_mut() else {
            return Poll::Pending;
        };
        if *armed_for > target {
            // A spare armed for a later deadline than this sleep needs: never fire late.
            timer.as_mut().reset(target);
            *armed_for = target;
        }
        loop {
            if timer.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            if *armed_for >= target {
                return Poll::Ready(());
            }
            // Fired for an older deadline; the target has moved later since.
            timer.as_mut().reset(target);
            *armed_for = target;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn fires_at_the_latest_deadline_not_the_first() {
        let timer = LazyTimer::new();
        let start = TokioInstant::now().into_std();
        let mut sleep = timer.sleep_until(start + Duration::from_secs(10));
        // Poll once so the Tokio timer is armed for the first deadline.
        assert!(
            futures_util::poll!(sleep.as_mut()).is_pending(),
            "not due yet"
        );
        tokio::time::advance(Duration::from_secs(6)).await;
        timer.reset(
            &mut sleep,
            TokioInstant::now().into_std() + Duration::from_secs(10),
        );
        // t = 11 s: past the original 10 s deadline.
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(
            futures_util::poll!(sleep.as_mut()).is_pending(),
            "the extended deadline (16 s) must not fire at the original 10 s"
        );
        tokio::time::advance(Duration::from_secs(4)).await;
        assert!(
            futures_util::poll!(sleep.as_mut()).is_pending(),
            "15 s, deadline is 16 s"
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(
            futures_util::poll!(sleep.as_mut()).is_ready(),
            "due at 16 s"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_unextended_sleep_fires_on_time() {
        let timer = LazyTimer::new();
        let mut sleep = timer.sleep(Duration::from_secs(3));
        assert!(futures_util::poll!(sleep.as_mut()).is_pending());
        tokio::time::advance(Duration::from_secs(3)).await;
        assert!(futures_util::poll!(sleep.as_mut()).is_ready());
    }

    #[tokio::test(start_paused = true)]
    async fn the_next_sleep_reuses_the_timer_and_still_fires_on_time() {
        let timer = LazyTimer::new();
        let mut first = timer.sleep(Duration::from_secs(10));
        assert!(futures_util::poll!(first.as_mut()).is_pending());
        tokio::time::advance(Duration::from_secs(2)).await;
        drop(first);
        // The second request on the connection: a deadline later than the one the spare is armed for.
        let mut second = timer.sleep(Duration::from_secs(10)); // due at t = 12 s
        assert!(futures_util::poll!(second.as_mut()).is_pending());
        tokio::time::advance(Duration::from_secs(9)).await; // t = 11 s: the spare's own 10 s has passed
        assert!(
            futures_util::poll!(second.as_mut()).is_pending(),
            "not due until 12 s"
        );
        tokio::time::advance(Duration::from_millis(1_100)).await;
        assert!(futures_util::poll!(second.as_mut()).is_ready());
    }

    #[tokio::test(start_paused = true)]
    async fn a_duration_that_overflows_the_clock_is_a_far_deadline_not_a_panic() {
        let now = TokioInstant::now();
        assert!(deadline_after(now, Duration::MAX) > now + Duration::from_secs(24 * 60 * 60));
        assert_eq!(
            deadline_after(now, Duration::from_secs(5)),
            now + Duration::from_secs(5)
        );
        let timer = LazyTimer::new();
        let mut sleep = timer.sleep(Duration::MAX);
        assert!(futures_util::poll!(sleep.as_mut()).is_pending());
    }
}
