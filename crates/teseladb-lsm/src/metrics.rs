//! Metrics of the LSM (FR-019, data-model §5).

use crate::lsm::Lsm;
use crate::sst::align_up;
use crate::sst::reader::Table;

/// A snapshot of the LSM's metrics.
#[derive(Clone, Debug, PartialEq)]
pub struct LsmMetrics {
    /// `lsm_level_bytes{level}`: bytes of the files of each level, level 0 first.
    pub level_bytes: Vec<u64>,
    /// `lsm_level_files{level}`: files of each level, level 0 first (write pressure counts those
    /// of level 0, FR-012).
    pub level_files: Vec<usize>,
    /// `lsm_write_amp`: bytes written to files per byte written by the callers.
    pub write_amp: f64,
    /// Bytes the callers wrote since the LSM opened: keys and values of their writes.
    pub user_bytes_total: u64,
    /// Bytes of the files written since the LSM opened into each level, level 0 (its flushes)
    /// first, history files included: what each level's compactions cost the disk.
    pub level_written_total: Vec<u64>,
    /// Bytes of the value files written since the LSM opened (FR-034).
    pub value_written_total: u64,
    /// `lsm_read_files_per_get`: files searched per point read that finished.
    pub read_files_per_get: f64,
    /// Point reads that finished, and the files they searched (for the ratio over a window).
    pub gets_total: u64,
    /// Files searched by those point reads.
    pub get_files_total: u64,
    /// `lsm_cache_hit_ratio`: block lookups found in the cache.
    pub cache_hit_ratio: f64,
    /// `lsm_cache_hits_total`: block lookups found in the cache (FR-013).
    pub cache_hits_total: u64,
    /// `lsm_cache_misses_total`: block lookups read from the disk (FR-013).
    pub cache_misses_total: u64,
    /// `lsm_compactions_total`.
    pub compactions_total: u64,
    /// `lsm_value_blocks_dropped_total`: blocks of value files the caches let go of because a
    /// flush wrote a newer version of their key (FR-052).
    pub value_blocks_dropped_total: u64,
    /// `lsm_freezes_total{cause="full"}`: memtables frozen because they were full (012 FR-042).
    pub freezes_full_total: u64,
    /// `lsm_freezes_total{cause="asked"}`: memtables frozen because whoever applies the writes
    /// asked for it.
    pub freezes_asked_total: u64,
    /// `lsm_stalls_total`: writes that came while the LSM asked to slow down.
    pub stalls_total: u64,
    /// `lsm_rejects_total`: writes that came while it asked to reject proposals.
    pub rejects_total: u64,
    /// Bytes in the block cache (pinned meta included).
    pub cache_bytes: u64,
    /// Bytes in the block cache that readers on other threads share (FR-026), which has
    /// `SHARED_CACHE_PERCENT` of the budget.
    pub shared_cache_bytes: u64,
    /// The bytes of the shared cache by the kind of block, in the order of
    /// [`crate::CACHE_KINDS`].
    pub shared_cache_kind_bytes: [u64; 4],
    /// Bytes of the blocks of either cache whose files left the current version: what the
    /// reads still under way of older views put back.
    pub retired_cache_bytes: u64,
    /// Bytes of the files no version uses that stay on disk until their readers let them go
    /// ([`Lsm::unused_file_bytes`]).
    pub unused_file_bytes: u64,
    /// Bytes in memtables, frozen ones included.
    pub memtable_bytes: u64,
    /// Files in every level.
    pub files: usize,
    /// `lsm_history_files`: files of the levels with a history file at their side (FR-031).
    pub history_files: usize,
    /// `lsm_history_bytes`: bytes of the history files; `level_bytes` counts them in the level
    /// of their file.
    pub history_bytes: u64,
    /// `lsm_level_versions{level}`: versions in the files of each level, their history files
    /// left out: with the keys the node holds, how many versions of a key a read walks past.
    pub level_versions: Vec<u64>,
    /// `lsm_level_blocks{level}`: data blocks of the files of each level, their history files
    /// left out: what the block cache may come to hold of the level.
    pub level_blocks: Vec<u64>,
    /// `lsm_history_versions`: versions in the history files.
    pub history_versions: u64,
    /// `lsm_history_blocks`: data blocks of the history files.
    pub history_blocks: u64,
    /// Data blocks written since the LSM opened, by compression code (`sst-format.md`).
    pub blocks_written: [u64; 5],
    /// Bytes of the data blocks written since the LSM opened, before and after compression
    /// (framed, without the padding to the page): the compression rate of 004 SC-006.
    pub block_bytes_written: [u64; 2],
    /// Dictionaries in the manifest.
    pub dictionaries: usize,
    /// `lsm_ingest_compactions_total`: compactions that made room for an ingestion (FR-024).
    pub ingest_compactions_total: u64,
    /// `lsm_ingest_compaction_bytes_total`: bytes those compactions read and wrote, out of their
    /// own budget.
    pub ingest_compaction_bytes_total: u64,
    /// The live bytes the embedder last told ([`Lsm::set_live_bytes`]; 0: never told).
    pub live_bytes: u64,
    /// Bytes of the files after the last compaction of everything that their space asked for.
    pub full_after: u64,
    /// `lsm_value_files`: value files the files point to (FR-034).
    pub value_files: usize,
    /// `lsm_value_bytes`: bytes of the value files.
    pub value_bytes: u64,
    /// `lsm_value_live_bytes`: bytes of the value files that references keep alive.
    pub value_live_bytes: u64,
    /// `lsm_value_files_sparse`: value files whose live bytes are under half of their values,
    /// which compactions collect.
    pub value_files_sparse: usize,
}

