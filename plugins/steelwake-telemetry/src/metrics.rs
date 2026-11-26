//! A small in-process metrics registry with a hard bound on the number of series.
//!
//! Cardinality is the failure mode of metrics: one label fed from raw URLs or user input creates unbounded series
//! and eventually exhausts memory in the process and in whatever scrapes it. The registry therefore
//!
//! * validates metric and label names (`[a-z_][a-z0-9_]*`, bounded length),
//! * truncates label values to [`MAX_LABEL_VALUE_BYTES`],
//! * refuses a new series once `max_series` exist (counted in `steelwake_telemetry_series_dropped_total`, never silently),
//! * and is fed by the HTTP observer only with route **templates**, a closed set of methods and the status code.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;

/// Longest label value kept; longer values are truncated on a character boundary.
pub const MAX_LABEL_VALUE_BYTES: usize = 64;
const MAX_NAME_BYTES: usize = 64;
const MAX_LABELS: usize = 8;

/// Default request-duration buckets in seconds.
pub const DEFAULT_BUCKETS: &[f64] = &[
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

type Labels = Vec<(String, String)>;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Histogram {
    /// Cumulative-by-construction counts per bucket upper bound (plus `+Inf` implied by `count`).
    pub(crate) buckets: Vec<u64>,
    pub(crate) sum: f64,
    pub(crate) count: u64,
}

#[derive(Debug, Default)]
struct State {
    counters: BTreeMap<(String, Labels), u64>,
    histograms: BTreeMap<(String, Labels), Histogram>,
    gauges: BTreeMap<(String, Labels), f64>,
    dropped: u64,
}

/// What an exporter sees: a consistent copy of every series.
#[derive(Debug, Clone, Default)]
pub(crate) struct Snapshot {
    pub(crate) counters: Vec<(String, Labels, u64)>,
    pub(crate) gauges: Vec<(String, Labels, f64)>,
    pub(crate) histograms: Vec<(String, Labels, Histogram)>,
    pub(crate) bounds: Vec<f64>,
}

/// The registry. Cheap to share behind an `Arc`; every method takes `&self`.
#[derive(Debug)]
pub struct Metrics {
    state: Mutex<State>,
    max_series: usize,
    bounds: Vec<f64>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_lowercase() || (i > 0 && b.is_ascii_digit()))
}

