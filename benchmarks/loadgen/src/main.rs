//! A small closed-loop HTTP/1.1 load generator (separate process; keep-alive connections; no pipelining).
//!
//! Usage: loadgen --port 8080 --path /json [--method POST --body '{"a":1}'] [--connections 64] [--duration 10] [--warmup 3]
//!        [--threads 4]
//!
//! Prints one JSON object. Latency is measured per request from "start writing" to "body fully read". Closed loop: a slow server
//! slows the offered load (coordinated omission); percentiles describe service time under N concurrent connections, not
//! latency under a fixed arrival rate.

use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

struct Args {
    port: u16,
    path: String,
    method: String,
    body: Option<String>,
    connections: usize,
    duration: f64,
    warmup: f64,
    threads: usize,
}

fn parse() -> Args {
    let mut a = Args { port: 8080, path: "/".into(), method: "GET".into(), body: None, connections: 64, duration: 10.0, warmup: 3.0, threads: 4 };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it.next().unwrap_or_default();
        match flag.as_str() {
            "--port" => a.port = value.parse().unwrap(),
            "--path" => a.path = value,
            "--method" => a.method = value,
            "--body" => a.body = Some(value),
            "--connections" => a.connections = value.parse().unwrap(),
            "--duration" => a.duration = value.parse().unwrap(),
            "--warmup" => a.warmup = value.parse().unwrap(),
            "--threads" => a.threads = value.parse().unwrap(),
            other => panic!("unknown flag {other}"),
        }
    }
    a
}

#[derive(Default)]
struct Stats {
    latencies_us: Vec<u32>,
    statuses: std::collections::BTreeMap<u16, u64>,
    errors: u64,
}

async fn worker(args: &Args, warm_end: Instant, end: Instant) -> Stats {
    let mut stats = Stats::default();
    let Ok(stream) = TcpStream::connect(("127.0.0.1", args.port)).await else {
        stats.errors += 1;
        return stats;
    };
    let _ = stream.set_nodelay(true);
    let Ok((mut sender, connection)) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await else {
        stats.errors += 1;
        return stats;
    };
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let body = args.body.clone().unwrap_or_default();
    while Instant::now() < end {
        let request = Request::builder()
            .method(args.method.as_str())
            .uri(&args.path)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(body.clone())))
            .unwrap();
        let started = Instant::now();
        let outcome = async {
            let response = sender.send_request(request).await?;
            let status = response.status().as_u16();
            response.into_body().collect().await?;
            Ok::<u16, hyper::Error>(status)
        }
        .await;
        let elapsed = started.elapsed();
        match outcome {
            Ok(status) if started >= warm_end => {
                stats.latencies_us.push(u32::try_from(elapsed.as_micros()).unwrap_or(u32::MAX));
                *stats.statuses.entry(status).or_default() += 1;
            }
            Ok(_) => {}
            Err(_) => {
                if started >= warm_end {
                    stats.errors += 1;
                }
                return stats; // the connection is gone; do not hide it by reconnecting
            }
        }
    }
    stats
}

fn main() {
    let args = std::sync::Arc::new(parse());
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(args.threads).enable_all().build().unwrap();
    let report = runtime.block_on(async {
        let start = Instant::now();
        let warm_end = start + Duration::from_secs_f64(args.warmup);
        let end = warm_end + Duration::from_secs_f64(args.duration);
        let mut tasks = Vec::new();
        for _ in 0..args.connections {
            let args = args.clone();
            tasks.push(tokio::spawn(async move { worker(&args, warm_end, end).await }));
        }
        let mut all = Stats::default();
        for task in tasks {
            let s = task.await.unwrap();
            all.latencies_us.extend(s.latencies_us);
            all.errors += s.errors;
            for (k, v) in s.statuses {
                *all.statuses.entry(k).or_default() += v;
            }
        }
        all
    });
    let mut lat = report.latencies_us;
    lat.sort_unstable();
    let n = lat.len();
    let pct = |p: f64| -> u32 {
        if n == 0 { 0 } else { lat[(((n as f64) * p).ceil() as usize).saturating_sub(1).min(n - 1)] }
    };
    let mean = if n == 0 { 0.0 } else { lat.iter().map(|v| f64::from(*v)).sum::<f64>() / n as f64 };
    let out = serde_json::json!({
        "requests": n,
        "errors": report.errors,
        "statuses": report.statuses,
        "duration_s": args.duration,
        "rps": n as f64 / args.duration,
        "latency_us": {"mean": mean, "p50": pct(0.50), "p95": pct(0.95), "p99": pct(0.99), "max": lat.last().copied().unwrap_or(0)},
        "connections": args.connections,
        "loadgen_threads": args.threads,
        "path": args.path,
        "method": args.method,
    });
    println!("{out}");
}
