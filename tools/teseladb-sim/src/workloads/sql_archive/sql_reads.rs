//! The SQL reads of a range with released windows (025 FR-064, FR-067, T240, lane SIM1), as a fragment's piece runs
//! them on its node, with the node's own operators over the archive files the job wrote:
//!
//! - rows: the local documents the range does not hide, then the files' rows (`ReleasedUnion` over an `ArchiveScan`),
//!   merged in key order with the local side (`LocalProbe`): a key the local side gives (a document written again
//!   over a released one) is taken from there; a document written again and then deleted shows its file's row again.
//!   Some reads filter on `n`: the files whose manifest bounds cannot meet the filter are pruned before any is opened
//!   (`teseladb_sql::archive::prune`), and the scan prunes row groups and pages by the same filter;
//! - `count(*)` and `min`/`max` of `n` from statistics: the local part as the range's blocks answer it (its count and
//!   bounds), the files answered row group by row group from their statistics where whole and the local side gives
//!   no key between the group's least and greatest key (`LocalProbe::holds_between`); a row group with a local key
//!   inside is read, its rows of the keys the local side gives left out;
//! - every byte range of a file is read through the node's footer cache (`teseladb_sql::archive::footers`), keyed by
//!   the object's version its manifest entry names; an object written again under its name is another version;
//! - faults in the middle of a statement: the store down (the read stops, worth a retry), the node lost (its process
//!   starts again without its footers) and a window released after the statement listed its files (the statement keeps
//!   its mark: the new window is not its).
//!
//! Each answer must be the cluster's, the MQL union's at the statement's mark ([`SqlArchive::want`]), checked by
//! `sql_equivalence`. The faulty variants `archive_local_rewrite_loses` (a file's row kept beside the local document
//! written over it) and `sql_footer_cache_ignores_version` (a footer kept of an object's old version served for its
//! new one) fail it.

use std::rc::Rc;

use teseladb_bson::Document;
use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{Array, Int64Array, RecordBatch};
use teseladb_objstore::client::{Op, Reply};
use teseladb_range::archive::Span;
use teseladb_sql::archive::footers::ObjectVersion;
use teseladb_sql::archive::union::{ReleasedUnion, SortedKeys};
use teseladb_sql::archive::{
    ArchiveScan, ArchiveStatistics, Bounds, FileRead, files_to_read, prune,
};
use teseladb_sql::source::BatchDecoder;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::operator::{Inputs, IoRequest, IoResult, Operator, StatementEnv, Step};
use teseladb_sqlexec::source::BatchSource;

use super::{NODES, SEAL_BYTES, SqlArchive, document, draw_scan, hlc, id_of, open, rule, table};
use crate::world::World;

/// The columns of a read of rows: `_id` and `n`.
const ROWS: [usize; 2] = [0, 2];
/// The column of `min`/`max`: `n`.
const NUMBER: [usize; 1] = [2];
/// The chance that a read of rows filters on `n`.
const FILTER: f64 = 0.4;
/// The chance that a window is released after the statement listed its files.
const MID_RELEASE: f64 = 0.15;
/// The chance that the statement's node is lost during it.
const DEATH: f64 = 0.08;
/// The most steps of one statement.
const MAX_STEPS: usize = 500_000;

/// What the SQL reads went through: the paths the check must reach to mean something.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct SqlSeen {
    /// Statements whose answer was checked.
    pub(super) checked: u64,
    /// Statements the store's outage or the loss of their node stopped.
    pub(super) retried: u64,
    /// Statements answered from statistics, and those of them that read a row group with a local key inside.
    pub(super) statistics: u64,
    pub(super) blocked: u64,
    /// Row groups answered from their statistics.
    pub(super) row_groups_answered: u64,
    /// Files ruled out by their manifest bounds before any was opened.
    pub(super) files_pruned: u64,
    /// Windows released after a statement listed its files.
    pub(super) mid_releases: u64,
    /// Nodes lost in the middle of a statement.
    pub(super) node_deaths: u64,
    /// Byte ranges a node's footer cache answered.
    pub(super) footer_hits: u64,
}

