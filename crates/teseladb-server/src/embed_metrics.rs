//! What the embeddings publish in `/metrics` (026 FR-040, FR-045, FR-049, `contracts/options-metrics.md`): by index,
//! the lag of its embedding in time and in documents, the tokens, passages and clipped texts it embedded and the
//! documents left without a vector ([`teseladb_range::metrics::EmbedIndexSeries`]); by level, the time each text took;
//! by core, the hits and the bytes of the cache of embedded queries; and for the process, the bytes of the loaded
//! models and of the jobs in flight. The process's counts live in the node's atomics. No metric holds a text or a
//! vector.
//!
//! Who feeds each count: the search indexes of the node the series of each index, which their segments count as
//! their jobs embed and `teseladb_wire::commands::search_ops::embed_index_states` gathers with the lag of their last
//! update; the indexer of level 1 (026 T092, with `chunking` T132) the jobs' memory and the time of each text; the
//! cache of embedded queries (T103) its hits and bytes; the loading of the models (T084, prepared `graph` models T313)
//! the models' bytes; the inference threads (T316) and the provider's client (T187) the time of each text of levels 2
//! and 3. Until those land, their values are 0.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use teseladb_meta::catalog::Namespace;
use teseladb_meta::tenants::{DEFAULT_TENANT, split_db};
use teseladb_range::metrics::{EmbedIndexMetrics, EmbedIndexSeries, level_label};
use teseladb_types::ModelLevel;
use teseladb_wire::commands::search_ops::EmbedIndexState;

/// The value of the label `reason` of `teseladb_embed_documents_failed_total` for a text the node's model gave no
/// vector of (`contracts/options-metrics.md`).
pub const FAILED_BY_MODEL: &str = "model";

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
/// Milliseconds in a second, for `teseladb_embed_lag_seconds`.
const MILLIS_PER_SECOND: f64 = 1_000.0;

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

/// The cores whose cache has a series of its own; a core past them shares the last one.
const MOST_CORES: usize = 256;

/// `teseladb_embed_text_seconds{level}`, in the order of [`LEVELS`].
static TEXT_SECONDS: [TextHistogram; 3] = [const { TextHistogram::new() }; 3];
/// `teseladb_embed_query_cache_hits_total{core}`.
static QUERY_CACHE_HITS: [AtomicU64; MOST_CORES] = [const { AtomicU64::new(0) }; MOST_CORES];
/// `teseladb_embed_query_cache_bytes{core}`.
static QUERY_CACHE_BYTES: [AtomicU64; MOST_CORES] = [const { AtomicU64::new(0) }; MOST_CORES];
/// `teseladb_embed_jobs_bytes`.
static JOBS_BYTES: AtomicU64 = AtomicU64::new(0);
/// `teseladb_embed_model_bytes`.
static MODEL_BYTES: AtomicU64 = AtomicU64::new(0);

fn level_slot(level: ModelLevel) -> usize {
    match level {
        ModelLevel::Static => 0,
        ModelLevel::Encoder => 1,
        ModelLevel::Provider => 2,
    }
}

fn core_slot(core: usize) -> usize {
    core.min(MOST_CORES - 1)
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

/// Counts a query whose vector the cache of `core` had.
pub fn query_cache_hit(core: usize) {
    QUERY_CACHE_HITS[core_slot(core)].fetch_add(1, Ordering::Relaxed);
}

/// The hits of the cache of `core`.
#[must_use]
pub fn query_cache_hits(core: usize) -> u64 {
    QUERY_CACHE_HITS[core_slot(core)].load(Ordering::Relaxed)
}

/// What the cache of embedded queries of `core` holds now.
pub fn set_query_cache_bytes(core: usize, bytes: u64) {
    QUERY_CACHE_BYTES[core_slot(core)].store(bytes, Ordering::Relaxed);
}

/// An embedding job took `bytes` more.
pub fn job_memory_taken(bytes: u64) {
    JOBS_BYTES.fetch_add(bytes, Ordering::Relaxed);
}

/// An embedding job gave back `bytes`.
pub fn job_memory_released(bytes: u64) {
    let _ = JOBS_BYTES
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| Some(b.saturating_sub(bytes)));
}

