//! What the embeddings publish in `/metrics` (026 FR-040, FR-045, FR-049): by level, the time each text took; by core,
//! the hits and the bytes of the cache of embedded queries; by provider, its requests; and for the process, the bytes of
//! the loaded models. The counts live in the node's atomics. No metric holds a text or a vector, and the tokens that each
//! database spends are in those of SQL (`teseladb_sql_embedded_tokens_total`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use teseladb_range::metrics::level_label;
use teseladb_types::ModelLevel;

/// The series of the inference threads (FR-082).
mod inference;
pub use inference::{
    inference_busy, inference_job, inference_job_failed, set_inference_memory,
    set_inference_queue_depth,
};

/// The levels, in the order of their label.
const LEVELS: [ModelLevel; 3] = [ModelLevel::Static, ModelLevel::Encoder, ModelLevel::Provider];

/// The upper bounds of the buckets of `teseladb_embed_text_seconds`: in microseconds, and as the label `le` writes
/// them in seconds. The last bucket is `+Inf`.
const TEXT_BUCKETS: [(u64, &str); 10] = [
    (100, "0.0001"),
    (500, "0.0005"),
    (1_000, "0.001"),
    (5_000, "0.005"),
    (10_000, "0.01"),
    (50_000, "0.05"),
    (100_000, "0.1"),
    (500_000, "0.5"),
    (1_000_000, "1"),
    (5_000_000, "5"),
];

/// Microseconds in a second, for the sum of `teseladb_embed_text_seconds`.
const MICROS_PER_SECOND: f64 = 1_000_000.0;

/// A histogram of the time of each text, that any thread may add to.
#[derive(Debug)]
struct TextHistogram {
    /// Each bucket's count, `+Inf` last; not cumulative.
    buckets: [AtomicU64; TEXT_BUCKETS.len() + 1],
    count: AtomicU64,
    sum_micros: AtomicU64,
}

impl TextHistogram {
    const fn new() -> Self {
        Self {
            buckets: [const { AtomicU64::new(0) }; TEXT_BUCKETS.len() + 1],
            count: AtomicU64::new(0),
            sum_micros: AtomicU64::new(0),
        }
    }

    fn observe(&self, micros: u64) {
        let bucket = TEXT_BUCKETS
            .iter()
            .position(|&(bound, _)| micros <= bound)
            .unwrap_or(TEXT_BUCKETS.len());
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_micros.fetch_add(micros, Ordering::Relaxed);
    }

    /// Writes its lines under `name` with the label `level`.
    #[expect(
        clippy::cast_precision_loss,
        reason = "the sum goes out in seconds as a float, the exposition format's number"
    )]
    fn render(&self, out: &mut String, name: &str, level: &str) {
        let mut cumulative = 0;
        for (i, (_, le)) in TEXT_BUCKETS.iter().enumerate() {
            cumulative += self.buckets[i].load(Ordering::Relaxed);
            let _ = writeln!(out, "{name}_bucket{{level=\"{level}\",le=\"{le}\"}} {cumulative}");
        }
        cumulative += self.buckets[TEXT_BUCKETS.len()].load(Ordering::Relaxed);
        let _ = writeln!(out, "{name}_bucket{{level=\"{level}\",le=\"+Inf\"}} {cumulative}");
        let sum = self.sum_micros.load(Ordering::Relaxed) as f64 / MICROS_PER_SECOND;
        let _ = writeln!(out, "{name}_sum{{level=\"{level}\"}} {sum}");
        let count = self.count.load(Ordering::Relaxed);
        let _ = writeln!(out, "{name}_count{{level=\"{level}\"}} {count}");
    }
}

/// `teseladb_embed_text_seconds{level}`, in the order of [`LEVELS`].
static TEXT_SECONDS: [TextHistogram; 3] = [const { TextHistogram::new() }; 3];
/// `teseladb_embed_model_bytes`.
static MODEL_BYTES: AtomicU64 = AtomicU64::new(0);

fn level_slot(level: ModelLevel) -> usize {
    match level {
        ModelLevel::Static => 0,
        ModelLevel::Encoder => 1,
        ModelLevel::Provider => 2,
    }
}

