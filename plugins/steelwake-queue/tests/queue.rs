//! The queue, workers and scheduler against a real, disposable PostgreSQL. These tests fail, they do not skip, when the server
//! binaries are missing. Nothing here is mocked: leases, fencing and crash recovery are observed in the database.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use steelwake_core::{App, AppError, Service};
use steelwake_postgres::testing::TestPostgres;
use steelwake_postgres::{Postgres, PostgresConfig};
use steelwake_queue::{
    EnqueueOptions, JobError, MissedPolicy, Queue, QueueConfig, Schedule, Scheduler, Worker,
    WorkerConfig, WorkerSpec, backoff_delay,
};
use steelwake_testing::TestClient;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

struct Env {
    server: TestPostgres,
    pg: Postgres,
    queue: Queue,
}

async fn env() -> Env {
    let server = TestPostgres::start().expect(
        "a local PostgreSQL is required: put initdb/pg_ctl on PATH or set STEELWAKE_PG_BIN_DIR",
    );
    let mut config = PostgresConfig::new(server.url("postgres"));
    config.max_connections = 40;
    let pg = Postgres::connect(&config).await.unwrap();
    let queue = Queue::new(pg.clone(), QueueConfig::default()).unwrap();
    queue.ensure_schema().await.unwrap();
    Env { server, pg, queue }
}

/// Short lease and polling so the tests are quick; every timing assertion leaves a wide margin.
fn fast(queue: &str) -> WorkerConfig {
    let mut config = WorkerConfig::new(queue);
    config.concurrency = 4;
    config.lease = Duration::from_millis(600);
    config.poll_interval = Duration::from_millis(20);
    config.base_backoff = Duration::from_millis(10);
    config.max_backoff = Duration::from_millis(40);
    config.drain_deadline = Duration::from_secs(3);
    config
}

