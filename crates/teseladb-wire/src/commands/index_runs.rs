//! An aggregation read by an index whose documents lie together, folded on the cores (010
//! FR-034): the coordinator reads the entries of the index scan alone and, in each partition of
//! the collection (D-186), sends the span from the lowest to the highest of their document keys
//! to its core with the program. The `$match`es of the program decide every document of the
//! span, so the answer is the one of the index plan whatever else the span holds.
//!
//! A span that holds much else would cost more than bringing its documents one by one: each
//! goes with a cap of documents examined ([`Run::most`]), and one that passes it leaves the
//! aggregation to its index plan. The indexes whose spans did so are remembered for a while
//! ([`RunsMemo`]), so that an index whose documents lie apart pays the attempt once in many.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_keys::space;

/// The fewest document keys of an index scan whose spans are folded on the cores: fewer are
/// brought in one batch for less than a round to the cores costs.
pub(crate) const FEWEST_KEYS: usize = 64;

/// The documents a span's cores may examine for each of its keys: with more, half of what they
/// read is not of the index scan, and bringing its documents costs less (a document folded on
/// its core took 1.1 µs of CPU and one brought to the connection's thread 1.7, 002 runs m2c
/// and m2p).
pub(crate) const EXAMINED_A_KEY: usize = 2;

/// Documents a span may hold over that: a span of few keys reads the block it starts in and
/// the one it ends in whatever they hold.
pub(crate) const EXAMINED_OVER: usize = 256;

/// The aggregations by an index that do not try its spans after one of them passed its cap.
const SKIPPED_AFTER_SPREAD: u32 = 64;

/// The variable a diagnosis run sets to `off` to read every aggregation by an index with its
/// index plan, as before these spans: one binary then measures both ways.
pub const RUNS_ENV: &str = "TESELADB_INDEX_RUNS";

/// Whether the value of [`RUNS_ENV`] leaves the spans on: anything but `off`.
fn on_by(env: Option<&str>) -> bool {
    env.map(str::trim) != Some("off")
}

/// What the node read from [`RUNS_ENV`] and from [`ENTRIES_ENV`] when it started.
static RUNS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static ENTRIES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Sets the two switches from the values of their variables. The node calls it once when it starts, with what
/// its environment says: this crate is logic and reads no environment. A process that never calls it (the tests,
/// the simulator) leaves both on.
pub fn configure(runs: Option<&str>, entries: Option<&str>) {
    let _ = RUNS.set(on_by(runs));
    let _ = ENTRIES.set(on_by(entries));
}

/// Whether this process folds the spans of index scans ([`RUNS_ENV`]).
pub(crate) fn on() -> bool {
    RUNS.get().copied().unwrap_or(true)
}

/// The variable a diagnosis run sets to `off` so that the coordinator reads the entries of
/// every index scan itself before it sends the spans of their documents, as before the cores
/// read them ([`RunsOf::Index`]): one binary then measures both ways.
pub const ENTRIES_ENV: &str = "TESELADB_INDEX_ENTRIES_ON_CORES";

/// Whether the cores read the entries of the index scans they fold ([`ENTRIES_ENV`]).
pub(crate) fn entries_on_cores() -> bool {
    ENTRIES.get().copied().unwrap_or(true)
}

/// What a core needs to find the documents of the entries of an index it reads (010 FR-034).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryKeys {
    /// Bytes of an entry's key before its values: the index's prefix.
    pub head: usize,
    /// The direction of each field of the index, which say where an entry's values end and the
    /// primary key of its document starts.
    pub dirs: Vec<teseladb_keys::Direction>,
    /// The most entries a core reads: with more it declines.
    pub most: usize,
    /// The documents the span of the entries' documents may hold for each of its keys.
    pub a_key: usize,
    /// Documents the span may hold over that.
    pub over: usize,
}