/// What a statement asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// `SELECT _id, n` with `WHERE n >= t` when it has a `t`.
    Rows(Option<i64>),
    /// `SELECT count(*)`.
    Count,
    /// `SELECT min(n), max(n)`.
    Bounds,
}

/// What a statement answered.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    /// `(_id, n)` of each row, sorted.
    Rows(Vec<(i64, i64)>),
    Count(u64),
    Bounds(Option<(i64, i64)>),
}

impl Mode {
    /// The answer of the rows `(_id, n)` that meet the statement's filter.
    fn answer_of(self, mut rows: Vec<(i64, i64)>) -> Answer {
        match self {
            Mode::Rows(_) => {
                rows.sort_unstable();
                Answer::Rows(rows)
            }
            Mode::Count => Answer::Count(rows.len() as u64),
            Mode::Bounds => Answer::Bounds(bounds_of(rows.iter().map(|(_, n)| *n))),
        }
    }

    fn filter(self) -> Option<i64> {
        match self {
            Mode::Rows(filter) => filter,
            Mode::Count | Mode::Bounds => None,
        }
    }
}

/// The least and greatest of `numbers`.
fn bounds_of(numbers: impl Iterator<Item = i64>) -> Option<(i64, i64)> {
    numbers.fold(None, |bounds, n| match bounds {
        None => Some((n, n)),
        Some((lo, hi)) => Some((lo.min(n), hi.max(n))),
    })
}

/// Whether `n` meets the filter `n >= t`.
fn passes(filter: Option<i64>, n: i64) -> bool {
    filter.is_none_or(|t| n >= t)
}

/// The scan's filter `n >= t`, as the fragment sends it.
fn at_least(t: i64) -> Document {
    Document::new().with("n", Document::new().with("$gte", t))
}

/// The `Int64` column `name` of `batch`.
fn numbers<'a>(batch: &'a RecordBatch, name: &str) -> Result<&'a Int64Array, String> {
    batch
        .column_by_name(name)
        .and_then(|column| column.as_any().downcast_ref::<Int64Array>())
        .ok_or_else(|| format!("a batch without its column {name}"))
}

/// The rows `(_id, n)` of `batches`.
fn pairs(batches: &[RecordBatch]) -> Result<Vec<(i64, i64)>, String> {
    let mut out = Vec::new();
    for batch in batches {
        let (ids, ns) = (numbers(batch, "_id")?, numbers(batch, "n")?);
        for row in 0..batch.num_rows() {
            if ids.is_null(row) || ns.is_null(row) {
                return Err(format!("a row without its _id or n: {row}"));
            }
            out.push((ids.value(row), ns.value(row)));
        }
    }
    Ok(out)
}

/// How one statement runs: its node, when the node is lost, its steps' budget and batches.
#[derive(Debug, Clone, Copy)]
struct Statement {
    node: usize,
    /// The node is lost before the byte range of this number, if it is.
    dies_at: Option<u64>,
    requests: u64,
    units: u64,
    batch_rows: usize,
}

impl SqlArchive {
    /// A SQL read at a mark drawn from the whole history, with faults drawn in the middle of it.
    pub(super) fn sql_read(&mut self, w: &mut World) {
        let mark = w.rng.range(0, self.tick + 1);
        let scan = draw_scan(w);
        let mode = match w.rng.range(0, 3) {
            0 => Mode::Rows(w.rng.chance(FILTER).then(|| w.rng.range(0, 1_000) as i64)),
            1 => Mode::Count,
            _ => Mode::Bounds,
        };
        let statement = Statement {
            node: w.rng.below(NODES),
            dies_at: w.rng.chance(DEATH).then(|| w.rng.range(0, 6)),
            requests: 0,
            units: [7, 97, 1 << 20][w.rng.below(3)],
            batch_rows: w.rng.range(1, 9) as usize,
        };
        let release = w.rng.chance(MID_RELEASE);
        let answer = self.sql_statement(w, (mark, &scan), mode, statement, release);
        self.check_sql(answer, (mark, &scan), mode);
    }