/// Counts a text a model of `level` embedded in `took`.
pub fn text_embedded(level: ModelLevel, took: Duration) {
    let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
    TEXT_SECONDS[level_slot(level)].observe(micros);
}

/// The texts of `level` embedded and their time, in microseconds.
#[must_use]
pub fn texts_of(level: ModelLevel) -> (u64, u64) {
    let h = &TEXT_SECONDS[level_slot(level)];
    (h.count.load(Ordering::Relaxed), h.sum_micros.load(Ordering::Relaxed))
}

/// What the loaded models, with their prepared weights, hold now.
pub fn set_model_bytes(bytes: u64) {
    MODEL_BYTES.store(bytes, Ordering::Relaxed);
}

/// `teseladb_embed_model_prepare_seconds{model}` and `teseladb_embed_model_prepared_bytes{model}`: each `graph`
/// model this process holds prepared, by name, with the seconds its preparation took and its bytes (026 FR-121).
static PREPARED: std::sync::Mutex<BTreeMap<String, (f64, u64)>> =
    std::sync::Mutex::new(BTreeMap::new());

/// Model `name` was prepared in `seconds` and takes `bytes`.
pub fn set_prepared(name: &str, seconds: f64, bytes: u64) {
    let mut all = PREPARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.insert(name.to_owned(), (seconds, bytes));
}

/// The prepared model `name` is no longer held.
pub fn forget_prepared(name: &str) {
    PREPARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(name);
}

/// The seconds of preparation and the bytes of the prepared model `name`, if this process holds it.
#[must_use]
pub fn prepared_of(name: &str) -> Option<(f64, u64)> {
    PREPARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(name).copied()
}

fn prepared_series(out: &mut String) {
    let all = PREPARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let name = "teseladb_embed_model_prepare_seconds";
    let _ = writeln!(out, "# HELP {name} Seconds the preparation of each graph model took.");
    let _ = writeln!(out, "# TYPE {name} gauge");
    for (model, (seconds, _)) in &all {
        let _ = writeln!(out, "{name}{{model=\"{}\"}} {seconds}", escape(model));
    }
    let name = "teseladb_embed_model_prepared_bytes";
    let _ = writeln!(out, "# HELP {name} Bytes of each prepared graph model.");
    let _ = writeln!(out, "# TYPE {name} gauge");
    for (model, (_, bytes)) in &all {
        let _ = writeln!(out, "{name}{{model=\"{}\"}} {bytes}", escape(model));
    }
}

/// What the node counts of the requests to one provider with one answer code: `teseladb_embed_provider_requests_total`,
/// `teseladb_embed_provider_errors_total`, `teseladb_embed_provider_retries_total` and `teseladb_embed_provider_seconds`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProviderCounts {
    /// Requests sent.
    pub requests: u64,
    /// Requests that ended in an error.
    pub errors: u64,
    /// Requests sent again after an error.
    pub retries: u64,
    /// Each bucket's count of the time of the requests, `+Inf` last; not cumulative.
    pub buckets: [u64; TEXT_BUCKETS.len() + 1],
    /// The time of the requests, in microseconds.
    pub sum_micros: u64,
}

/// The counts of each provider (its name, the label `provider`) and answer code (`code`: the HTTP status, or the
/// cause of a request without one: `address`, `timeout` or `connection`). No label holds a key, a text or an endpoint.
static PROVIDERS: std::sync::Mutex<BTreeMap<(String, String), ProviderCounts>> =
    std::sync::Mutex::new(BTreeMap::new());

fn provider_counts(provider: &str, code: &str, f: impl FnOnce(&mut ProviderCounts)) {
    let mut all = PROVIDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(all.entry((provider.to_owned(), code.to_owned())).or_default());
}

/// A request to `provider` answered with `code` in `took`; `error` when it failed.
pub fn provider_request(provider: &str, code: &str, took: Duration, error: bool) {
    let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
    let bucket =
        TEXT_BUCKETS.iter().position(|&(bound, _)| micros <= bound).unwrap_or(TEXT_BUCKETS.len());
    provider_counts(provider, code, |c| {
        c.requests += 1;
        c.errors += u64::from(error);
        c.buckets[bucket] += 1;
        c.sum_micros = c.sum_micros.saturating_add(micros);
    });
}