async fn eventually<F, Fut>(what: &str, timeout: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let start = Instant::now();
    loop {
        if check().await {
            return;
        }
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn state_of(env: &Env, id: i64) -> (String, i32) {
    sqlx::query_as::<_, (String, i32)>("SELECT state, attempts FROM steelwake_jobs WHERE id = $1")
        .bind(id)
        .fetch_one(env.pg.pool())
        .await
        .unwrap()
}

async fn done(queue: &Queue, name: &str) -> i64 {
    queue.stats(name).await.map_or(-1, |s| s.done)
}

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

// ---------------------------------------------------------------------------------------------------------------------
// Pure checks (no database)
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn backoff_is_full_jitter_within_a_doubling_ceiling() {
    let (base, max) = (Duration::from_millis(100), Duration::from_secs(5));
    assert_eq!(backoff_delay(1, base, max, 1.0), Duration::from_millis(100));
    assert_eq!(backoff_delay(2, base, max, 1.0), Duration::from_millis(200));
    assert_eq!(backoff_delay(3, base, max, 1.0), Duration::from_millis(400));
    assert_eq!(backoff_delay(3, base, max, 0.5), Duration::from_millis(200));
    assert_eq!(
        backoff_delay(3, base, max, 0.0),
        Duration::ZERO,
        "full jitter may be zero"
    );
    assert_eq!(
        backoff_delay(7, base, max, 1.0),
        max,
        "6.4 s is capped at 5 s"
    );
    assert_eq!(
        backoff_delay(0, base, max, 1.0),
        Duration::from_millis(100),
        "attempt 0 behaves like the first"
    );
    assert_eq!(
        backoff_delay(u32::MAX, base, max, 1.0),
        max,
        "no overflow for absurd attempt numbers"
    );
    assert_eq!(
        backoff_delay(2, base, max, 7.0),
        Duration::from_millis(200),
        "the draw is clamped to 1"
    );
    assert_eq!(
        backoff_delay(2, base, max, -3.0),
        Duration::ZERO,
        "and to 0"
    );
    assert_eq!(
        backoff_delay(2, base, max, f64::NAN),
        Duration::ZERO,
        "NaN must not panic"
    );
    for step in 0..=10 {
        let unit = f64::from(step) / 10.0;
        let mut previous = Duration::ZERO;
        for attempt in 1..=40 {
            let delay = backoff_delay(attempt, base, max, unit);
            assert!(
                delay <= max && delay >= previous,
                "attempt {attempt} unit {unit}: {delay:?} after {previous:?}"
            );
            previous = delay;
        }
    }
}

#[test]
fn worker_configuration_is_validated() {
    type Change = Box<dyn Fn(&mut WorkerConfig)>;

    assert!(WorkerConfig::new("mail").validate().is_ok());
    let cases: [(&str, Change); 9] = [
        ("worker.queue", Box::new(|c| c.queue = "Bad Name".into())),
        ("worker.queue", Box::new(|c| c.queue = String::new())),
        ("worker.concurrency", Box::new(|c| c.concurrency = 0)),
        ("worker.concurrency", Box::new(|c| c.concurrency = 257)),
        (
            "worker.lease",
            Box::new(|c| c.lease = Duration::from_millis(1)),
        ),
        (
            "worker.poll_interval",
            Box::new(|c| c.poll_interval = Duration::ZERO),
        ),
        (
            "worker.backoff",
            Box::new(|c| c.base_backoff = Duration::ZERO),
        ),
        (
            "worker.backoff",
            Box::new(|c| c.base_backoff = c.max_backoff + Duration::from_secs(1)),
        ),
        (
            "worker.drain_deadline",
            Box::new(|c| c.drain_deadline = Duration::from_secs(7200)),
        ),
    ];
    for (field, change) in cases {
        let mut config = WorkerConfig::new("mail");
        change(&mut config);
        let error = config.validate().expect_err(field);
        assert_eq!(error.code(), "SWK-E004");
        assert!(
            format!("{:?}", error.issues()).contains(field),
            "{field}: {:?}",
            error.issues()
        );
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Enqueue
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn enqueue_validates_everything() {
    let env = env().await;
    let small = Queue::new(
        env.pg.clone(),
        QueueConfig {
            max_payload_bytes: 64,
            default_max_attempts: 5,
        },
    )
    .unwrap();
    let ok = json!({"a": 1});
    for bad in ["", "Upper", "has space", "semi;colon", &"x".repeat(65)] {
        let error = small
            .enqueue(bad, &ok, EnqueueOptions::default())
            .await
            .expect_err(bad);
        assert_eq!(error.status().as_u16(), 400, "{bad:?}");
    }
    for key in [
        String::new(),
        "k".repeat(201),
        "line\nbreak".to_owned(),
        "nul\0".to_owned(),
    ] {
        let error = small
            .enqueue("q", &ok, EnqueueOptions::default().key(key.clone()))
            .await
            .expect_err("key");
        assert_eq!(error.status().as_u16(), 400, "{key:?}");
    }
    for attempts in [0, 101] {
        let error = small
            .enqueue("q", &ok, EnqueueOptions::default().max_attempts(attempts))
            .await
            .expect_err("attempts");
        assert_eq!(error.status().as_u16(), 400);
    }
    let error = small
        .enqueue(
            "q",
            &ok,
            EnqueueOptions::default().delay(Duration::from_secs(366 * 24 * 3600)),
        )
        .await
        .expect_err("delay");
    assert_eq!(error.status().as_u16(), 400);
    let error = small
        .enqueue(
            "q",
            &json!({"blob": "x".repeat(200)}),
            EnqueueOptions::default(),
        )
        .await
        .expect_err("size");
    assert_eq!(error.status().as_u16(), 413);
    assert!(
        Queue::new(
            env.pg.clone(),
            QueueConfig {
                max_payload_bytes: 0,
                default_max_attempts: 5
            }
        )
        .is_err()
    );
    assert!(
        Queue::new(
            env.pg.clone(),
            QueueConfig {
                max_payload_bytes: 10,
                default_max_attempts: 0
            }
        )
        .is_err()
    );
    assert_eq!(
        small.stats("q").await.unwrap().ready,
        0,
        "nothing invalid reached the table"
    );
    // Edge values that are valid.
    small
        .enqueue(
            "a.b_c-9",
            &ok,
            EnqueueOptions::default()
                .key("k".repeat(200))
                .max_attempts(100)
                .delay(Duration::from_secs(365 * 24 * 3600)),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn fifty_concurrent_enqueues_with_one_key_create_one_job() {
    let env = env().await;
    let mut tasks = JoinSet::new();
    for _ in 0..50 {
        let queue = env.queue.clone();
        tasks.spawn(async move {
            queue
                .enqueue(
                    "dedupe",
                    &json!({"n": 1}),
                    EnqueueOptions::default().key("same"),
                )
                .await
                .unwrap()
        });
    }
    let mut results = Vec::new();
    while let Some(result) = tasks.join_next().await {
        results.push(result.unwrap());
    }
    assert_eq!(
        results.iter().filter(|r| !r.duplicate).count(),
        1,
        "exactly one insert wins"
    );
    assert!(
        results.iter().all(|r| r.id == results[0].id),
        "every caller learns the same job id"
    );
    assert_eq!(env.queue.stats("dedupe").await.unwrap().ready, 1);

    // The key outlives the job's completion (a late retry of the *enqueue* is still a duplicate) ...
    let worker = Worker::start(env.queue.clone(), fast("dedupe"), |_job| async { Ok(()) });
    eventually("the job to finish", Duration::from_secs(5), || async {
        done(&env.queue, "dedupe").await == 1
    })
    .await;
    let again = env
        .queue
        .enqueue(
            "dedupe",
            &json!({"n": 1}),
            EnqueueOptions::default().key("same"),
        )
        .await
        .unwrap();
    assert!(
        again.duplicate && again.id == results[0].id,
        "still deduplicated after the job is done"
    );
    // ... a different queue has its own key space ...
    let other = env
        .queue
        .enqueue(
            "dedupe-2",
            &json!({"n": 1}),
            EnqueueOptions::default().key("same"),
        )
        .await
        .unwrap();
    assert!(!other.duplicate);
    // ... and purging the finished job releases the key.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        env.queue
            .purge_finished("dedupe", Duration::from_secs(3600))
            .await
            .unwrap(),
        0,
        "too recent to purge"
    );
    assert_eq!(
        env.queue
            .purge_finished("dedupe", Duration::ZERO)
            .await
            .unwrap(),
        1
    );
    let fresh = env
        .queue
        .enqueue(
            "dedupe",
            &json!({"n": 1}),
            EnqueueOptions::default().key("same"),
        )
        .await
        .unwrap();
    assert!(!fresh.duplicate && fresh.id != results[0].id);
    worker.drain().await;
}

// ---------------------------------------------------------------------------------------------------------------------
// Delivery
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_job_runs_once_and_is_acknowledged() {
    let env = env().await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let worker = Worker::start(env.queue.clone(), fast("mail"), move |job| {
        let tx = tx.clone();
        async move {
            tx.send(job).unwrap();
            Ok(())
        }
    });
    let queued = env
        .queue
        .enqueue(
            "mail",
            &json!({"to": "a@example.com"}),
            EnqueueOptions::default().key("welcome-1"),
        )
        .await
        .unwrap();
    let job = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(job.id, queued.id);
    assert_eq!(job.queue, "mail");
    assert_eq!((job.attempt, job.max_attempts), (1, 5));
    assert_eq!(job.idempotency_key.as_deref(), Some("welcome-1"));
    assert_eq!(job.payload, json!({"to": "a@example.com"}));
    eventually("done", Duration::from_secs(5), || async {
        done(&env.queue, "mail").await == 1
    })
    .await;
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err(),
        "an acknowledged job is not delivered again"
    );
    let stats = env.queue.stats("mail").await.unwrap();
    assert_eq!(
        (stats.ready, stats.running, stats.done, stats.dead),
        (0, 0, 1, 0)
    );
    worker.drain().await;
}

#[tokio::test]
async fn one_worker_with_concurrency_one_preserves_enqueue_order() {
    let env = env().await;
    let mut ids = Vec::new();
    for n in 0..20 {
        ids.push(
            env.queue
                .enqueue("ordered", &json!({"n": n}), EnqueueOptions::default())
                .await
                .unwrap()
                .id,
        );
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut config = fast("ordered");
    config.concurrency = 1;
    let recorded = Arc::clone(&seen);
    let worker = Worker::start(env.queue.clone(), config, move |job| {
        let recorded = Arc::clone(&recorded);
        async move {
            recorded.lock().unwrap().push(job.id);
            Ok(())
        }
    });
    eventually("all jobs", Duration::from_secs(10), || async {
        done(&env.queue, "ordered").await == 20
    })
    .await;
    assert_eq!(*seen.lock().unwrap(), ids);
    worker.drain().await;
}

#[tokio::test]
async fn a_delayed_job_waits_for_its_time() {
    let env = env().await;
    let calls = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let recorded = Arc::clone(&calls);
    let worker = Worker::start(env.queue.clone(), fast("later"), move |_job| {
        let recorded = Arc::clone(&recorded);
        async move {
            recorded.lock().unwrap().push(Instant::now());
            Ok(())
        }
    });
    let start = Instant::now();
    env.queue
        .enqueue(
            "later",
            &json!({}),
            EnqueueOptions::default().delay(Duration::from_millis(700)),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        calls.lock().unwrap().is_empty(),
        "not delivered before its time"
    );
    eventually("the delayed job", Duration::from_secs(5), || async {
        !calls.lock().unwrap().is_empty()
    })
    .await;
    let at = calls.lock().unwrap()[0];
    assert!(
        at.duration_since(start) >= Duration::from_millis(600),
        "{:?}",
        at.duration_since(start)
    );
    worker.drain().await;
}

#[tokio::test]
async fn many_jobs_many_workers_run_exactly_once_when_nothing_fails() {
    let env = env().await;
    for n in 0..200 {
        env.queue
            .enqueue("bulk", &json!({"n": n}), EnqueueOptions::default())
            .await
            .unwrap();
    }
    let seen = Arc::new(Mutex::new(HashMap::<i64, u32>::new()));
    let per_worker: Vec<Arc<AtomicUsize>> = (0..4).map(|_| Arc::new(AtomicUsize::new(0))).collect();
    let mut workers = Vec::new();
    for counter in &per_worker {
        let mut config = fast("bulk");
        config.concurrency = 8;
        let (seen, counter) = (Arc::clone(&seen), Arc::clone(counter));
        workers.push(Worker::start(env.queue.clone(), config, move |job| {
            let (seen, counter) = (Arc::clone(&seen), Arc::clone(&counter));
            async move {
                *seen.lock().unwrap().entry(job.id).or_insert(0) += 1;
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                Ok(())
            }
        }));
    }
    eventually("200 jobs", Duration::from_secs(30), || async {
        done(&env.queue, "bulk").await == 200
    })
    .await;
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 200);
        assert!(
            seen.values().all(|&times| times == 1),
            "SKIP LOCKED: no job was handed to two workers: {:?}",
            seen.values().filter(|t| **t != 1).count()
        );
    }
    assert!(
        per_worker
            .iter()
            .filter(|c| c.load(Ordering::SeqCst) > 0)
            .count()
            >= 2,
        "the work was shared"
    );
    assert_eq!(
        per_worker
            .iter()
            .map(|c| c.load(Ordering::SeqCst))
            .sum::<usize>(),
        200
    );
    for worker in workers {
        worker.drain().await;
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Failure handling
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn retries_back_off_then_dead_letter_and_requeue_works() {
    let env = env().await;
    let fail = Arc::new(AtomicBool::new(true));
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let (flag, record) = (Arc::clone(&fail), Arc::clone(&attempts));
    let worker = Worker::start(env.queue.clone(), fast("flaky"), move |job| {
        let (flag, record) = (Arc::clone(&flag), Arc::clone(&record));
        async move {
            record.lock().unwrap().push(job.attempt);
            if flag.load(Ordering::SeqCst) {
                Err(JobError::retry("boom"))
            } else {
                Ok(())
            }
        }
    });
    let queued = env
        .queue
        .enqueue(
            "flaky",
            &json!({"x": 1}),
            EnqueueOptions::default().max_attempts(3),
        )
        .await
        .unwrap();
    eventually("the dead letter", Duration::from_secs(10), || async {
        env.queue.stats("flaky").await.is_ok_and(|s| s.dead == 1)
    })
    .await;
    assert_eq!(
        *attempts.lock().unwrap(),
        [1, 2, 3],
        "exactly max_attempts deliveries, numbered"
    );
    let dead = env.queue.dead_letters("flaky", 10).await.unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!((dead[0].id, dead[0].attempts), (queued.id, 3));
    assert_eq!(dead[0].last_error.as_deref(), Some("boom"));
    assert_eq!(dead[0].payload, json!({"x": 1}));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        attempts.lock().unwrap().len(),
        3,
        "a dead letter is not delivered again"
    );

    // Requeue: a fresh attempt budget; this time the handler succeeds.
    fail.store(false, Ordering::SeqCst);
    assert!(env.queue.requeue_dead(queued.id).await.unwrap());
    assert!(
        !env.queue.requeue_dead(queued.id).await.unwrap(),
        "only a dead letter can be requeued"
    );
    eventually("the requeued job", Duration::from_secs(5), || async {
        done(&env.queue, "flaky").await == 1
    })
    .await;
    assert_eq!(
        attempts.lock().unwrap().last(),
        Some(&1),
        "the attempt counter restarted"
    );
    worker.drain().await;
}

#[tokio::test]
async fn a_fatal_error_dead_letters_immediately_and_bad_payloads_are_fatal() {
    #[derive(Deserialize)]
    struct Typed {
        #[allow(dead_code)]
        n: u32,
    }
    let env = env().await;
    let calls = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&calls);
    let worker = Worker::start(env.queue.clone(), fast("fatal"), move |job| {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            if job.payload.get("explicit").is_some() {
                return Err(JobError::fatal("cannot be processed"));
            }
            let _typed: Typed = job.json()?;
            Ok(())
        }
    });
    let explicit = env
        .queue
        .enqueue(
            "fatal",
            &json!({"explicit": true}),
            EnqueueOptions::default().max_attempts(5),
        )
        .await
        .unwrap();
    let shape = env
        .queue
        .enqueue(
            "fatal",
            &json!({"n": "not a number"}),
            EnqueueOptions::default().max_attempts(5),
        )
        .await
        .unwrap();
    let valid = env
        .queue
        .enqueue("fatal", &json!({"n": 7}), EnqueueOptions::default())
        .await
        .unwrap();
    eventually("all three", Duration::from_secs(5), || async {
        env.queue
            .stats("fatal")
            .await
            .is_ok_and(|s| s.dead == 2 && s.done == 1)
    })
    .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "no retries for a fatal error although 5 attempts were allowed"
    );
    assert_eq!(state_of(&env, explicit.id).await, ("dead".to_owned(), 1));
    assert_eq!(state_of(&env, shape.id).await, ("dead".to_owned(), 1));
    assert_eq!(state_of(&env, valid.id).await, ("done".to_owned(), 1));
    let dead = env.queue.dead_letters("fatal", 10).await.unwrap();
    assert_eq!(dead[0].last_error.as_deref(), Some("cannot be processed"));
    assert_eq!(
        dead[1].last_error.as_deref(),
        Some("the payload does not match the expected shape")
    );
    worker.drain().await;
}

#[tokio::test]
async fn retry_after_is_honoured() {
    let env = env().await;
    let times = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let record = Arc::clone(&times);
    let worker = Worker::start(env.queue.clone(), fast("rate"), move |job| {
        let record = Arc::clone(&record);
        async move {
            record.lock().unwrap().push(Instant::now());
            if job.attempt == 1 {
                Err(JobError::RetryAfter(
                    Duration::from_millis(500),
                    "slow down".into(),
                ))
            } else {
                Ok(())
            }
        }
    });
    env.queue
        .enqueue("rate", &json!({}), EnqueueOptions::default())
        .await
        .unwrap();
    eventually("done", Duration::from_secs(5), || async {
        done(&env.queue, "rate").await == 1
    })
    .await;
    let (first, second) = {
        let times = times.lock().unwrap();
        assert_eq!(times.len(), 2);
        (times[0], times[1])
    };
    assert!(
        second.duration_since(first) >= Duration::from_millis(450),
        "{:?}",
        second.duration_since(first)
    );
    worker.drain().await;
}

#[tokio::test]
async fn a_panicking_handler_is_retried_and_does_not_stop_the_worker() {
    let env = env().await;
    let worker = Worker::start(env.queue.clone(), fast("panics"), |job| async move {
        if job.payload.get("always").is_some() || job.attempt == 1 {
            panic!("handler bug (expected by the test)");
        }
        Ok(())
    });
    let once = env
        .queue
        .enqueue("panics", &json!({}), EnqueueOptions::default())
        .await
        .unwrap();
    let always = env
        .queue
        .enqueue(
            "panics",
            &json!({"always": true}),
            EnqueueOptions::default().max_attempts(2),
        )
        .await
        .unwrap();
    eventually("both", Duration::from_secs(10), || async {
        env.queue
            .stats("panics")
            .await
            .is_ok_and(|s| s.done == 1 && s.dead == 1)
    })
    .await;
    assert_eq!(
        state_of(&env, once.id).await,
        ("done".to_owned(), 2),
        "retried after the panic and then succeeded"
    );
    assert_eq!(state_of(&env, always.id).await, ("dead".to_owned(), 2));
    assert_eq!(
        env.queue.dead_letters("panics", 10).await.unwrap()[0]
            .last_error
            .as_deref(),
        Some("the handler panicked")
    );
    // The worker is still alive.
    let later = env
        .queue
        .enqueue(
            "panics",
            &json!({}),
            EnqueueOptions::default().max_attempts(2),
        )
        .await
        .unwrap();
    eventually("a job after the panics", Duration::from_secs(5), || async {
        state_of(&env, later.id).await.0 == "done"
    })
    .await;
    worker.drain().await;
}

#[tokio::test]
async fn a_handler_closure_that_panics_before_returning_its_future_is_a_failed_run() {
    let env = env().await;
    // Not `async fn`/`async move` at the top: the closure itself panics while *building* the future.
    #[allow(clippy::manual_async_fn)]
    let worker = Worker::start(env.queue.clone(), fast("early_panic"), |job| {
        assert!(
            job.payload.get("early").is_none(),
            "panics before the future exists"
        );
        async move { Ok(()) }
    });
    let doomed = env
        .queue
        .enqueue(
            "early_panic",
            &json!({"early": true}),
            EnqueueOptions::default().max_attempts(2),
        )
        .await
        .unwrap();
    eventually(
        "the job is dead-lettered with a reason",
        Duration::from_secs(5),
        || async { state_of(&env, doomed.id).await.0 == "dead" },
    )
    .await;
    assert_eq!(
        env.queue.dead_letters("early_panic", 10).await.unwrap()[0]
            .last_error
            .as_deref(),
        Some("the handler panicked"),
        "recorded by the worker, not by a lease that ran out"
    );
    // The worker (and its concurrency slots) survived.
    let fine = env
        .queue
        .enqueue("early_panic", &json!({}), EnqueueOptions::default())
        .await
        .unwrap();
    eventually("a later job runs", Duration::from_secs(5), || async {
        state_of(&env, fine.id).await.0 == "done"
    })
    .await;
    worker.drain().await;
}

/// Counts how many handler futures were dropped without finishing.
struct DropCount(Arc<AtomicUsize>);
impl Drop for DropCount {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn a_hung_handler_is_cut_off_by_job_timeout_even_though_its_lease_is_renewed() {
    let env = env().await;
    let dropped = Arc::new(AtomicUsize::new(0));
    let mut config = fast("hung");
    config.concurrency = 1;
    config.job_timeout = Some(Duration::from_millis(300));
    let seen = Arc::clone(&dropped);
    let worker = Worker::start(env.queue.clone(), config, move |job| {
        let seen = Arc::clone(&seen);
        async move {
            if job.payload.get("hang").is_some() {
                let _guard = DropCount(seen);
                std::future::pending::<()>().await;
            }
            Ok(())
        }
    });
    let hung = env
        .queue
        .enqueue(
            "hung",
            &json!({"hang": true}),
            EnqueueOptions::default().max_attempts(2),
        )
        .await
        .unwrap();
    // With a single slot, the next job can only run once the hung handler was cancelled.
    let after = env
        .queue
        .enqueue("hung", &json!({}), EnqueueOptions::default())
        .await
        .unwrap();
    eventually("the hung job is dead", Duration::from_secs(10), || async {
        state_of(&env, hung.id).await.0 == "dead"
    })
    .await;
    assert_eq!(
        state_of(&env, hung.id).await.1,
        2,
        "retried once, then dead"
    );
    assert_eq!(
        env.queue.dead_letters("hung", 10).await.unwrap()[0]
            .last_error
            .as_deref(),
        Some("the handler exceeded job_timeout")
    );
    assert_eq!(
        dropped.load(Ordering::SeqCst),
        2,
        "both handler futures were dropped"
    );
    eventually(
        "the slot was freed for the next job",
        Duration::from_secs(5),
        || async { state_of(&env, after.id).await.0 == "done" },
    )
    .await;
    worker.drain().await;
}

#[test]
fn job_timeout_is_validated_and_bounded_by_default() {
    let mut config = WorkerConfig::new("q");
    assert_eq!(config.job_timeout, Some(Duration::from_secs(15 * 60)));
    config.validate().unwrap();
    config.job_timeout = None;
    config.validate().unwrap();
    for bad in [
        Duration::ZERO,
        Duration::from_millis(5),
        Duration::from_secs(86_401),
    ] {
        config.job_timeout = Some(bad);
        let error = config.validate().unwrap_err();
        assert!(
            error
                .issues()
                .iter()
                .any(|i| i.path == "worker.job_timeout"),
            "{bad:?}"
        );
    }
}

#[tokio::test]
async fn the_schedule_key_prefix_is_reserved_for_the_scheduler() {
    let env = env().await;
    for key in ["schedule:nightly:1700000000", "schedule:", "schedule:x"] {
        let error = env
            .queue
            .enqueue("reserved", &json!({}), EnqueueOptions::default().key(key))
            .await
            .unwrap_err();
        assert_eq!(error.status().as_u16(), 400, "{key}");
    }
    // Other keys, including ones that merely contain or resemble the prefix, are fine.
    for key in ["Schedule:a", "my-schedule:a", "schedules:a", "schedule"] {
        env.queue
            .enqueue("reserved", &json!({}), EnqueueOptions::default().key(key))
            .await
            .unwrap();
    }
    // The scheduler itself still uses the prefix.
    let scheduler = Scheduler::new(
        env.queue.clone(),
        vec![Schedule::new(
            "nightly",
            "* * * * *",
            "UTC",
            "reserved_sched",
        )],
    )
    .unwrap();
    let inserted = scheduler
        .tick(
            "2026-01-01T00:00:00Z".parse().unwrap(),
            "2026-01-01T00:02:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(inserted, 2);
}

#[tokio::test]
async fn very_long_error_text_is_truncated() {
    let env = env().await;
    let worker = Worker::start(env.queue.clone(), fast("verbose"), |_job| async {
        Err(JobError::fatal("e".repeat(5000)))
    });
    env.queue
        .enqueue("verbose", &json!({}), EnqueueOptions::default())
        .await
        .unwrap();
    eventually("dead", Duration::from_secs(5), || async {
        env.queue.stats("verbose").await.is_ok_and(|s| s.dead == 1)
    })
    .await;
    let message = env.queue.dead_letters("verbose", 1).await.unwrap()[0]
        .last_error
        .clone()
        .unwrap();
    assert_eq!(message.chars().count(), 500);
    worker.drain().await;
}

// ---------------------------------------------------------------------------------------------------------------------
// Leases, crashes, fencing
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_crashed_worker_loses_its_job_to_another_after_the_lease_expires() {
    let env = env().await;
    let mut crashing = fast("crash");
    crashing.lease = Duration::from_millis(700);
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let a = Worker::start(env.queue.clone(), crashing, move |_job| {
        let started = started_tx.clone();
        async move {
            started.send(()).unwrap();
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(())
        }
    });
    let queued = env
        .queue
        .enqueue(
            "crash",
            &json!({"important": true}),
            EnqueueOptions::default(),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let claimed_at = Instant::now();
    a.abort_without_cleanup(); // no ack, no release: the process "died"
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        state_of(&env, queued.id).await,
        ("running".to_owned(), 1),
        "the dead worker still holds the job in the table"
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    let b = Worker::start(env.queue.clone(), fast("crash"), move |job| {
        let tx = tx.clone();
        async move {
            tx.send((job.attempt, Instant::now())).unwrap();
            Ok(())
        }
    });
    let (attempt, at) = tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(attempt, 2, "a redelivery is visible to the handler");
    assert!(
        at.duration_since(claimed_at) >= Duration::from_millis(550),
        "not before the lease ran out: {:?}",
        at.duration_since(claimed_at)
    );
    eventually("done", Duration::from_secs(5), || async {
        done(&env.queue, "crash").await == 1
    })
    .await;
    b.drain().await;
}

#[tokio::test]
async fn a_job_whose_last_attempt_crashed_is_dead_lettered_not_run_again() {
    let env = env().await;
    let mut crashing = fast("lastchance");
    crashing.lease = Duration::from_millis(500);
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let a = Worker::start(env.queue.clone(), crashing, move |_job| {
        let started = started_tx.clone();
        async move {
            started.send(()).unwrap();
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(())
        }
    });
    let queued = env
        .queue
        .enqueue(
            "lastchance",
            &json!({}),
            EnqueueOptions::default().max_attempts(1),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    a.abort_without_cleanup();

    let calls = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&calls);
    let b = Worker::start(env.queue.clone(), fast("lastchance"), move |_job| {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });
    eventually("the dead letter", Duration::from_secs(10), || async {
        env.queue
            .stats("lastchance")
            .await
            .is_ok_and(|s| s.dead == 1)
    })
    .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the attempt budget is respected even for crashes"
    );
    let dead = env.queue.dead_letters("lastchance", 1).await.unwrap();
    assert_eq!((dead[0].id, dead[0].attempts), (queued.id, 1));
    assert!(
        dead[0]
            .last_error
            .as_deref()
            .unwrap()
            .contains("lease expired")
    );
    b.drain().await;
}

#[tokio::test]
async fn a_zombie_worker_that_finishes_late_is_fenced_off() {
    let env = env().await;
    let (gate_a, gate_b) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (a_started, b_started) = (Arc::new(Notify::new()), Arc::new(Notify::new()));

    // A does not renew its lease (as if it were frozen or partitioned) and holds the job past the lease.
    let mut config_a = fast("zombie");
    config_a.concurrency = 1;
    config_a.lease = Duration::from_millis(300);
    config_a.heartbeat = false;
    let (gate, started) = (Arc::clone(&gate_a), Arc::clone(&a_started));
    let a = Worker::start(env.queue.clone(), config_a, move |_job| {
        let (gate, started) = (Arc::clone(&gate), Arc::clone(&started));
        async move {
            started.notify_one();
            gate.notified().await;
            Ok(())
        }
    });
    let queued = env
        .queue
        .enqueue("zombie", &json!({}), EnqueueOptions::default())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), a_started.notified())
        .await
        .unwrap();

    let mut config_b = fast("zombie");
    config_b.concurrency = 1;
    config_b.lease = Duration::from_secs(30);
    let (gate, started) = (Arc::clone(&gate_b), Arc::clone(&b_started));
    let b = Worker::start(env.queue.clone(), config_b, move |_job| {
        let (gate, started) = (Arc::clone(&gate), Arc::clone(&started));
        async move {
            started.notify_one();
            gate.notified().await;
            Ok(())
        }
    });
    tokio::time::timeout(Duration::from_secs(5), b_started.notified())
        .await
        .expect("B takes over after A's lease expired");
    assert_eq!(state_of(&env, queued.id).await, ("running".to_owned(), 2));

    // The zombie wakes up and "succeeds". Its token is stale: the table must not change.
    gate_a.notify_one();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let stats = env.queue.stats("zombie").await.unwrap();
    assert_eq!(
        (stats.running, stats.done),
        (1, 0),
        "the stale acknowledgement was rejected; B still owns the job"
    );
    assert_eq!(state_of(&env, queued.id).await, ("running".to_owned(), 2));

    gate_b.notify_one();
    eventually("B's completion", Duration::from_secs(5), || async {
        done(&env.queue, "zombie").await == 1
    })
    .await;
    assert_eq!(state_of(&env, queued.id).await, ("done".to_owned(), 2));
    a.drain().await;
    b.drain().await;
}

#[tokio::test]
async fn the_heartbeat_keeps_a_long_job_from_being_delivered_twice() {
    let env = env().await;
    let calls = Arc::new(AtomicU32::new(0));
    let mut workers = Vec::new();
    for _ in 0..2 {
        let mut config = fast("long");
        config.lease = Duration::from_millis(300); // the handler runs five times longer than the lease
        let counter = Arc::clone(&calls);
        workers.push(Worker::start(env.queue.clone(), config, move |_job| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(1500)).await;
                Ok(())
            }
        }));
    }
    let queued = env
        .queue
        .enqueue("long", &json!({}), EnqueueOptions::default())
        .await
        .unwrap();
    eventually("done", Duration::from_secs(10), || async {
        done(&env.queue, "long").await == 1
    })
    .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "renewed leases are never reclaimed"
    );
    assert_eq!(state_of(&env, queued.id).await, ("done".to_owned(), 1));
    for worker in workers {
        worker.drain().await;
    }
}