    /// Checks what a statement of `mode` over `scan` at `mark` answered against the cluster's answer.
    fn check_sql(&mut self, answer: Result<Option<Answer>, String>, at: (u64, &Span), mode: Mode) {
        let (mark, scan) = at;
        match answer {
            Ok(Some(got)) => {
                self.sql.checked += 1;
                let want = self.sql_want(mark, scan, mode);
                if got != want {
                    self.fail(format!(
                        "a SQL read {mode:?} of [{}, {}) at {mark} over released windows answered {got:?}, the \
                         cluster {want:?}",
                        String::from_utf8_lossy(&scan.0),
                        String::from_utf8_lossy(&scan.1),
                    ));
                }
            }
            Ok(None) => self.sql.retried += 1,
            Err(detail) => self.fail(detail),
        }
    }

    /// The cluster's answer to `mode` over `scan` at `mark`: the MQL union's documents.
    fn sql_want(&self, mark: u64, scan: &Span, mode: Mode) -> Answer {
        let rows = self
            .want(mark, scan)
            .into_iter()
            .map(|(key, _, n)| (id_of(&key), n))
            .filter(|(_, n)| passes(mode.filter(), *n))
            .collect();
        mode.answer_of(rows)
    }

    /// One statement of `mode` over `scan` at `mark`: its files listed, a window released after that when `release`,
    /// then its piece run on its node. `None` when a fault stopped it.
    fn sql_statement(
        &mut self,
        w: &mut World,
        (mark, scan): (u64, &Span),
        mode: Mode,
        mut statement: Statement,
        release: bool,
    ) -> Result<Option<Answer>, String> {
        let files = self.sql_files(mark, scan, mode.filter())?;
        if release {
            let before = self.releases;
            self.release(w);
            if self.releases > before {
                self.sql.mid_releases += 1;
            }
        }
        match mode {
            Mode::Rows(filter) => {
                let rows = self.sql_rows(&files, (mark, scan), filter, &mut statement)?;
                Ok(rows.map(|rows| mode.answer_of(rows)))
            }
            Mode::Count | Mode::Bounds => {
                self.sql_statistics(&files, (mark, scan), mode, &mut statement)
            }
        }
    }

    /// The files a statement at `mark` over `scan` reads, as the node lists them: those of the windows released at or
    /// below the mark, without those whose manifest bounds cannot meet the filter `n >= t`, each with its plain
    /// length and the checksum its manifest entry names.
    fn sql_files(
        &mut self,
        mark: u64,
        scan: &Span,
        filter: Option<i64>,
    ) -> Result<Vec<FileRead>, String> {
        let listed = files_to_read(Some(&rule()), &self.archive, &self.manifest, hlc(mark), scan)
            .map_err(|error| format!("the files of a SQL read at {mark}: {error}"))?;
        let mut files = Vec::with_capacity(listed.len());
        for mut file in listed {
            let entry = self
                .manifest
                .entries
                .get(&file.entry)
                .ok_or_else(|| format!("no manifest entry {}", file.entry))?;
            if let Some(t) = filter
                && !prune(&at_least(t), &Bounds::from_entry(&entry.min, &entry.max))
            {
                self.sql.files_pruned += 1;
                continue;
            }
            file.bytes = entry.bytes.saturating_sub(SEAL_BYTES);
            file.checksum = Some(entry.checksum);
            files.push(file);
        }
        Ok(files)
    }