/// A request to `provider` sent again after an answer `code`.
pub fn provider_retry(provider: &str, code: &str) {
    provider_counts(provider, code, |c| c.retries += 1);
}

/// The counts of `provider` and `code`.
#[must_use]
pub fn provider_counts_of(provider: &str, code: &str) -> ProviderCounts {
    let all = PROVIDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.get(&(provider.to_owned(), code.to_owned())).copied().unwrap_or_default()
}

/// A counter of the providers' series: its name, its help and the count it shows.
type ProviderCounter = (&'static str, &'static str, fn(&ProviderCounts) -> u64);

/// The series of the providers' requests.
#[expect(
    clippy::cast_precision_loss,
    reason = "the sum goes out in seconds as a float, the exposition format's number"
)]
fn provider_series(out: &mut String) {
    let all = PROVIDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let labels =
        |(p, c): &(String, String)| format!("provider=\"{}\",code=\"{}\"", escape(p), escape(c));
    let counters: [ProviderCounter; 3] = [
        (
            "teseladb_embed_provider_requests_total",
            "Requests sent to an embedding provider.",
            |c| c.requests,
        ),
        (
            "teseladb_embed_provider_errors_total",
            "Requests to an embedding provider that failed.",
            |c| c.errors,
        ),
        (
            "teseladb_embed_provider_retries_total",
            "Requests to an embedding provider sent again.",
            |c| c.retries,
        ),
    ];
    for (name, help, value) in counters {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} counter");
        for (k, c) in &all {
            let _ = writeln!(out, "{name}{{{}}} {}", labels(k), value(c));
        }
    }
    let name = "teseladb_embed_provider_seconds";
    let _ = writeln!(out, "# HELP {name} Time of the requests to an embedding provider.");
    let _ = writeln!(out, "# TYPE {name} histogram");
    for (k, c) in &all {
        let l = labels(k);
        let mut cumulative = 0;
        for (i, (_, le)) in TEXT_BUCKETS.iter().enumerate() {
            cumulative += c.buckets[i];
            let _ = writeln!(out, "{name}_bucket{{{l},le=\"{le}\"}} {cumulative}");
        }
        cumulative += c.buckets[TEXT_BUCKETS.len()];
        let _ = writeln!(out, "{name}_bucket{{{l},le=\"+Inf\"}} {cumulative}");
        let _ = writeln!(out, "{name}_sum{{{l}}} {}", c.sum_micros as f64 / MICROS_PER_SECOND);
        let _ = writeln!(out, "{name}_count{{{l}}} {}", c.requests);
    }
}

/// Writes the metrics of the embeddings in the exposition format of `/metrics`.
pub fn render(out: &mut String) {
    let name = "teseladb_embed_text_seconds";
    let _ = writeln!(out, "# HELP {name} Time a model took to embed each text, by level.");
    let _ = writeln!(out, "# TYPE {name} histogram");
    for level in LEVELS {
        TEXT_SECONDS[level_slot(level)].render(out, name, level_label(level));
    }
    let name = "teseladb_embed_model_bytes";
    let _ = writeln!(
        out,
        "# HELP {name} Bytes of the loaded models with their prepared weights.\n# TYPE {name} gauge\n{name} {}",
        MODEL_BYTES.load(Ordering::Relaxed)
    );
    prepared_series(out);
    provider_series(out);
    // None while no provider is configured: the battery without a way out reads it (026 FR-079, SC-017, T192).
    let name = "teseladb_embed_provider_connections_total";
    let _ = writeln!(
        out,
        "# HELP {name} Connections the process tried to open to embedding providers since it started.\n\
         # TYPE {name} counter\n{name} {}",
        crate::embed_outbound::connections_opened()
    );
    inference::inference_series(out);
}