#[tokio::test]
async fn a_database_crash_mid_job_loses_nothing() {
    let env = env().await;
    let invocations = Arc::new(AtomicU32::new(0));
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let counter = Arc::clone(&invocations);
    let worker = Worker::start(env.queue.clone(), fast("dbcrash"), move |_job| {
        let (counter, started) = (Arc::clone(&counter), started_tx.clone());
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            started.send(()).unwrap();
            tokio::time::sleep(Duration::from_millis(1500)).await;
            Ok(())
        }
    });
    let queued = env
        .queue
        .enqueue("dbcrash", &json!({"order": 42}), EnqueueOptions::default())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    // synchronous_commit is off in the throwaway server: let the WAL writer flush the claim before the "crash".
    tokio::time::sleep(Duration::from_millis(600)).await;
    env.server.crash().expect("pg_ctl stop -m immediate");
    tokio::time::sleep(Duration::from_millis(400)).await;
    env.server.restart().expect("crash recovery and restart");

    // Whatever the worker saw while the database was away, the job ends up done, once recorded, and is never lost or dead.
    eventually(
        "the job to finish after recovery",
        Duration::from_secs(30),
        || async { env.queue.stats("dbcrash").await.is_ok_and(|s| s.done == 1) },
    )
    .await;
    let stats = env.queue.stats("dbcrash").await.unwrap();
    assert_eq!((stats.ready, stats.running, stats.dead), (0, 0, 0));
    let (state, attempts) = state_of(&env, queued.id).await;
    assert_eq!(state, "done");
    let calls = invocations.load(Ordering::SeqCst);
    assert!(
        calls >= 1 && i64::from(attempts) >= 1,
        "calls={calls} attempts={attempts}"
    );
    eprintln!(
        "database crash test: handler invocations = {calls}, recorded attempts = {attempts} (more than one means the job was redelivered, which at-least-once allows)"
    );
    worker.drain().await;
}

