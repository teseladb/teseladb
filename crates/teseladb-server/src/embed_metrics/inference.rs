//! The series of the inference threads (026 FR-082, FR-102, `contracts/options-metrics.md`, «Métricas»):
//! `teseladb_inference_busy_seconds_total` and `teseladb_inference_memory_bytes` by thread,
//! `teseladb_inference_queue_depth` by queue, `teseladb_inference_jobs_total` and `teseladb_inference_job_seconds` by
//! model and queue, and `teseladb_inference_jobs_failed_total` by model and reason.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::inference_pool::{JobFailure, QueueKind};

#[derive(Default)]
struct Counts {
    /// Seconds each thread worked, and the bytes it holds reserved, by thread.
    threads: BTreeMap<usize, (f64, u64)>,
    /// The jobs waiting in each queue.
    depth: BTreeMap<QueueKind, usize>,
    /// The jobs run and their seconds, by model and queue.
    jobs: BTreeMap<(String, QueueKind), (u64, f64)>,
    /// The jobs failed, by model and reason.
    failed: BTreeMap<(String, JobFailure), u64>,
}

static COUNTS: Mutex<Option<Counts>> = Mutex::new(None);

fn with(f: impl FnOnce(&mut Counts)) {
    let mut c = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    f(c.get_or_insert_with(Counts::default));
}

/// Thread `thread` worked `took` more.
pub fn inference_busy(thread: usize, took: Duration) {
    with(|c| c.threads.entry(thread).or_default().0 += took.as_secs_f64());
}

/// Thread `thread` holds `bytes` reserved now.
pub fn set_inference_memory(thread: usize, bytes: u64) {
    with(|c| c.threads.entry(thread).or_default().1 = bytes);
}

/// `queue` has `depth` jobs waiting now.
pub fn set_inference_queue_depth(queue: QueueKind, depth: usize) {
    with(|c| {
        c.depth.insert(queue, depth);
    });
}

/// A job of `model` from `queue` ran for `seconds`.
pub fn inference_job(model: &str, queue: QueueKind, seconds: f64) {
    with(|c| {
        let j = c.jobs.entry((model.to_owned(), queue)).or_default();
        j.0 += 1;
        j.1 += seconds;
    });
}

/// A job of `model` failed with `why`.
pub fn inference_job_failed(model: &str, why: JobFailure) {
    with(|c| *c.failed.entry((model.to_owned(), why)).or_default() += 1);
}

/// Writes the series of the inference threads.
pub(super) fn inference_series(out: &mut String) {
    use crate::sql::metrics::escape;
    let c = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    let empty = Counts::default();
    let c = c.as_ref().unwrap_or(&empty);
    let head = |out: &mut String, name: &str, help: &str, kind: &str| {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
    };
    let name = "teseladb_inference_busy_seconds_total";
    head(out, name, "Seconds each inference thread worked.", "counter");
    for (t, (busy, _)) in &c.threads {
        let _ = writeln!(out, "{name}{{thread=\"{t}\"}} {busy}");
    }
    let name = "teseladb_inference_memory_bytes";
    head(out, name, "Bytes each inference thread holds reserved.", "gauge");
    for (t, (_, bytes)) in &c.threads {
        let _ = writeln!(out, "{name}{{thread=\"{t}\"}} {bytes}");
    }
    let name = "teseladb_inference_queue_depth";
    head(out, name, "Jobs waiting in each queue of the inference threads.", "gauge");
    for queue in [QueueKind::Query, QueueKind::Indexing] {
        let depth = c.depth.get(&queue).copied().unwrap_or(0);
        let _ = writeln!(out, "{name}{{queue=\"{}\"}} {depth}", queue.label());
    }
    let (total, seconds) = ("teseladb_inference_jobs_total", "teseladb_inference_job_seconds");
    head(out, total, "Jobs the inference threads ran, by model and queue.", "counter");
    for ((model, queue), (n, _)) in &c.jobs {
        let _ =
            writeln!(out, "{total}{{model=\"{}\",queue=\"{}\"}} {n}", escape(model), queue.label());
    }
    head(
        out,
        seconds,
        "Seconds of the jobs of the inference threads, by model and queue.",
        "summary",
    );
    for ((model, queue), (n, s)) in &c.jobs {
        let labels = format!("model=\"{}\",queue=\"{}\"", escape(model), queue.label());
        let _ = writeln!(out, "{seconds}_sum{{{labels}}} {s}\n{seconds}_count{{{labels}}} {n}");
    }
    let name = "teseladb_inference_jobs_failed_total";
    head(out, name, "Jobs of the inference threads that failed, by model and reason.", "counter");
    for ((model, why), n) in &c.failed {
        let _ =
            writeln!(out, "{name}{{model=\"{}\",reason=\"{}\"}} {n}", escape(model), why.label());
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_series_of_the_inference_threads_are_written() {
        inference_busy(0, Duration::from_millis(1500));
        set_inference_memory(0, 0);
        set_inference_queue_depth(QueueKind::Query, 3);
        inference_job("acme/m", QueueKind::Indexing, 0.25);
        inference_job_failed("acme/m", JobFailure::Memory);
        let mut out = String::new();
        inference_series(&mut out);
        for line in [
            "teseladb_inference_busy_seconds_total{thread=\"0\"}",
            "teseladb_inference_memory_bytes{thread=\"0\"} 0",
            "teseladb_inference_queue_depth{queue=\"query\"} 3",
            "teseladb_inference_queue_depth{queue=\"indexing\"} 0",
            "teseladb_inference_jobs_total{model=\"acme/m\",queue=\"indexing\"}",
            "teseladb_inference_job_seconds_count{model=\"acme/m\",queue=\"indexing\"}",
            "teseladb_inference_jobs_failed_total{model=\"acme/m\",reason=\"memory\"}",
        ] {
            assert!(out.contains(line), "{line} in {out}");
        }
    }
}