    /// The rows `(_id, n)` of a statement that reads rows: the local side, then the files merged with it in key order.
    fn sql_rows(
        &mut self,
        files: &[FileRead],
        (mark, scan): (u64, &Span),
        filter: Option<i64>,
        statement: &mut Statement,
    ) -> Result<Option<Vec<(i64, i64)>>, String> {
        let local = self.local_at(mark, scan);
        // The probe holds every key the local side gives, whatever the filter: a key written again locally is never
        // taken from a file.
        let keys: Vec<Vec<u8>> = local.iter().map(|(key, _, _)| key.clone()).collect();
        let mut decoder = BatchDecoder::new(table(), Some(&ROWS[..]));
        for (key, date, n) in local.iter().filter(|(_, _, n)| passes(filter, *n)) {
            let doc = document(id_of(key), *date, *n, &[])?;
            decoder.push_row(&doc).map_err(|e| format!("a local document: {e}"))?;
        }
        let side = decoder.finish().map_err(|e| format!("the local side: {e}"))?;
        let source = BatchSource::new(side.schema(), vec![side]);
        let archive =
            ArchiveScan::new(files.to_vec(), table(), Some(&ROWS[..]), filter.map(at_least))
                .with_local_probe(Box::new(SortedKeys::new(keys)));
        let mut union = ReleasedUnion::new(Box::new(source), archive);
        let Some(batches) = self.drive(&mut union, statement)? else { return Ok(None) };
        // The plan applies the filter again over what the scan let through.
        Ok(Some(pairs(&batches)?.into_iter().filter(|(_, n)| passes(filter, *n)).collect()))
    }

    /// `count(*)` or `min`/`max` of `n` from statistics: the local part from its blocks, the files' row groups taken
    /// whole from their statistics when the local side gives no key between their least and greatest key (one
    /// question to the local side per row group); a row group with a local key inside is read, its rows of the keys
    /// the local side gives left out.
    fn sql_statistics(
        &mut self,
        files: &[FileRead],
        (mark, scan): (u64, &Span),
        mode: Mode,
        statement: &mut Statement,
    ) -> Result<Option<Answer>, String> {
        let local = self.local_at(mark, scan);
        let keys: Vec<Vec<u8>> = local.iter().map(|(key, _, _)| key.clone()).collect();
        let (columns, projection): (Vec<String>, &[usize]) = match mode {
            Mode::Count => (Vec::new(), &NUMBER[..0]),
            _ => (vec!["n".to_owned()], &NUMBER[..]),
        };
        let statistics = ArchiveStatistics { columns, ..ArchiveStatistics::default() };
        let answered = Rc::clone(&statistics.answered);
        let mut files_scan = ArchiveScan::new(files.to_vec(), table(), Some(projection), None)
            .with_statistics(statistics)
            .with_local_probe(Box::new(SortedKeys::new(keys)));
        let Some(batches) = self.drive(&mut files_scan, statement)? else { return Ok(None) };
        if files_scan.stats().row_groups_read > 0 {
            self.sql.blocked += 1;
        }
        self.sql.statistics += 1;
        self.sql.row_groups_answered += answered.borrow().len() as u64;
        Ok(Some(match mode {
            Mode::Count => {
                let rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
                Answer::Count((local.len() + rows) as u64)
            }
            _ => {
                let mut values: Vec<i64> = local.iter().map(|(_, _, n)| *n).collect();
                for batch in &batches {
                    let column = numbers(batch, "n")?;
                    values.extend(
                        (0..batch.num_rows())
                            .filter(|&r| !column.is_null(r))
                            .map(|r| column.value(r)),
                    );
                }
                Answer::Bounds(bounds_of(values.into_iter()))
            }
        }))
    }