// ---------------------------------------------------------------------------------------------------------------------
// Shutdown
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn graceful_drain_finishes_running_jobs_and_claims_no_more() {
    let env = env().await;
    for n in 0..6 {
        env.queue
            .enqueue("drain", &json!({"n": n}), EnqueueOptions::default())
            .await
            .unwrap();
    }
    let started = Arc::new(AtomicUsize::new(0));
    let mut config = fast("drain");
    config.concurrency = 2;
    let counter = Arc::clone(&started);
    let worker = Worker::start(env.queue.clone(), config, move |_job| {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(500)).await;
            Ok(())
        }
    });
    eventually("two running jobs", Duration::from_secs(5), || async {
        started.load(Ordering::SeqCst) == 2
    })
    .await;
    let report = worker.drain().await;
    assert_eq!(
        (report.finished, report.released),
        (2, 0),
        "in-flight jobs ran to completion within the deadline"
    );
    let stats = env.queue.stats("drain").await.unwrap();
    assert_eq!(
        (stats.running, stats.done, stats.ready),
        (0, 2, 4),
        "nothing is left running; nothing new was claimed"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(started.load(Ordering::SeqCst), 2);
    assert_eq!(env.queue.stats("drain").await.unwrap().ready, 4);
    let again = worker.drain().await;
    assert_eq!(again, report, "draining twice is harmless");
}