/// The bytes of the embedding jobs in flight.
#[must_use]
pub fn jobs_bytes() -> u64 {
    JOBS_BYTES.load(Ordering::Relaxed)
}

/// What the loaded models, with their prepared weights, hold now.
pub fn set_model_bytes(bytes: u64) {
    MODEL_BYTES.store(bytes, Ordering::Relaxed);
}

/// The level of `model` for the label `level`: the one `levels`, the catalog of embedding models, gives it, and a
/// provider's for a model the catalog lacks. Without the catalog, a name with `/` is a model of the cluster, taken as
/// level 1, and any other a provider's.
fn level_of(model: &str, levels: Option<&BTreeMap<String, ModelLevel>>) -> ModelLevel {
    match levels {
        Some(levels) => levels.get(model).copied().unwrap_or(ModelLevel::Provider),
        None if model.contains('/') => ModelLevel::Static,
        None => ModelLevel::Provider,
    }
}

/// The series of the indexes whose embedding `states` holds (026 FR-045): each named by its collection's tenant
/// (`tenant_name` of its number; empty for the default tenant), database without the tenant's prefix and name, as
/// `collections` has them by number, with the level of its first model. An index whose collection is not in
/// `collections` (dropped) or whose tenant has no name yet has no series.
pub fn series_of(
    states: &[EmbedIndexState],
    collections: &BTreeMap<u32, Namespace>,
    tenant_name: impl Fn(u32) -> Option<String>,
    levels: Option<&BTreeMap<String, ModelLevel>>,
) -> Vec<EmbedIndexSeries> {
    states
        .iter()
        .filter_map(|s| {
            let ns = collections.get(&s.collection)?;
            let (tenant, db) = split_db(&ns.db);
            let tenant = match tenant {
                DEFAULT_TENANT => String::new(),
                t => tenant_name(t)?,
            };
            let model = s.models.first().map_or("", String::as_str);
            Some(EmbedIndexSeries {
                tenant,
                db: db.to_owned(),
                coll: ns.coll.clone(),
                index: s.index.clone(),
                level: level_of(model, levels),
                metrics: EmbedIndexMetrics {
                    lag_ms: s.lag_ms,
                    lag_documents: s.lag_documents,
                    tokens: s.tally.tokens,
                    passages: s.tally.passages,
                    texts_clipped: s.tally.texts_clipped,
                    documents_failed: s.tally.documents_failed,
                    passages_indexed: s.passages_indexed,
                },
            })
        })
        .collect()
}

/// Writes the metrics of the embeddings in the exposition format of `/metrics`: the series of `indexes` (the lag of
/// at most [`crate::archive_metrics::MOST_COLLECTIONS`], the most behind first, and the counts of all) and those of the
/// first `cores` cores.
pub fn render(out: &mut String, cores: usize, indexes: &[EmbedIndexSeries]) {
    index_series(out, indexes);
    let name = "teseladb_embed_text_seconds";
    let _ = writeln!(out, "# HELP {name} Time a model took to embed each text, by level.");
    let _ = writeln!(out, "# TYPE {name} histogram");
    for level in LEVELS {
        TEXT_SECONDS[level_slot(level)].render(out, name, level_label(level));
    }
    let cores = cores.min(MOST_CORES);
    let by_core = [
        (
            "teseladb_embed_query_cache_hits_total",
            "Queries whose vector the core's cache of embedded queries had.",
            "counter",
            &QUERY_CACHE_HITS,
        ),
        (
            "teseladb_embed_query_cache_bytes",
            "Bytes the core's cache of embedded queries holds.",
            "gauge",
            &QUERY_CACHE_BYTES,
        ),
    ];
    for (name, help, kind, values) in by_core {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
        for (core, value) in values.iter().take(cores).enumerate() {
            let _ = writeln!(out, "{name}{{core=\"{core}\"}} {}", value.load(Ordering::Relaxed));
        }
    }
    for (name, help, value) in [
        ("teseladb_embed_jobs_bytes", "Bytes of the embedding jobs in flight.", jobs_bytes()),
        (
            "teseladb_embed_model_bytes",
            "Bytes of the loaded models with their prepared weights.",
            MODEL_BYTES.load(Ordering::Relaxed),
        ),
    ] {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}");
    }
}