fn clean_value(value: &str) -> String {
    if value.len() <= MAX_LABEL_VALUE_BYTES {
        return value.to_owned();
    }
    let mut end = MAX_LABEL_VALUE_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

fn normalise(labels: &[(&str, &str)]) -> Option<Labels> {
    if labels.len() > MAX_LABELS || labels.iter().any(|(k, _)| !valid_name(k)) {
        return None;
    }
    let mut out: Labels = labels
        .iter()
        .map(|(k, v)| ((*k).to_owned(), clean_value(v)))
        .collect();
    out.sort();
    if out.windows(2).any(|w| w[0].0 == w[1].0) {
        return None; // the same label twice
    }
    Some(out)
}

impl Metrics {
    /// A registry holding at most `max_series` series, with histogram `bounds` (strictly increasing, positive, finite).
    pub fn new(max_series: usize, bounds: &[f64]) -> Self {
        Self {
            state: Mutex::new(State::default()),
            max_series,
            bounds: bounds.to_vec(),
        }
    }

    fn series(state: &State) -> usize {
        state.counters.len() + state.histograms.len() + state.gauges.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // A panic while holding the lock cannot leave the maps inconsistent, so a poisoned lock is still usable.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Adds `by` to a counter. Returns `false` if the series was refused (invalid name/labels or the series cap).
    pub fn incr(&self, name: &str, labels: &[(&str, &str)], by: u64) -> bool {
        let (true, Some(labels)) = (valid_name(name), normalise(labels)) else {
            return false;
        };
        let mut state = self.lock();
        let key = (name.to_owned(), labels);
        if let Some(value) = state.counters.get_mut(&key) {
            *value = value.saturating_add(by);
            return true;
        }
        if Self::series(&state) >= self.max_series {
            state.dropped = state.dropped.saturating_add(1);
            return false;
        }
        state.counters.insert(key, by);
        true
    }

    /// Sets a gauge.
    pub fn set(&self, name: &str, labels: &[(&str, &str)], value: f64) -> bool {
        let (true, Some(labels), true) = (valid_name(name), normalise(labels), value.is_finite())
        else {
            return false;
        };
        let mut state = self.lock();
        let key = (name.to_owned(), labels);
        if let Some(slot) = state.gauges.get_mut(&key) {
            *slot = value;
            return true;
        }
        if Self::series(&state) >= self.max_series {
            state.dropped = state.dropped.saturating_add(1);
            return false;
        }
        state.gauges.insert(key, value);
        true
    }

    /// Records one observation (seconds, bytes, …) in a histogram. Negative or non-finite values are refused.
    pub fn observe(&self, name: &str, labels: &[(&str, &str)], value: f64) -> bool {
        let (true, Some(labels), true) = (
            valid_name(name),
            normalise(labels),
            value.is_finite() && value >= 0.0,
        ) else {
            return false;
        };
        let mut state = self.lock();
        let key = (name.to_owned(), labels);
        if !state.histograms.contains_key(&key) {
            if Self::series(&state) >= self.max_series {
                state.dropped = state.dropped.saturating_add(1);
                return false;
            }
            state.histograms.insert(
                key.clone(),
                Histogram {
                    buckets: vec![0; self.bounds.len()],
                    sum: 0.0,
                    count: 0,
                },
            );
        }
        if let Some(h) = state.histograms.get_mut(&key) {
            for (slot, bound) in h.buckets.iter_mut().zip(&self.bounds) {
                if value <= *bound {
                    *slot += 1;
                }
            }
            h.sum += value;
            h.count += 1;
        }
        true
    }

    /// Series currently stored.
    pub fn series_count(&self) -> usize {
        Self::series(&self.lock())
    }

    /// Series refused because the cap was reached.
    pub fn dropped_series(&self) -> u64 {
        self.lock().dropped
    }

    /// The value of one counter series, if it exists (mainly for tests and health summaries).
    pub fn counter(&self, name: &str, labels: &[(&str, &str)]) -> Option<u64> {
        let labels = normalise(labels)?;
        self.lock()
            .counters
            .get(&(name.to_owned(), labels))
            .copied()
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        let state = self.lock();
        Snapshot {
            counters: state
                .counters
                .iter()
                .map(|((n, l), v)| (n.clone(), l.clone(), *v))
                .collect(),
            gauges: state
                .gauges
                .iter()
                .map(|((n, l), v)| (n.clone(), l.clone(), *v))
                .collect(),
            histograms: state
                .histograms
                .iter()
                .map(|((n, l), v)| (n.clone(), l.clone(), v.clone()))
                .collect(),
            bounds: self.bounds.clone(),
        }
    }

    /// Prometheus text exposition format 0.0.4.
    pub fn render_prometheus(&self) -> String {
        let snapshot = self.snapshot();
        let dropped = self.dropped_series();
        let mut out = String::new();
        let mut last = "";
        for (name, labels, value) in &snapshot.counters {
            if name != last {
                let _ = writeln!(out, "# TYPE {name} counter");
                last = name;
            }
            let _ = writeln!(out, "{name}{} {value}", label_text(labels, None));
        }
        let mut last = "";
        for (name, labels, value) in &snapshot.gauges {
            if name != last {
                let _ = writeln!(out, "# TYPE {name} gauge");
                last = name;
            }
            let _ = writeln!(out, "{name}{} {}", label_text(labels, None), number(*value));
        }
        let mut last = "";
        for (name, labels, h) in &snapshot.histograms {
            if name != last {
                let _ = writeln!(out, "# TYPE {name} histogram");
                last = name;
            }
            for (bound, count) in snapshot.bounds.iter().zip(&h.buckets) {
                let _ = writeln!(
                    out,
                    "{name}_bucket{} {count}",
                    label_text(labels, Some(("le", &number(*bound))))
                );
            }
            let _ = writeln!(
                out,
                "{name}_bucket{} {}",
                label_text(labels, Some(("le", "+Inf"))),
                h.count
            );
            let _ = writeln!(
                out,
                "{name}_sum{} {}",
                label_text(labels, None),
                number(h.sum)
            );
            let _ = writeln!(out, "{name}_count{} {}", label_text(labels, None), h.count);
        }
        let _ = writeln!(
            out,
            "# TYPE steelwake_telemetry_series_dropped_total counter"
        );
        let _ = writeln!(out, "steelwake_telemetry_series_dropped_total {dropped}");
        out
    }
}

fn number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn label_text(labels: &Labels, extra: Option<(&str, &str)>) -> String {
    if labels.is_empty() && extra.is_none() {
        return String::new();
    }
    let mut parts: Vec<String> = labels
        .iter()
        .map(|(k, v)| format!("{k}=\"{}\"", escape(v)))
        .collect();
    if let Some((k, v)) = extra {
        parts.push(format!("{k}=\"{}\"", escape(v)));
    }
    format!("{{{}}}", parts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_are_capped_and_the_drop_is_counted() {
        let metrics = Metrics::new(3, DEFAULT_BUCKETS);
        for n in 0..10 {
            metrics.incr("hits", &[("id", &n.to_string())], 1);
        }
        assert_eq!(metrics.series_count(), 3);
        assert_eq!(metrics.dropped_series(), 7);
        // Existing series keep counting after the cap is reached.
        assert!(metrics.incr("hits", &[("id", "0")], 4));
        assert_eq!(metrics.counter("hits", &[("id", "0")]), Some(5));
    }

    #[test]
    fn invalid_names_labels_and_values_are_refused_or_trimmed() {
        let metrics = Metrics::new(10, DEFAULT_BUCKETS);
        assert!(!metrics.incr("Bad-Name", &[], 1));
        assert!(!metrics.incr("ok", &[("Bad Label", "x")], 1));
        assert!(!metrics.incr("ok", &[("a", "1"), ("a", "2")], 1));
        assert!(!metrics.observe("lat", &[], f64::NAN));
        assert!(!metrics.observe("lat", &[], -1.0));
        assert!(metrics.incr("ok", &[("v", &"é".repeat(100))], 1));
        let text = metrics.render_prometheus();
        let line = text.lines().find(|l| l.starts_with("ok{")).unwrap();
        assert!(line.len() < 100, "long label values are truncated: {line}");
    }

    #[test]
    fn exposition_escapes_and_histograms_are_cumulative() {
        let metrics = Metrics::new(10, &[0.1, 1.0]);
        metrics.incr("c", &[("path", "a\"b\\c\nd")], 2);
        metrics.observe("d", &[], 0.05);
        metrics.observe("d", &[], 0.5);
        metrics.observe("d", &[], 5.0);
        let text = metrics.render_prometheus();
        assert!(text.contains("c{path=\"a\\\"b\\\\c\\nd\"} 2"), "{text}");
        assert!(text.contains("d_bucket{le=\"0.1\"} 1"), "{text}");
        assert!(text.contains("d_bucket{le=\"1.0\"} 2"), "{text}");
        assert!(text.contains("d_bucket{le=\"+Inf\"} 3"), "{text}");
        assert!(text.contains("d_count 3"), "{text}");
    }
}