#[tokio::test]
async fn a_forced_drain_releases_the_job_for_immediate_redelivery() {
    let env = env().await;
    let mut config = fast("forced");
    config.lease = Duration::from_secs(30);
    config.drain_deadline = Duration::from_millis(200);
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let worker = Worker::start(env.queue.clone(), config, move |_job| {
        let started = started_tx.clone();
        async move {
            started.send(()).unwrap();
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(())
        }
    });
    let queued = env
        .queue
        .enqueue("forced", &json!({}), EnqueueOptions::default())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let began = Instant::now();
    let report = worker.drain().await;
    assert_eq!((report.finished, report.released), (0, 1));
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "the drain honoured its deadline: {:?}",
        began.elapsed()
    );
    assert_eq!(
        state_of(&env, queued.id).await,
        ("ready".to_owned(), 0),
        "released and the interrupted attempt does not count"
    );

    // The next worker takes it at once; it does not wait for the 30 s lease.
    let (tx, mut rx) = mpsc::unbounded_channel();
    let next = Worker::start(env.queue.clone(), fast("forced"), move |job| {
        let tx = tx.clone();
        async move {
            tx.send(job.attempt).unwrap();
            Ok(())
        }
    });
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap(),
        1
    );
    next.drain().await;
}

// ---------------------------------------------------------------------------------------------------------------------
// Scheduler
// ---------------------------------------------------------------------------------------------------------------------