    /// Runs `op` to its end on the statement's node, answering its byte ranges from the store through the node's
    /// footer cache. `None` when the store is down or the node is lost (its process starts again).
    fn drive(
        &mut self,
        op: &mut dyn Operator,
        statement: &mut Statement,
    ) -> Result<Option<Vec<RecordBatch>>, String> {
        let env = StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX))
            .with_batch_rows(statement.batch_rows);
        let mut inputs = Inputs::new(0);
        let mut out = Vec::new();
        for _ in 0..MAX_STEPS {
            let mut budget = Budget::new(statement.units);
            match op.step(&mut budget, &mut inputs, &env) {
                Step::Output(batch) => out.push(batch),
                Step::NeedIo(IoRequest::ArchiveRead { file, offset, len, metadata, .. }) => {
                    if statement.dies_at == Some(statement.requests) {
                        self.sql.node_deaths += 1;
                        self.reopen(statement.node);
                        return Ok(None);
                    }
                    statement.requests += 1;
                    match self.fetch(statement.node, &file, (offset, len), metadata)? {
                        Some(bytes) => inputs.complete_io(IoResult::Bytes(bytes)),
                        None => return Ok(None),
                    }
                }
                Step::NeedIo(other) => {
                    return Err(format!("a read of released windows asked for {other:?}"));
                }
                Step::Yield => {}
                Step::Done => return Ok(Some(out)),
                Step::Failed(error) => {
                    return Err(format!(
                        "a SQL read of released windows on node {} failed: {error}",
                        statement.node
                    ));
                }
                Step::NeedInput(_) => {
                    return Err("a read of released windows asked for an input".into());
                }
            }
        }
        Err("a SQL read of released windows did not end".into())
    }

    /// `len` bytes of the plain file of `object` from `offset`, on node `node`: a footer's range (`metadata`) from the
    /// node's cache when it kept one of the object's version its manifest entry names, else from the store, opened
    /// with the node's keys. `None` when the store is down.
    fn fetch(
        &mut self,
        node: usize,
        object: &str,
        (offset, len): (u64, u32),
        metadata: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        let entry = self
            .manifest
            .entries
            .values()
            .find(|entry| entry.object == object)
            .ok_or_else(|| format!("no manifest entry names {object}"))?;
        let version = ObjectVersion { bytes: entry.bytes, checksum: entry.checksum };
        let key = (object.to_owned(), version, offset, len);
        if metadata && let Some(bytes) = self.footers[node].get(&key) {
            self.sql.footer_hits += 1;
            return Ok(Some(bytes.to_vec()));
        }
        let sealed = match self.store.apply(&Op::Get { key: object.to_owned(), range: None }) {
            Ok(Reply::Bytes(bytes)) => bytes,
            Ok(other) => return Err(format!("the object {object}: {other:?}")),
            Err(_) => return Ok(None),
        };
        let rings = self.take(node)?;
        let (_, plain) = open(&rings, &sealed)
            .map_err(|error| format!("the object {object} on node {node}: {error}"))?;
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(plain.len());
        let end = start.saturating_add(len as usize).min(plain.len());
        let bytes = plain[start..end].to_vec();
        if metadata {
            self.footers[node].put(key, Rc::new(bytes.clone()));
        }
        Ok(Some(bytes))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    // `finish` is the workload's end of run, a method of the trait.
    use crate::workloads::Workload;

    /// A statement on node `node` that runs to its end.
    fn calm(node: usize) -> Statement {
        Statement { node, dies_at: None, requests: 0, units: 97, batch_rows: 4 }
    }

    #[test]
    fn sql_reads_of_released_windows_give_the_cluster_s_answer_through_every_path() {
        let mut w = World::new(23, 1, 1, false);
        let mut archive = SqlArchive::default();
        for _ in 0..4_000 {
            archive.turn(&mut w);
        }
        assert_eq!(archive.failed, None);
        let seen = archive.sql.clone();
        assert!(seen.checked > 100, "{seen:?}");
        // Statistics answered row groups, and row groups with a local key inside were read beside them.
        assert!(seen.statistics > 0 && seen.row_groups_answered > 0, "{seen:?}");
        assert!(seen.blocked > 0, "{seen:?}");
        // Files pruned by their bounds, windows released and nodes lost mid-statement, footers kept.
        assert!(seen.files_pruned > 0 && seen.mid_releases > 0, "{seen:?}");
        assert!(seen.node_deaths > 0 && seen.footer_hits > 0, "{seen:?}");
        assert!(archive.objects_rewritten > 0, "{}", archive.objects_rewritten);
        assert_eq!(archive.finish(&mut w), Ok(()));
    }

    #[test]
    fn a_footer_kept_on_a_node_is_not_served_once_its_object_is_written_again() {
        let mut w = World::new(29, 1, 1, false);
        let mut archive = SqlArchive::default();
        for _ in 0..20 {
            archive.write(&mut w);
        }
        archive.freeze();
        archive.freeze();
        while archive.released_to < 200 {
            archive.release(&mut w);
        }
        let scan = super::super::collection();
        let mode = Mode::Rows(None);
        // Node 0 reads every file: their footers are kept.
        let first = archive.sql_statement(&mut w, (archive.tick, &scan), mode, calm(0), false);
        archive.check_sql(first, (archive.tick, &scan), mode);
        assert!(archive.footers[0].entries() > 0);
        // An object with documents written again with pads four times as long: another length, another checksum.
        let ids: Vec<u64> = archive.manifest.entries.keys().copied().collect();
        let mut rewritten = None;
        for id in ids {
            let before = archive.manifest.entries[&id].bytes;
            if archive.rewrite_entry(&mut w, id, 1, 4 * super::super::PAD).expect("written again") {
                rewritten = Some((before, archive.manifest.entries[&id].bytes));
                break;
            }
        }
        let (before, after) = rewritten.expect("an object with documents written again");
        assert_ne!(before, after, "the object's new version has another length");
        // The same node reads the new version. The correct cache never takes the footer kept of the old one; the faulty
        // variant, which keeps ranges by name and place from the end, serves the old footer and the read fails.
        let again = archive.sql_statement(&mut w, (archive.tick, &scan), mode, calm(0), false);
        archive.check_sql(again, (archive.tick, &scan), mode);
        if cfg!(teseladb_bug = "sql_footer_cache_ignores_version") {
            assert!(archive.failed.is_some(), "the old footer was served for the new version");
        } else {
            assert_eq!(archive.failed, None);
        }
    }

    #[test]
    fn a_window_released_after_a_statement_listed_its_files_is_not_the_statement_s() {
        let mut w = World::new(31, 1, 1, false);
        let mut archive = SqlArchive::default();
        for _ in 0..30 {
            archive.write(&mut w);
        }
        archive.freeze();
        archive.freeze();
        let scan = super::super::collection();
        let mark = archive.tick;
        for mode in [Mode::Rows(None), Mode::Count, Mode::Bounds] {
            let answer = archive.sql_statement(&mut w, (mark, &scan), mode, calm(1), true);
            archive.check_sql(answer, (mark, &scan), mode);
        }
        assert!(archive.sql.mid_releases > 0);
        assert_eq!(archive.failed, None);
    }

    #[test]
    fn the_answers_of_the_modes_are_those_of_their_rows() {
        let rows = vec![(3, 7), (1, -2), (2, 9)];
        assert_eq!(Mode::Count.answer_of(rows.clone()), Answer::Count(3));
        assert_eq!(Mode::Bounds.answer_of(rows.clone()), Answer::Bounds(Some((-2, 9))));
        assert_eq!(Mode::Rows(None).answer_of(rows), Answer::Rows(vec![(1, -2), (2, 9), (3, 7)]));
        assert_eq!(Mode::Bounds.answer_of(Vec::new()), Answer::Bounds(None));
        assert!(passes(Some(5), 5) && !passes(Some(5), 4) && passes(None, -1));
    }
}