impl EntryKeys {
    /// The span of the keys of the documents of `entries`, the keys of entries of the index in
    /// one partition of its collection (D-186): its first key, the first key past it and the
    /// most documents the cores of the span may examine, as [`runs_of`] gives them for keys
    /// read before. `Some(None)` without entries; `None` when an entry's key does not read.
    #[must_use]
    pub fn span_of<'k>(&self, entries: impl Iterator<Item = &'k [u8]>) -> Option<Option<Run>> {
        let mut span: Option<(Vec<u8>, Vec<u8>, usize)> = None;
        for key in entries {
            let values = key.get(self.head..)?;
            let cut = self.head + teseladb_keys::values_len(values, &self.dirs).ok()?;
            let doc = space::document_beside(key, key.get(cut..)?)?;
            span = Some(match span {
                None => (doc.clone(), doc, 1),
                Some((low, high, n)) if doc < low => (doc, high, n + 1),
                Some((low, high, n)) if doc > high => (low, doc, n + 1),
                Some((low, high, n)) => (low, high, n + 1),
            });
        }
        Some(span.map(|(low, high, keys)| Run {
            start: low,
            end: [high.as_slice(), &[0]].concat(),
            most: keys.saturating_mul(self.a_key).saturating_add(self.over),
        }))
    }
}

/// The spans an aggregation by an index folds on the cores (010 FR-034).
pub(crate) enum RunsOf {
    /// The spans of the document keys of its scan's entries, read before.
    Spans(Vec<Run>),
    /// The interval of the index's keys that holds its scan's entries, which the cores read
    /// themselves, each the part in its partition, to fold the span of their documents in the
    /// same trip. The plan reads the entries here when a core declines.
    Index((Vec<u8>, Vec<u8>), EntryKeys, Box<super::plan_exec::RunsPlan>),
}

/// The span of document keys of an index scan in one partition of its collection, for
/// [`super::Backend::scatter_groups_runs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// Its first key.
    pub start: Vec<u8>,
    /// The first key past it.
    pub end: Vec<u8>,
    /// The most documents the cores of the span may examine.
    pub most: usize,
}

/// What became of an aggregation by an index that could fold the spans of its keys on the
/// cores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunsOutcome {
    /// Its spans were folded on the cores.
    Folded,
    /// A span held more documents than its cap: it was read by its index plan.
    Spread,
    /// A core declined, a range moved or the partial groups did not merge: it was read by its
    /// index plan.
    Declined,
    /// Not tried: a span of its index passed its cap a while ago.
    Skipped,
}

impl RunsOutcome {
    /// Every outcome, in the order of [`index_runs`].
    pub const ALL: [RunsOutcome; 4] =
        [RunsOutcome::Folded, RunsOutcome::Spread, RunsOutcome::Declined, RunsOutcome::Skipped];

    /// Its name in the node's metrics.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            RunsOutcome::Folded => "folded",
            RunsOutcome::Spread => "spread",
            RunsOutcome::Declined => "declined",
            RunsOutcome::Skipped => "skipped",
        }
    }
}

static OUTCOMES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The aggregations by an index that could fold the spans of its keys on the cores since the
/// process started, by what became of them ([`RunsOutcome::ALL`]).
#[must_use]
pub fn index_runs() -> [u64; 4] {
    std::array::from_fn(|i| OUTCOMES[i].load(Ordering::Relaxed))
}

pub(crate) fn count(outcome: RunsOutcome) {
    OUTCOMES[outcome as usize].fetch_add(1, Ordering::Relaxed);
}

/// The spans of `keys`, the document keys of an index scan: one for each partition of the
/// collection that holds some, from its lowest key to its highest, in key order. `None` when a
/// key is not a document's.
pub(crate) fn runs_of(keys: &[Vec<u8>]) -> Option<Vec<Run>> {
    // By the prefix of each partition's documents: its lowest key, its highest and how many.
    let mut spans: BTreeMap<&[u8], (&[u8], &[u8], usize)> = BTreeMap::new();
    for key in keys {
        let prefix = space::documents_prefix(key)?;
        let key = key.as_slice();
        let span = spans.entry(prefix).or_insert((key, key, 0));
        *span = (span.0.min(key), span.1.max(key), span.2 + 1);
    }
    let run = |(low, high, keys): (&[u8], &[u8], usize)| Run {
        start: low.to_vec(),
        end: [high, &[0]].concat(),
        most: keys.saturating_mul(EXAMINED_A_KEY).saturating_add(EXAMINED_OVER),
    };
    Some(spans.into_values().map(run).collect())
}