async fn keys(env: &Env, queue: &str) -> Vec<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT idempotency_key FROM steelwake_jobs WHERE queue = $1 ORDER BY id",
    )
    .bind(queue)
    .fetch_all(env.pg.pool())
    .await
    .unwrap()
}

fn key(name: &str, at: &str) -> String {
    format!("schedule:{name}:{}", ts(at).as_second())
}

#[tokio::test]
async fn scheduler_rejects_bad_schedules() {
    let env = env().await;
    let good = || Schedule::new("nightly", "0 3 * * *", "Europe/Istanbul", "jobs");
    assert!(Scheduler::new(env.queue.clone(), vec![good()]).is_ok());
    for (what, schedule) in [
        ("cron", Schedule::new("n", "61 * * * *", "UTC", "jobs")),
        ("cron fields", Schedule::new("n", "* * * *", "UTC", "jobs")),
        (
            "zone",
            Schedule::new("n", "* * * * *", "Mars/Olympus", "jobs"),
        ),
        ("empty zone", Schedule::new("n", "* * * * *", "", "jobs")),
        (
            "name",
            Schedule::new("Bad Name", "* * * * *", "UTC", "jobs"),
        ),
        ("empty name", Schedule::new("", "* * * * *", "UTC", "jobs")),
        ("queue", Schedule::new("n", "* * * * *", "UTC", "BAD QUEUE")),
    ] {
        let error = Scheduler::new(env.queue.clone(), vec![schedule])
            .err()
            .unwrap_or_else(|| panic!("{what} accepted"));
        assert_eq!(error.code(), "SWK-E004", "{what}");
    }
    let error = Scheduler::new(env.queue.clone(), vec![good(), good()])
        .err()
        .expect("duplicate names");
    assert_eq!(error.code(), "SWK-E004");
}