/// What one kind of file of the current version takes on disk, by part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileSpace {
    /// Files.
    pub files: usize,
    /// Data blocks.
    pub blocks: u64,
    /// Bytes of the data blocks as stored: compressed and framed, without the padding to the page.
    pub stored: u64,
    /// Bytes the data blocks take with that padding.
    pub pages: u64,
    /// Bytes of the filter, zone, properties and index blocks and of the footer, with their
    /// padding.
    pub meta: u64,
    /// Bytes of the data blocks before compression, for the files this LSM wrote since it opened
    /// (0 for the others).
    pub raw: u64,
}

impl FileSpace {
    fn add(&mut self, t: &Table) {
        let stored: u64 = (0..t.blocks()).map(|i| t.handle(i).len).sum();
        let pages = t.blocks().checked_sub(1).map_or(0, |last| {
            let h = t.handle(last);
            align_up(h.offset + h.len)
        });
        self.files += 1;
        self.blocks += t.blocks() as u64;
        self.stored += stored;
        self.pages += pages;
        self.meta += t.size - pages;
        self.raw += t.written.raw;
    }

    /// Bytes of the files.
    pub fn bytes(&self) -> u64 {
        self.pages + self.meta
    }
}

/// The files of the current version by kind (FR-019, FR-043): where the space of the files
/// goes, for the measures of compression.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpaceUse {
    /// The files of the levels.
    pub data: FileSpace,
    /// Their history files (FR-031).
    pub history: FileSpace,
    /// The value files they point to (FR-034).
    pub values: FileSpace,
}

fn ratio(num: u64, den: u64) -> f64 {
    if den == 0 { 0.0 } else { num as f64 / den as f64 }
}

/// The sum of `of` over the files of each level of `v`, level 0 first.
fn per_level(v: &crate::version::Version, of: impl Fn(&Table) -> u64) -> Vec<u64> {
    v.levels.iter().map(|l| l.iter().map(|t| of(t)).sum()).collect()
}

/// The history files of `v`.
fn histories(v: &crate::version::Version) -> impl Iterator<Item = &Table> {
    v.tables().filter_map(|t| t.history.as_deref())
}

impl Lsm {
    /// Bytes of the files no version uses any more that stay on disk until their readers let
    /// them go, each with its history file (FR-031): what the LSM frees without compacting.
    pub fn unused_file_bytes(&self) -> u64 {
        self.obsolete.iter().map(|t| t.size + t.history.as_ref().map_or(0, |h| h.size)).sum()
    }