/// An index of a collection: its tenant, its collection and the index's catalog number.
pub(crate) type IndexOf = (u32, u32, u32);

/// The indexes whose spans passed their cap, with the aggregations each still skips.
#[derive(Debug, Default)]
pub struct RunsMemo(Mutex<HashMap<IndexOf, u32>>);

impl RunsMemo {
    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<IndexOf, u32>> {
        // A panic while holding the lock leaves whole entries behind: the map stays usable.
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether an aggregation by `index` skips its spans, which counts it among those skipped.
    pub(crate) fn skips(&self, index: IndexOf) -> bool {
        let mut held = self.held();
        let Some(left) = held.get_mut(&index) else { return false };
        *left -= 1;
        if *left == 0 {
            held.remove(&index);
        }
        true
    }

    /// A span of `index` passed its cap, or its fold was of no use: its next aggregations skip
    /// the spans.
    pub(crate) fn spread(&self, index: IndexOf) {
        self.held().insert(index, SKIPPED_AFTER_SPREAD);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_bson::RawValue;
    use teseladb_keys::KeyBuilder;

    use super::*;

    #[test]
    fn the_spans_stay_on_unless_a_diagnosis_run_turns_them_off() {
        assert!(on_by(None));
        assert!(on_by(Some("on")));
        assert!(on_by(Some("")));
        assert!(!on_by(Some("off")));
        assert!(!on_by(Some(" off ")));
    }

    fn key(collection: u32, id: i32) -> Vec<u8> {
        KeyBuilder::document(1, collection, RawValue::Int32(id)).as_bytes().to_vec()
    }

    #[test]
    fn the_keys_of_each_partition_give_one_span_from_its_lowest_to_its_highest() {
        // Two partitions (collections 7 and 9), their keys in the order of an index.
        let keys = vec![key(9, 4), key(7, 30), key(7, 10), key(9, 2), key(7, 20)];
        let runs = runs_of(&keys).expect("document keys");
        let sorted = |collection: u32, ids: &[i32]| {
            let mut keys: Vec<Vec<u8>> = ids.iter().map(|i| key(collection, *i)).collect();
            keys.sort();
            keys
        };
        let (of_7, of_9) = (sorted(7, &[10, 20, 30]), sorted(9, &[2, 4]));
        let want = vec![
            Run {
                start: of_7[0].clone(),
                end: [of_7[2].as_slice(), &[0]].concat(),
                most: 3 * EXAMINED_A_KEY + EXAMINED_OVER,
            },
            Run {
                start: of_9[0].clone(),
                end: [of_9[1].as_slice(), &[0]].concat(),
                most: 2 * EXAMINED_A_KEY + EXAMINED_OVER,
            },
        ];
        assert_eq!(runs, want);
    }

    #[test]
    fn a_key_that_is_not_a_document_s_gives_no_spans() {
        let entry = KeyBuilder::index_prefix(1, 7, 3).as_bytes().to_vec();
        assert_eq!(runs_of(&[key(7, 1), entry]), None);
        assert_eq!(runs_of(&[]), Some(Vec::new()));
    }

    #[test]
    fn an_index_whose_span_passed_its_cap_skips_its_next_aggregations() {
        let memo = RunsMemo::default();
        let (index, other) = ((1, 7, 2), (1, 7, 3));
        assert!(!memo.skips(index));
        memo.spread(index);
        for _ in 0..SKIPPED_AFTER_SPREAD {
            assert!(memo.skips(index));
            assert!(!memo.skips(other));
        }
        // After them it tries again.
        assert!(!memo.skips(index));
    }

    #[test]
    fn each_outcome_is_counted_under_its_name() {
        let names: Vec<&str> = RunsOutcome::ALL.iter().map(|o| o.label()).collect();
        assert_eq!(names, ["folded", "spread", "declined", "skipped"]);
        for (at, outcome) in RunsOutcome::ALL.into_iter().enumerate() {
            let before = index_runs()[at];
            count(outcome);
            assert!(index_runs()[at] > before);
        }
    }
}