#[tokio::test]
async fn replicas_ticking_the_same_window_create_one_job_per_fire() {
    let env = env().await;
    let make = || {
        let mut schedule = Schedule::new("every5", "*/5 * * * *", "UTC", "sched");
        schedule.payload = json!({"report": "usage"});
        Scheduler::new(env.queue.clone(), vec![schedule]).unwrap()
    };
    let (replica_a, replica_b) = (make(), make());
    let (from, to) = (ts("2024-06-01T12:00:00Z"), ts("2024-06-01T12:30:00Z"));
    let (a, b) = tokio::join!(replica_a.tick(from, to), replica_b.tick(from, to));
    assert_eq!(
        a.unwrap() + b.unwrap(),
        6,
        "12:05 … 12:30: `from` is exclusive, `to` inclusive, and no fire is created twice"
    );
    assert_eq!(
        replica_a.tick(from, to).await.unwrap(),
        0,
        "ticking again is a no-op"
    );
    assert_eq!(
        keys(&env, "sched").await.len(),
        6,
        "one job per fire time across both replicas"
    );
    // Adjacent windows neither lose nor repeat a fire that lands exactly on the boundary.
    assert_eq!(
        replica_a
            .tick(to, ts("2024-06-01T12:40:00Z"))
            .await
            .unwrap(),
        2,
        "12:35 and 12:40"
    );
    assert_eq!(
        replica_b
            .tick(ts("2024-06-01T12:35:00Z"), ts("2024-06-01T12:40:00Z"))
            .await
            .unwrap(),
        0
    );

    // The jobs are ordinary jobs: a worker consumes them with the schedule's payload.
    let payloads = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&payloads);
    let worker = Worker::start(env.queue.clone(), fast("sched"), move |job| {
        let record = Arc::clone(&record);
        async move {
            record
                .lock()
                .unwrap()
                .push((job.idempotency_key.clone().unwrap(), job.payload.clone()));
            Ok(())
        }
    });
    eventually("8 scheduled jobs", Duration::from_secs(10), || async {
        done(&env.queue, "sched").await == 8
    })
    .await;
    {
        let payloads = payloads.lock().unwrap();
        assert!(
            payloads
                .iter()
                .all(|(_, p)| *p == json!({"report": "usage"}))
        );
        assert!(
            payloads
                .iter()
                .any(|(k, _)| *k == key("every5", "2024-06-01T12:05:00Z"))
        );
    }
    worker.drain().await;
}

