//! What each range publishes (FR-022): the applied index, how long proposals take, the reads served
//! with the lease and with ReadIndex, the requests that waited for a latch, and the node's clock
//! offset. The host counts proposals and latch waits; the core counts reads and keeps the offset.

use std::collections::BTreeMap;

use teseladb_types::{Histogram, ModelLevel};

/// The metrics of one range on this replica.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RangeMetrics {
    /// Highest index applied here.
    pub applied_index: u64,
    /// From a write's proposal to the core's answer, in nanoseconds (on the leader).
    pub propose_latency: Histogram,
    /// Reads served with the lease.
    pub lease_reads: u64,
    /// Reads that confirmed the leadership with ReadIndex.
    pub read_index_reads: u64,
    /// Reads and writes that waited for another write's latch (each counted once).
    pub latch_waits: u64,
    /// This node's clock minus the median of the voters heard in the last second, in ms.
    pub clock_offset_ms: Option<i64>,
}

/// What the host counts for a range.
#[derive(Clone, Debug, Default)]
pub(crate) struct Counters {
    pub(crate) propose_latency: Histogram,
    pub(crate) latch_waits: u64,
}

/// What one embedding index did on one range of this node (026 FR-045, `contracts/options-metrics.md`): how far
/// behind its writes its embedding is, the tokens, passages and clipped texts it embedded and the documents left
/// without a vector. The search indexes of the node count them as they embed (`teseladb_search::embed_source`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EmbedIndexMetrics {
    /// `teseladb_embed_lag_seconds`, in milliseconds: from the oldest write still without its vector to now.
    pub lag_ms: u64,
    /// `teseladb_embed_lag_documents`: the documents written and still without their vector.
    pub lag_documents: u64,
    /// `teseladb_embed_tokens_total`: the tokens embedded.
    pub tokens: u64,
    /// `teseladb_embed_passages_total`: the passages embedded.
    pub passages: u64,
    /// `teseladb_embed_texts_clipped_total`: the texts cut at the model's longest input.
    pub texts_clipped: u64,
    /// `teseladb_embed_documents_failed_total`: the documents with a text that gave no vector.
    pub documents_failed: u64,
    /// `teseladb_embed_passages_dropped_total`: the passages not indexed past the cap of their document or of
    /// their index's `maxPassagesPerIndex`.
    pub passages_dropped: u64,
    /// `teseladb_embed_passages_indexed`: the passages the index holds now.
    pub passages_indexed: u64,
    /// `teseladb_embed_derived_bytes_total`: the bytes of the derived writes the index's leader proposed to the log of
    /// its ranges (levels 2 and 3, FR-067); 0 in level 1, whose vectors no log carries.
    pub derived_bytes: u64,
}

impl EmbedIndexMetrics {
    /// Adds another range of the same index: the lag of the index is that of its most behind range, and the
    /// counts add up.
    #[must_use]
    pub fn merge(self, other: EmbedIndexMetrics) -> EmbedIndexMetrics {
        EmbedIndexMetrics {
            lag_ms: self.lag_ms.max(other.lag_ms),
            lag_documents: self.lag_documents.saturating_add(other.lag_documents),
            tokens: self.tokens.saturating_add(other.tokens),
            passages: self.passages.saturating_add(other.passages),
            texts_clipped: self.texts_clipped.saturating_add(other.texts_clipped),
            documents_failed: self.documents_failed.saturating_add(other.documents_failed),
            passages_dropped: self.passages_dropped.saturating_add(other.passages_dropped),
            passages_indexed: self.passages_indexed.saturating_add(other.passages_indexed),
            derived_bytes: self.derived_bytes.saturating_add(other.derived_bytes),
        }
    }
}

/// The embedding metrics of one index of one range, with the labels of its series
/// (`contracts/options-metrics.md` of 026).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbedIndexSeries {
    /// The name of the collection's tenant, as the `teseladb_tenant_*` series name it (007
    /// FR-033); empty for the default tenant, which has none.
    pub tenant: String,
    /// The collection's database, without the tenant's prefix.
    pub db: String,
    /// The collection.
    pub coll: String,
    /// The index's name.
    pub index: String,
    /// The level of the model the index pins.
    pub level: ModelLevel,
    /// What it did.
    pub metrics: EmbedIndexMetrics,
}