/// The four labels that name the index of `s`: `tenant`, `db`, `coll` and `index`, escaped.
fn index_labels(s: &EmbedIndexSeries) -> String {
    use crate::sql::metrics::escape;
    let (tenant, db, coll, index) =
        (escape(&s.tenant), escape(&s.db), escape(&s.coll), escape(&s.index));
    format!("tenant=\"{tenant}\",db=\"{db}\",coll=\"{coll}\",index=\"{index}\"")
}

/// The series of each index: the lag of at most [`crate::archive_metrics::MOST_COLLECTIONS`] of them, the most behind
/// first, and the counts of every index, which the backend of TeselaDB Cloud bills from
/// (`contracts/options-metrics.md`).
#[expect(
    clippy::cast_precision_loss,
    reason = "the lag goes out in seconds as a float, the exposition format's number"
)]
fn index_series(out: &mut String, indexes: &[EmbedIndexSeries]) {
    let mut named: Vec<(String, &EmbedIndexSeries)> =
        indexes.iter().map(|s| (index_labels(s), s)).collect();
    named.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.level.cmp(&b.1.level)));
    let mut behind: Vec<&(String, &EmbedIndexSeries)> = named.iter().collect();
    behind.sort_by(|a, b| b.1.metrics.lag_ms.cmp(&a.1.metrics.lag_ms).then_with(|| a.0.cmp(&b.0)));
    behind.truncate(crate::archive_metrics::MOST_COLLECTIONS);
    let name = "teseladb_embed_lag_seconds";
    let _ = writeln!(out, "# HELP {name} How far behind its writes the embedding of the index is.");
    let _ = writeln!(out, "# TYPE {name} gauge");
    for (l, s) in &behind {
        let _ = writeln!(out, "{name}{{{l}}} {}", s.metrics.lag_ms as f64 / MILLIS_PER_SECOND);
    }
    let name = "teseladb_embed_lag_documents";
    let _ = writeln!(
        out,
        "# HELP {name} Documents of the index written and still without their vector."
    );
    let _ = writeln!(out, "# TYPE {name} gauge");
    for (l, s) in &behind {
        let _ = writeln!(out, "{name}{{{l}}} {}", s.metrics.lag_documents);
    }
    let counters = [
        ("teseladb_embed_tokens_total", "Tokens the index embedded."),
        ("teseladb_embed_passages_total", "Passages the index embedded."),
        (
            "teseladb_embed_texts_clipped_total",
            "Texts of the index cut at its model's longest input.",
        ),
    ];
    for (i, (name, help)) in counters.into_iter().enumerate() {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} counter");
        for (l, s) in &named {
            let m = s.metrics;
            let value = [m.tokens, m.passages, m.texts_clipped][i];
            let level = level_label(s.level);
            let _ = writeln!(out, "{name}{{{l},level=\"{level}\"}} {value}");
        }
    }
    let name = "teseladb_embed_documents_failed_total";
    let _ = writeln!(out, "# HELP {name} Documents of the index with a text that gave no vector.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for (l, s) in &named {
        let n = s.metrics.documents_failed;
        let _ = writeln!(out, "{name}{{{l},reason=\"{FAILED_BY_MODEL}\"}} {n}");
    }
    // What `maxPassagesPerIndex` of 021 `quotas.md` reads: each node that serves the index holds all its passages.
    let name = "teseladb_embed_passages_indexed";
    let _ = writeln!(out, "# HELP {name} Passages the index holds now on this node.");
    let _ = writeln!(out, "# TYPE {name} gauge");
    for (l, s) in &named {
        let _ = writeln!(out, "{name}{{{l}}} {}", s.metrics.passages_indexed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_wire::commands::search_ops::EmbedTally;

    fn index(ns: &str, name: &str, level: ModelLevel, lag_ms: u64) -> EmbedIndexSeries {
        let (db, coll) = ns.split_once('.').expect("db.coll");
        EmbedIndexSeries {
            tenant: "acme".to_owned(),
            db: db.to_owned(),
            coll: coll.to_owned(),
            index: name.to_owned(),
            level,
            metrics: EmbedIndexMetrics {
                lag_ms,
                lag_documents: 7,
                tokens: 1_200,
                passages: 9,
                texts_clipped: 2,
                documents_failed: 3,
                passages_indexed: 8,
            },
        }
    }

    fn rendered(cores: usize, indexes: &[EmbedIndexSeries]) -> String {
        let mut out = String::new();
        render(&mut out, cores, indexes);
        out
    }

    /// The contract's names of T110, each family once with its type, and a series of the process's and of each
    /// core's even before anything feeds them.
    #[test]
    fn the_metrics_name_every_family_of_the_contract_once() {
        let out = rendered(2, &[]);
        for family in [
            "teseladb_embed_lag_seconds gauge",
            "teseladb_embed_lag_documents gauge",
            "teseladb_embed_tokens_total counter",
            "teseladb_embed_passages_total counter",
            "teseladb_embed_texts_clipped_total counter",
            "teseladb_embed_documents_failed_total counter",
            "teseladb_embed_passages_indexed gauge",
            "teseladb_embed_text_seconds histogram",
            "teseladb_embed_query_cache_hits_total counter",
            "teseladb_embed_query_cache_bytes gauge",
            "teseladb_embed_jobs_bytes gauge",
            "teseladb_embed_model_bytes gauge",
        ] {
            let line = format!("# TYPE {family}");
            assert_eq!(out.matches(&line).count(), 1, "{line} once in {out}");
        }
        for core in ["0", "1"] {
            for name in
                ["teseladb_embed_query_cache_hits_total", "teseladb_embed_query_cache_bytes"]
            {
                let series = format!("{name}{{core=\"{core}\"}} ");
                assert!(out.contains(&series), "{series} in {out}");
            }
        }
        assert!(!out.contains("core=\"2\""), "only the node's cores: {out}");
        for level in ["1", "2", "3"] {
            let count = format!("teseladb_embed_text_seconds_count{{level=\"{level}\"}} ");
            assert!(out.contains(&count), "{count} in {out}");
        }
        for name in ["teseladb_embed_jobs_bytes", "teseladb_embed_model_bytes"] {
            assert!(out.lines().any(|l| l.starts_with(&format!("{name} "))), "{name} in {out}");
        }
    }

    #[test]
    fn each_index_has_its_lag_in_seconds_and_its_counts_by_level() {
        let out = rendered(1, &[index("app.docs", "semantic", ModelLevel::Static, 1_500)]);
        let labels = "tenant=\"acme\",db=\"app\",coll=\"docs\",index=\"semantic\"";
        for line in [
            format!("teseladb_embed_lag_seconds{{{labels}}} 1.5"),
            format!("teseladb_embed_lag_documents{{{labels}}} 7"),
            format!("teseladb_embed_tokens_total{{{labels},level=\"1\"}} 1200"),
            format!("teseladb_embed_passages_total{{{labels},level=\"1\"}} 9"),
            format!("teseladb_embed_texts_clipped_total{{{labels},level=\"1\"}} 2"),
            format!(
                "teseladb_embed_documents_failed_total{{{labels},reason=\"{FAILED_BY_MODEL}\"}} 3"
            ),
            format!("teseladb_embed_passages_indexed{{{labels}}} 8"),
        ] {
            assert!(out.lines().any(|l| l == line), "{line} in {out}");
        }
    }

    /// What the search indexes of tenant `acme` (1), of the default tenant and of tenant 2, which has no name here,
    /// embedded, and of an index whose collection the catalog no longer has.
    fn states() -> Vec<EmbedIndexState> {
        let state = |collection: u32, index: &str, model: &str| EmbedIndexState {
            collection,
            index: index.to_owned(),
            models: vec![model.to_owned(), "other/model".to_owned()],
            tally: EmbedTally { tokens: 40, passages: 4, texts_clipped: 1, documents_failed: 2 },
            passages_indexed: 3,
            lag_ms: 250,
            lag_documents: 6,
        };
        vec![
            state(10, "semantic", teseladb_names::MODEL_STATIC_MULTILINGUAL_1),
            state(11, "deep", teseladb_names::MODEL_ENCODER_EN_1),
            state(12, "hosted", "hosted-lite"),
            state(13, "lost", teseladb_names::MODEL_STATIC_EN_1),
        ]
    }

    fn collections() -> BTreeMap<u32, Namespace> {
        let ns = |db: String, coll: &str| Namespace { db, coll: coll.to_owned() };
        let qualified = teseladb_meta::tenants::qualified_db;
        BTreeMap::from([
            (10, ns(qualified(1, "shop"), "items")),
            (11, ns("app".to_owned(), "notes")),
            (12, ns(qualified(2, "shop"), "items")),
        ])
    }

    /// 026 FR-045: each index's series name its collection's tenant by name (empty for the default tenant),
    /// database without the tenant's prefix and collection, with the level of its first model in the catalog of
    /// embedding models (a model the catalog lacks is a provider's) and what its embedding did. An index whose
    /// tenant has no name yet, or whose collection the catalog no longer has, has no series.
    #[test]
    fn each_index_takes_its_labels_from_the_catalog() {
        let levels = BTreeMap::from([
            (teseladb_names::MODEL_STATIC_MULTILINGUAL_1.to_owned(), ModelLevel::Static),
            (teseladb_names::MODEL_ENCODER_EN_1.to_owned(), ModelLevel::Encoder),
        ]);
        let tenant_name = |t: u32| (t == 1).then(|| "acme".to_owned());
        let all = series_of(&states(), &collections(), tenant_name, Some(&levels));
        let metrics = EmbedIndexMetrics {
            lag_ms: 250,
            lag_documents: 6,
            tokens: 40,
            passages: 4,
            texts_clipped: 1,
            documents_failed: 2,
            passages_indexed: 3,
        };
        let series = |tenant: &str, db: &str, coll: &str, index: &str, level| EmbedIndexSeries {
            tenant: tenant.to_owned(),
            db: db.to_owned(),
            coll: coll.to_owned(),
            index: index.to_owned(),
            level,
            metrics,
        };
        assert_eq!(
            all,
            [
                series("acme", "shop", "items", "semantic", ModelLevel::Static),
                series("", "app", "notes", "deep", ModelLevel::Encoder),
            ]
        );
        let out = rendered(1, &all);
        let line = "teseladb_embed_tokens_total{tenant=\"acme\",db=\"shop\",coll=\"items\",index=\"semantic\",level=\"1\"} 40";
        assert!(out.lines().any(|l| l == line), "{line} in {out}");
    }

    /// Without the catalog of embedding models, a model of the cluster (a name with `/`) is taken as level 1 and any
    /// other as a provider's.
    #[test]
    fn without_the_catalog_the_level_comes_from_the_name() {
        let names = |t: u32| Some(format!("t{t}"));
        let all = series_of(&states(), &collections(), names, None);
        let levels: Vec<(&str, ModelLevel)> =
            all.iter().map(|s| (s.index.as_str(), s.level)).collect();
        assert_eq!(
            levels,
            [
                ("semantic", ModelLevel::Static),
                ("deep", ModelLevel::Static),
                ("hosted", ModelLevel::Provider)
            ]
        );
        assert_eq!(all[2].tenant, "t2");
    }

    #[test]
    fn the_labels_of_an_index_are_escaped() {
        let mut odd = index("a\"b.c\\d", "x\ny", ModelLevel::Provider, 0);
        odd.tenant = "t\"1".to_owned();
        let out = rendered(1, &[odd]);
        let labels = "tenant=\"t\\\"1\",db=\"a\\\"b\",coll=\"c\\\\d\",index=\"x\\ny\"";
        let line = format!("teseladb_embed_lag_documents{{{labels}}} 7");
        assert!(out.lines().any(|l| l == line), "{line} in {out}");
    }

    /// The default tenant has no name: its indexes carry the label `tenant` empty.
    #[test]
    fn an_index_of_the_default_tenant_has_an_empty_tenant() {
        let mut own = index("app.docs", "semantic", ModelLevel::Static, 0);
        own.tenant = String::new();
        let out = rendered(1, &[own]);
        let line = "teseladb_embed_tokens_total{tenant=\"\",db=\"app\",coll=\"docs\",index=\"semantic\",level=\"1\"} 1200";
        assert!(out.lines().any(|l| l == line), "{line} in {out}");
    }

    /// The per-collection limit of the series holds for the lag only: the indexes most behind are the ones named. The
    /// counters the backend bills from are published for every index.
    #[test]
    fn only_the_lag_is_limited_to_the_indexes_most_behind() {
        let most = crate::archive_metrics::MOST_COLLECTIONS;
        let mut all: Vec<EmbedIndexSeries> = (0..most + 20)
            .map(|i| index("app.c", &format!("i{i}"), ModelLevel::Static, 10))
            .collect();
        all.push(index("app.c", "behind", ModelLevel::Encoder, 99_000));
        let out = rendered(1, &all);
        let count =
            |name: &str| out.lines().filter(|l| l.starts_with(&format!("{name}{{"))).count();
        assert_eq!(count("teseladb_embed_lag_seconds"), most, "{out}");
        assert_eq!(count("teseladb_embed_lag_documents"), most, "{out}");
        let behind =
            "teseladb_embed_lag_seconds{tenant=\"acme\",db=\"app\",coll=\"c\",index=\"behind\"} 99";
        assert!(out.lines().any(|l| l == behind), "{out}");
        for name in [
            "teseladb_embed_tokens_total",
            "teseladb_embed_passages_total",
            "teseladb_embed_texts_clipped_total",
            "teseladb_embed_passages_indexed",
        ] {
            assert_eq!(count(name), all.len(), "{name} for every index: {out}");
        }
    }

    #[test]
    fn the_time_of_each_text_falls_in_its_level_and_bucket() {
        let (before, _) = texts_of(ModelLevel::Encoder);
        text_embedded(ModelLevel::Encoder, Duration::from_micros(300));
        text_embedded(ModelLevel::Encoder, Duration::from_secs(9));
        assert!(texts_of(ModelLevel::Encoder).0 >= before + 2);
        let out = rendered(1, &[]);
        let inf = "teseladb_embed_text_seconds_bucket{level=\"2\",le=\"+Inf\"} ";
        let at = |prefix: &str| -> u64 {
            out.lines().find_map(|l| l.strip_prefix(prefix)?.parse().ok()).unwrap_or(0)
        };
        let half_ms = "teseladb_embed_text_seconds_bucket{level=\"2\",le=\"0.0005\"} ";
        assert!(at(half_ms) >= 1 && at(inf) > at(half_ms), "{out}");
    }

    #[test]
    fn the_process_counts_move_their_series() {
        query_cache_hit(5);
        query_cache_hit(5);
        assert!(query_cache_hits(5) >= 2);
        set_query_cache_bytes(5, 4_096);
        set_model_bytes(64 << 20);
        let out = rendered(6, &[]);
        assert!(out.lines().any(|l| l == "teseladb_embed_query_cache_bytes{core=\"5\"} 4096"));
        assert!(out.lines().any(|l| l == "teseladb_embed_model_bytes 67108864"), "{out}");
        job_memory_taken(1_000);
        assert!(jobs_bytes() >= 1_000);
        job_memory_released(1_000);
        job_memory_released(u64::MAX);
        assert_eq!(jobs_bytes(), 0, "a release never goes below zero");
    }
}