#[tokio::test]
async fn scheduled_jobs_follow_the_dst_rules_of_their_time_zone() {
    let env = env().await;
    let scheduler = Scheduler::new(
        env.queue.clone(),
        vec![
            Schedule::new("gap", "30 2 * * *", "America/New_York", "dst-gap"),
            Schedule::new("fold", "30 1 * * *", "America/New_York", "dst-fold"),
            Schedule::new("istanbul", "0 9 * * *", "Europe/Istanbul", "dst-tr"),
        ],
    )
    .unwrap();
    // Spring forward: 2024-03-10 02:30 does not exist; the job runs once, at 03:30 EDT.
    scheduler
        .tick(ts("2024-03-09T12:00:00Z"), ts("2024-03-12T12:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        keys(&env, "dst-gap").await,
        [
            key("gap", "2024-03-10T07:30:00Z"),
            key("gap", "2024-03-11T06:30:00Z"),
            key("gap", "2024-03-12T06:30:00Z")
        ]
    );
    assert_eq!(
        keys(&env, "dst-tr").await.len(),
        3,
        "Istanbul has no DST: one job a day"
    );
    // Fall back: 2024-11-03 01:30 happens twice; the job runs once, at the first one.
    scheduler
        .tick(ts("2024-11-02T12:00:00Z"), ts("2024-11-05T12:00:00Z"))
        .await
        .unwrap();
    let fold = keys(&env, "dst-fold").await;
    assert_eq!(
        fold.len(),
        6,
        "three days in March (ordinary) and three in November"
    );
    assert_eq!(
        fold[3..],
        [
            key("fold", "2024-11-03T05:30:00Z"),
            key("fold", "2024-11-04T06:30:00Z"),
            key("fold", "2024-11-05T06:30:00Z")
        ],
        "the repeated 01:30 EST (06:30Z) of 2024-11-03 produced no second job"
    );
}

#[tokio::test]
async fn a_long_outage_is_bounded_not_a_flood() {
    let env = env().await;
    let scheduler = Scheduler::new(
        env.queue.clone(),
        vec![Schedule::new("minutely", "* * * * *", "UTC", "flood")],
    )
    .unwrap();
    // Two days of a per-minute schedule is 2880 fire times; one tick enqueues at most 1000.
    let inserted = scheduler
        .tick(ts("2024-06-01T00:00:00Z"), ts("2024-06-03T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(inserted, 1000);
    assert_eq!(env.queue.stats("flood").await.unwrap().ready, 1000);
}

#[tokio::test]
async fn the_running_scheduler_skips_or_catches_up_and_stops_on_request() {
    let env = env().await;
    let started_at = Timestamp::now().as_second();

    // Skip (the default): nothing that is not due after the start. This expression fires once a year.
    let skip = Scheduler::new(
        env.queue.clone(),
        vec![Schedule::new("yearly", "0 0 1 1 *", "UTC", "skip")],
    )
    .unwrap();
    let stop_skip = CancellationToken::new();
    let skipping = skip.spawn(stop_skip.clone());

    // CatchUpLatest: the latest missed per-minute fire (at most one) is enqueued at once; two replicas still make one job.
    let catch_up = || {
        let mut schedule = Schedule::new("minutely", "* * * * *", "UTC", "catchup");
        schedule.missed = MissedPolicy::CatchUpLatest {
            max_age: Duration::from_secs(600),
        };
        Scheduler::new(env.queue.clone(), vec![schedule]).unwrap()
    };
    let stop = CancellationToken::new();
    let first = catch_up().spawn(stop.clone());
    let second = catch_up().spawn(stop.clone());
    tokio::time::sleep(Duration::from_millis(1500)).await;

    assert!(
        keys(&env, "skip").await.is_empty(),
        "missed fire times are skipped by default"
    );
    let caught: Vec<i64> = keys(&env, "catchup")
        .await
        .iter()
        .map(|k| k.rsplit(':').next().unwrap().parse::<i64>().unwrap())
        .filter(|epoch| *epoch <= started_at)
        .collect();
    assert_eq!(
        caught.len(),
        1,
        "exactly one catch-up job for two replicas: {caught:?}"
    );
    assert_eq!(caught[0] % 60, 0, "a whole-minute fire time");
    assert!(
        started_at - caught[0] < 61,
        "the latest missed minute, not an older one"
    );

    let began = Instant::now();
    stop.cancel();
    stop_skip.cancel();
    for handle in [first, second, skipping] {
        tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .expect("the scheduler stops promptly")
            .unwrap();
    }
    assert!(began.elapsed() < Duration::from_secs(3));
}

// ---------------------------------------------------------------------------------------------------------------------
// install()
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn install_rejects_invalid_workers_and_schedules() {
    let mut app = App::new();
    let mut bad = WorkerConfig::new("mail");
    bad.concurrency = 0;
    let error = steelwake_queue::install(
        &mut app,
        QueueConfig::default(),
        vec![WorkerSpec::new(bad, |_job| async { Ok(()) })],
        vec![],
    )
    .unwrap_err();
    assert_eq!(error.code(), "SWK-E004");
    let mut app = App::new();
    let error = steelwake_queue::install(
        &mut app,
        QueueConfig::default(),
        vec![],
        vec![Schedule::new("s", "nope", "UTC", "q")],
    )
    .unwrap_err();
    assert_eq!(error.code(), "SWK-E004");
}

#[tokio::test]
async fn install_starts_workers_at_build_and_drains_them_when_the_app_closes() {
    let env = env().await;
    let (tx, mut rx) = mpsc::unbounded_channel::<i64>();
    let finished = Arc::new(AtomicUsize::new(0));
    let mut app = App::new();
    steelwake_postgres::install(
        &mut app,
        PostgresConfig::new(env.server.url("postgres")),
        None,
    )
    .unwrap();
    let completed = Arc::clone(&finished);
    steelwake_queue::install(
        &mut app,
        QueueConfig::default(),
        vec![WorkerSpec::new(fast("app"), move |job| {
            let (tx, completed) = (tx.clone(), Arc::clone(&completed));
            async move {
                tx.send(job.id).unwrap();
                tokio::time::sleep(Duration::from_millis(600)).await;
                completed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })],
        vec![],
    )
    .unwrap();
    app.get("/enqueue", |queue: Service<Queue>| async move {
        let queued = queue
            .enqueue("app", &json!({"from": "http"}), EnqueueOptions::default())
            .await?;
        Ok::<_, AppError>(queued.id.to_string())
    })
    .unwrap();
    let running = app.build().await.unwrap();
    let client = TestClient::new(&running);
    let response = client.get("/enqueue").send().await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let id: i64 = response.text().parse().unwrap();
    let delivered = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("the worker started with the app")
        .unwrap();
    assert_eq!(delivered, id);

    // The handler is mid-flight (600 ms). Closing the app must let it finish and record the result before the pool goes away.
    running.close().await;
    assert_eq!(
        finished.load(Ordering::SeqCst),
        1,
        "close() waited for the in-flight job"
    );
    assert_eq!(
        state_of(&env, id).await,
        ("done".to_owned(), 1),
        "and its acknowledgement reached the database"
    );
}