/// The value of the label `level` of a model's level: `1`, `2` or `3`, as the specification numbers them.
#[must_use]
pub fn level_label(level: ModelLevel) -> &'static str {
    match level {
        ModelLevel::Static => "1",
        ModelLevel::Encoder => "2",
        ModelLevel::Provider => "3",
    }
}

/// The series of every range of the node, one per index and level, in the order of their labels.
#[must_use]
pub fn by_index(series: impl IntoIterator<Item = EmbedIndexSeries>) -> Vec<EmbedIndexSeries> {
    type Labels = (String, String, String, String, ModelLevel);
    let mut all: BTreeMap<Labels, EmbedIndexMetrics> = BTreeMap::new();
    for s in series {
        let slot = all.entry((s.tenant, s.db, s.coll, s.index, s.level)).or_default();
        *slot = slot.merge(s.metrics);
    }
    all.into_iter()
        .map(|((tenant, db, coll, index, level), metrics)| EmbedIndexSeries {
            tenant,
            db,
            coll,
            index,
            level,
            metrics,
        })
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn series(index: &str, level: ModelLevel, lag_ms: u64, n: u64) -> EmbedIndexSeries {
        EmbedIndexSeries {
            tenant: "acme".to_owned(),
            db: "app".to_owned(),
            coll: "docs".to_owned(),
            index: index.to_owned(),
            level,
            metrics: EmbedIndexMetrics {
                lag_ms,
                lag_documents: n,
                tokens: 10 * n,
                passages: 2 * n,
                texts_clipped: n,
                documents_failed: n,
                passages_dropped: 5 * n,
                passages_indexed: 4 * n,
                derived_bytes: 100 * n,
            },
        }
    }

    #[test]
    fn the_ranges_of_an_index_add_up_and_its_lag_is_the_most_behind() {
        let all = by_index([
            series("b", ModelLevel::Static, 40, 1),
            series("a", ModelLevel::Encoder, 5, 3),
            series("b", ModelLevel::Static, 900, 2),
        ]);
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!((all[0].index.as_str(), all[0].level), ("a", ModelLevel::Encoder));
        assert_eq!(all[1].index, "b");
        assert_eq!(
            all[1].metrics,
            EmbedIndexMetrics {
                lag_ms: 900,
                lag_documents: 3,
                tokens: 30,
                passages: 6,
                texts_clipped: 3,
                documents_failed: 3,
                passages_dropped: 15,
                passages_indexed: 12,
                derived_bytes: 300,
            }
        );
    }

    /// An index of the same name in another tenant, database or collection is another series.
    #[test]
    fn indexes_of_the_same_name_elsewhere_stay_apart() {
        let other_tenant =
            EmbedIndexSeries { tenant: "beta".to_owned(), ..series("a", ModelLevel::Static, 1, 1) };
        let other_db =
            EmbedIndexSeries { db: "app2".to_owned(), ..series("a", ModelLevel::Static, 1, 1) };
        let other_coll =
            EmbedIndexSeries { coll: "notes".to_owned(), ..series("a", ModelLevel::Static, 1, 1) };
        let all =
            by_index([series("a", ModelLevel::Static, 1, 1), other_tenant, other_db, other_coll]);
        assert_eq!(all.len(), 4, "{all:?}");
        assert!(all.iter().all(|s| s.metrics.tokens == 10), "{all:?}");
    }

    #[test]
    fn a_count_at_its_limit_stays_there() {
        let full = EmbedIndexMetrics { tokens: u64::MAX, ..EmbedIndexMetrics::default() };
        let one = EmbedIndexMetrics { tokens: 1, ..EmbedIndexMetrics::default() };
        assert_eq!(full.merge(one).tokens, u64::MAX);
    }

    #[test]
    fn each_level_has_its_label() {
        assert_eq!(level_label(ModelLevel::Static), "1");
        assert_eq!(level_label(ModelLevel::Encoder), "2");
        assert_eq!(level_label(ModelLevel::Provider), "3");
    }
}