    /// The current metrics.
    pub fn metrics(&self) -> LsmMetrics {
        let v = &self.version;
        let r = &self.reader;
        let c = &self.counters;
        let values = v.value_files();
        let live = v.live_values();
        let sparse = v.sparse_values().len();
        let mut current: std::collections::HashSet<u64> = values.keys().copied().collect();
        for t in v.tables() {
            current.extend(std::iter::once(t.number).chain(t.history.as_ref().map(|h| h.number)));
        }
        let in_version = |file: u64| current.contains(&file);
        let retired_cache_bytes =
            r.cache.bytes_outside(in_version) + self.shared.bytes_outside(&in_version);
        LsmMetrics {
            level_bytes: v.levels.iter().map(|l| l.iter().map(|t| t.bytes()).sum()).collect(),
            level_files: v.levels.iter().map(Vec::len).collect(),
            write_amp: ratio(c.written_bytes, c.user_bytes),
            user_bytes_total: c.user_bytes,
            level_written_total: c.level_written.clone(),
            value_written_total: c.value_written,
            read_files_per_get: ratio(r.probes, r.gets),
            gets_total: r.gets,
            get_files_total: r.probes,
            cache_hit_ratio: ratio(r.cache.hits, r.cache.hits + r.cache.misses),
            cache_hits_total: r.cache.hits,
            cache_misses_total: r.cache.misses,
            compactions_total: c.compactions,
            value_blocks_dropped_total: c.value_blocks_dropped,
            freezes_full_total: c.freezes_full,
            freezes_asked_total: c.freezes_asked,
            stalls_total: c.stalls,
            rejects_total: c.rejects,
            cache_bytes: r.cache.used(),
            shared_cache_bytes: self.shared.cache_bytes(),
            shared_cache_kind_bytes: self.shared.cache_bytes_by_kind(),
            retired_cache_bytes,
            unused_file_bytes: self.unused_file_bytes(),
            memtable_bytes: v.memtables.iter().map(|m| m.bytes()).sum(),
            files: v.tables().count(),
            history_files: v.tables().filter(|t| t.history.is_some()).count(),
            history_bytes: v.tables().filter_map(|t| t.history.as_ref()).map(|h| h.size).sum(),
            level_versions: per_level(v, |t| t.props.versions),
            level_blocks: per_level(v, |t| t.blocks() as u64),
            history_versions: histories(v).map(|h| h.props.versions).sum(),
            history_blocks: histories(v).map(|h| h.blocks() as u64).sum(),
            blocks_written: c.blocks,
            block_bytes_written: c.block_bytes,
            dictionaries: self.state.dictionaries.len(),
            ingest_compactions_total: c.ingest_compactions,
            ingest_compaction_bytes_total: c.ingest_compaction_bytes,
            live_bytes: self.live_bytes.unwrap_or(0),
            full_after: self.full_after,
            value_files: values.len(),
            value_bytes: values.values().map(|f| f.size).sum(),
            value_live_bytes: live.values().sum(),
            value_files_sparse: sparse,
        }
    }

    /// Where the space of the files of the current version goes.
    pub fn space(&self) -> SpaceUse {
        let v = &self.version;
        let mut s = SpaceUse::default();
        for t in v.tables() {
            s.data.add(t);
            if let Some(h) = &t.history {
                s.history.add(h);
            }
        }
        for t in v.value_files().values() {
            s.values.add(t);
        }
        s
    }

    /// The dictionaries in the manifest: the prefix of their collection and their version, in
    /// the order of the versions.
    pub fn dictionaries(&self) -> Vec<(Vec<u8>, u64)> {
        self.state.dictionaries.values().map(|d| (d.prefix.clone(), d.version)).collect()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_ratio_of_nothing_is_zero() {
        assert_eq!(ratio(5, 0), 0.0);
        assert_eq!(ratio(3, 4), 0.75);
    }
}