/// `text` as the value of a label: its backslashes, quotes and line ends escaped.
pub(crate) fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 026 T183 (FR-102): the requests to each provider by answer code.
    #[test]
    fn the_providers_have_their_series() {
        let before = rendered();
        for family in [
            "teseladb_embed_provider_requests_total counter",
            "teseladb_embed_provider_errors_total counter",
            "teseladb_embed_provider_retries_total counter",
            "teseladb_embed_provider_seconds histogram",
        ] {
            let line = format!("# TYPE {family}");
            assert_eq!(before.matches(&line).count(), 1, "{line} once in {before}");
        }
        let p = "lane-e026-bc-provider";
        provider_request(p, "200", Duration::from_millis(40), false);
        provider_request(p, "429", Duration::from_millis(2), true);
        provider_retry(p, "429");
        let ok = provider_counts_of(p, "200");
        assert_eq!((ok.requests, ok.errors, ok.retries), (1, 0, 0));
        let limited = provider_counts_of(p, "429");
        assert_eq!((limited.requests, limited.errors, limited.retries), (1, 1, 1));
        let out = rendered();
        for line in [
            format!("teseladb_embed_provider_requests_total{{provider=\"{p}\",code=\"200\"}} 1"),
            format!("teseladb_embed_provider_errors_total{{provider=\"{p}\",code=\"429\"}} 1"),
            format!("teseladb_embed_provider_retries_total{{provider=\"{p}\",code=\"429\"}} 1"),
            format!("teseladb_embed_provider_seconds_count{{provider=\"{p}\",code=\"200\"}} 1"),
            format!(
                "teseladb_embed_provider_seconds_bucket{{provider=\"{p}\",code=\"200\",le=\"0.05\"}} 1"
            ),
            format!(
                "teseladb_embed_provider_seconds_bucket{{provider=\"{p}\",code=\"200\",le=\"0.01\"}} 0"
            ),
        ] {
            assert!(out.lines().any(|l| l == line), "{line} in {out}");
        }
    }

    /// 026 T192 (FR-079, SC-017): the connections the process opened to embedding providers, the count the battery
    /// without a way out reads on each node.
    #[test]
    fn the_connections_to_providers_have_their_series() {
        let name = "teseladb_embed_provider_connections_total";
        let out = rendered();
        assert_eq!(out.matches(&format!("# TYPE {name} counter")).count(), 1, "{out}");
        let line = format!("{name} {}", crate::embed_outbound::connections_opened());
        assert!(out.lines().any(|l| l == line), "{line} in {out}");
    }

    fn rendered() -> String {
        let mut out = String::new();
        render(&mut out);
        out
    }

    /// The contract's names of T110, each family once with its type, and their series even before anything feeds them.
    #[test]
    fn the_metrics_name_every_family_of_the_contract_once() {
        let out = rendered();
        for family in ["teseladb_embed_text_seconds histogram", "teseladb_embed_model_bytes gauge"]
        {
            let line = format!("# TYPE {family}");
            assert_eq!(out.matches(&line).count(), 1, "{line} once in {out}");
        }
        for level in ["1", "2", "3"] {
            let count = format!("teseladb_embed_text_seconds_count{{level=\"{level}\"}} ");
            assert!(out.contains(&count), "{count} in {out}");
        }
        assert!(out.lines().any(|l| l.starts_with("teseladb_embed_model_bytes ")), "{out}");
    }

    #[test]
    fn the_time_of_each_text_falls_in_its_level_and_bucket() {
        let (before, _) = texts_of(ModelLevel::Encoder);
        text_embedded(ModelLevel::Encoder, Duration::from_micros(300));
        text_embedded(ModelLevel::Encoder, Duration::from_secs(9));
        assert!(texts_of(ModelLevel::Encoder).0 >= before + 2);
        let out = rendered();
        let inf = "teseladb_embed_text_seconds_bucket{level=\"2\",le=\"+Inf\"} ";
        let at = |prefix: &str| -> u64 {
            out.lines().find_map(|l| l.strip_prefix(prefix)?.parse().ok()).unwrap_or(0)
        };
        let half_ms = "teseladb_embed_text_seconds_bucket{level=\"2\",le=\"0.0005\"} ";
        assert!(at(half_ms) >= 1 && at(inf) > at(half_ms), "{out}");
    }

    #[test]
    fn the_memory_of_the_models_moves_its_series() {
        set_model_bytes(64 << 20);
        let out = rendered();
        assert!(out.lines().any(|l| l == "teseladb_embed_model_bytes 67108864"), "{out}");
    }
}
