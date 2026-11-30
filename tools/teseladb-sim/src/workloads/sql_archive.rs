//! The `sql-archive` workload (025 FR-064, FR-065, FR-088, SC-010, T159): the cold tier of one range with
//! `archive.release`, in memory, with the simulator's object store (`objstore::MemStore`).
//!
//! Each client turn draws one step of the range's life:
//!
//! - a write of a document (a key, a date in the rule's field, a number); one whose date is below the cut is refused,
//!   as the range refuses it from the `Freeze` on (a document keeps its date, so an update of a frozen one is refused
//!   too);
//! - a `Freeze` that raises the cut;
//! - the archive job of the next window `[low, high)` under the cut: the documents of the window read at a mark are
//!   written as an object to the store, the manifest takes its entry, and the range's `Release` notes the window at a
//!   later mark (the store may be down: then the job writes nothing and tries again later);
//! - the store going down or up;
//! - a read of keys at a mark drawn from the whole history, before and after each `Release`: the local documents the
//!   range does not hide (`Archive::hides`) and the rows of the files the read takes (`files_to_read`), filtered by
//!   each file's keys. It must give each document visible at the mark once, with its version at the mark: the rows
//!   the cluster gave (SC-010), checked by `sql_equivalence`.
//!
//! The faulty variant `archive_read_before_release` reads the files of windows released above the mark too: a read
//! between a file's writing and its `Release` gets the window's documents twice.

use teseladb_hlc::Hlc;
use teseladb_meta::archive::{ArchiveRule, ArchiveState, ManifestEntry};
use teseladb_objstore::client::{Op, Reply};
use teseladb_raftlog::Completions;
use teseladb_range::archive::{Archive, FIRST, Released, Span};
use teseladb_sql::archive::files_to_read;
use teseladb_types::Nanos;

use crate::checkers::Violation;
use crate::checkers::sql_equivalence::CHECKER;
use crate::objstore::MemStore;
use crate::workloads::Workload;
use crate::world::{Event, World};

/// Clients drawing steps.
const CLIENTS: u32 = 2;
/// The rule's date field.
const FIELD: &str = "d";
/// Dates are drawn in `[0, DATES)`; the cut rises by `CUT_STEP` up to `DATES`.
const DATES: u64 = 1_000;
const CUT_STEP: i64 = 100;
/// Keys of the collection.
const KEYS: u64 = 40;

/// A version of a document: the mark it was written at, its date and its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    mark: u64,
    date: i64,
    n: i64,
}

/// A document as a read gives it: its key, date and number.
type Row = (Vec<u8>, i64, i64);

/// The `sql-archive` workload.
#[derive(Debug)]
pub struct SqlArchive {
    /// The versions of each document, oldest first.
    docs: std::collections::BTreeMap<Vec<u8>, Vec<Version>>,
    archive: Archive,
    manifest: ArchiveState,
    store: MemStore,
    down: bool,
    /// The last mark given.
    tick: u64,
    /// The cut (`None` before the first `Freeze`) and where the next released window starts.
    cut: Option<i64>,
    released_to: i64,
    /// Reads checked, reads the store's outage stopped, windows released.
    reads: u64,
    retried: u64,
    releases: u64,
    failed: Option<Violation>,
}

impl Default for SqlArchive {
    fn default() -> SqlArchive {
        SqlArchive {
            docs: std::collections::BTreeMap::new(),
            archive: Archive::default(),
            manifest: ArchiveState {
                rule: Some(rule()),
                field: FIELD.into(),
                ..ArchiveState::default()
            },
            store: MemStore::default(),
            down: false,
            tick: 0,
            cut: None,
            released_to: FIRST,
            reads: 0,
            retried: 0,
            releases: 0,
            failed: None,
        }
    }
}

/// The collection's rule: archived and released.
fn rule() -> ArchiveRule {
    ArchiveRule { field: FIELD.into(), after_seconds: 0, release: true }
}

/// The collection's keys.
fn collection() -> Span {
    (b"k".to_vec(), b"l".to_vec())
}

fn key_of(i: u64) -> Vec<u8> {
    format!("k{i:04}").into_bytes()
}

fn hlc(mark: u64) -> Hlc {
    Hlc { physical: mark, logical: 0 }
}

fn inside(span: &Span, key: &[u8]) -> bool {
    span.0.as_slice() <= key && (span.1.is_empty() || key < span.1.as_slice())
}

/// The version of a document a read at `mark` sees.
fn visible(versions: &[Version], mark: u64) -> Option<Version> {
    versions.iter().rev().find(|v| v.mark <= mark).copied()
}

/// The rows of an archived file: one line per document, `key,date,number`.
fn encode(rows: &[Row]) -> Vec<u8> {
    let mut out = String::new();
    for (key, date, n) in rows {
        out.push_str(&format!("{},{date},{n}\n", String::from_utf8_lossy(key)));
    }
    out.into_bytes()
}

/// The rows [`encode`] wrote.
fn decode(bytes: &[u8]) -> Result<Vec<Row>, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| format!("an archived file: {e}"))?;
    text.lines()
        .map(|line| {
            let mut parts = line.split(',');
            let (Some(key), Some(date), Some(n), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(format!("an archived row: {line}"));
            };
            let number = |s: &str| s.parse::<i64>().map_err(|e| format!("{line}: {e}"));
            Ok((key.as_bytes().to_vec(), number(date)?, number(n)?))
        })
        .collect()
}

impl SqlArchive {
    /// A new workload (it runs no cluster: the range, its archive and the store are modelled here).
    pub fn boxed(_nodes: u32, _cores: u16) -> Box<dyn Workload> {
        Box::new(SqlArchive::default())
    }

    fn fail(&mut self, detail: String) {
        if self.failed.is_none() {
            self.failed = Some(Violation::safety(CHECKER, detail));
        }
    }

    fn next_turn(w: &mut World, client: u32) {
        let at = w.now() + Nanos::from_millis(w.rng.range(10, 50));
        w.schedule(at, Event::Client { client });
    }

    fn turn(&mut self, w: &mut World) {
        match w.rng.range(0, 100) {
            0..=44 => self.write(w),
            45..=52 => self.freeze(),
            53..=67 => self.release(w),
            68..=72 => {
                self.down = !self.down;
                self.store.set_down(self.down);
            }
            _ => self.read(w),
        }
    }

    /// A write of a document, refused below the cut.
    fn write(&mut self, w: &mut World) {
        let key = key_of(w.rng.range(0, KEYS));
        let date = match self.docs.get(&key).and_then(|versions| versions.last()) {
            Some(version) => version.date,
            None => w.rng.range(0, DATES) as i64,
        };
        if self.cut.is_some_and(|cut| date < cut) {
            return;
        }
        self.tick += 1;
        let n = w.rng.range(0, 1_000) as i64;
        self.docs.entry(key).or_default().push(Version { mark: self.tick, date, n });
    }

    /// A `Freeze` that raises the cut.
    fn freeze(&mut self) {
        let below = self.cut.map_or(CUT_STEP, |cut| cut + CUT_STEP);
        if below > DATES as i64 {
            return;
        }
        match self.archive.freeze(&collection(), FIELD, below) {
            Ok(archive) => {
                self.tick += 1;
                self.archive = archive;
                self.cut = Some(below);
            }
            Err(refusal) => self.fail(format!("a Freeze to {below} refused: {refusal:?}")),
        }
    }

    /// The archive job of the next window under the cut: the file, its entry, then the `Release`.
    fn release(&mut self, w: &mut World) {
        let Some(cut) = self.cut else { return };
        let low = self.released_to;
        let floor = low.max(0);
        if floor >= cut {
            return;
        }
        let high = w.rng.range(floor as u64 + 1, cut as u64 + 1) as i64;
        self.tick += 1;
        let file_mark = self.tick;
        let rows: Vec<Row> = self
            .docs
            .iter()
            .filter_map(|(key, versions)| visible(versions, file_mark).map(|v| (key.clone(), v)))
            .filter(|(_, v)| low <= v.date && v.date < high)
            .map(|(key, v)| (key, v.date, v.n))
            .collect();
        let id = self.manifest.next_entry.max(1);
        let object = format!("archive/c/{id}.rows");
        let body = encode(&rows);
        let bytes = body.len() as u64;
        if self.store.apply(&Op::Put { key: object.clone(), body }).is_err() {
            // The store is down: the job writes nothing now and tries again later.
            return;
        }
        self.manifest.next_entry = id + 1;
        self.tick += 1;
        self.manifest.entries.insert(
            id,
            ManifestEntry {
                id,
                object,
                range: 1,
                span: collection(),
                window: (low, high),
                mark: hlc(file_mark),
                applied_at: hlc(self.tick),
                rows: rows.len() as u64,
                bytes,
                released: true,
                ..ManifestEntry::default()
            },
        );
        self.tick += 1;
        let part = Released {
            span: collection(),
            low,
            high,
            entry: id,
            mark: hlc(self.tick),
            indexes_cleared: false,
        };
        match self.archive.release(&collection(), part) {
            Ok(archive) => {
                self.archive = archive;
                self.released_to = high;
                self.releases += 1;
            }
            Err(refusal) => self.fail(format!("a Release of [{low}, {high}) refused: {refusal:?}")),
        }
    }

    /// A read of keys at a mark drawn from the whole history.
    fn read(&mut self, w: &mut World) {
        let mark = w.rng.range(0, self.tick + 1);
        let first = w.rng.range(0, KEYS);
        let last = w.rng.range(first, KEYS + 1);
        let scan: Span = (
            key_of(first),
            if last == KEYS { collection().1 } else { key_of(last.max(first + 1)) },
        );
        match self.rows_at(mark, mark, &scan) {
            Ok(Some(got)) => {
                self.reads += 1;
                if let Err(detail) = check(got, self.want(mark, &scan), mark, &scan) {
                    self.fail(detail);
                }
            }
            Ok(None) => self.retried += 1,
            Err(detail) => self.fail(detail),
        }
    }

    /// What a read of `scan` at `mark` gives: the local documents not hidden and the rows of the files released at or
    /// below `files_at` (the read's own mark, but for the tests of a faulty read); `None` when the store is down.
    fn rows_at(
        &mut self,
        mark: u64,
        files_at: u64,
        scan: &Span,
    ) -> Result<Option<Vec<Row>>, String> {
        let read = hlc(mark);
        let mut rows: Vec<Row> = self
            .docs
            .iter()
            .filter(|(key, _)| inside(scan, key))
            .filter_map(|(key, versions)| visible(versions, mark).map(|v| (key, v)))
            .filter(|(key, v)| !self.archive.hides(key, v.date, read))
            .map(|(key, v)| (key.clone(), v.date, v.n))
            .collect();
        let files =
            files_to_read(Some(&rule()), &self.archive, &self.manifest, hlc(files_at), scan)
                .map_err(|error| format!("the files of a read at {mark}: {error}"))?;
        for file in files {
            let bytes = match self.store.apply(&Op::Get { key: file.object.clone(), range: None }) {
                Ok(Reply::Bytes(bytes)) => bytes,
                Ok(other) => {
                    return Err(format!(
                        "the object {} of entry {}: {other:?}",
                        file.object, file.entry
                    ));
                }
                // An outage: the read fails with an error worth a retry.
                Err(_) => return Ok(None),
            };
            rows.extend(decode(&bytes)?.into_iter().filter(|(key, _, _)| inside(&file.keys, key)));
        }
        Ok(Some(rows))
    }

    /// The documents of `scan` the cluster gives at `mark`, each once.
    fn want(&self, mark: u64, scan: &Span) -> Vec<Row> {
        self.docs
            .iter()
            .filter(|(key, _)| inside(scan, key))
            .filter_map(|(key, versions)| {
                visible(versions, mark).map(|v| (key.clone(), v.date, v.n))
            })
            .collect()
    }
}

/// Whether a read gave the documents the cluster gives, each once.
fn check(mut got: Vec<Row>, mut want: Vec<Row>, mark: u64, scan: &Span) -> Result<(), String> {
    got.sort();
    want.sort();
    if got == want {
        return Ok(());
    }
    let twice: Vec<String> = got
        .windows(2)
        .filter(|pair| pair[0].0 == pair[1].0)
        .map(|pair| String::from_utf8_lossy(&pair[0].0).into_owned())
        .collect();
    Err(format!(
        "a read of [{}, {}) at {mark} over local documents and released files gave {} rows, the cluster {}; \
         documents twice: {twice:?}",
        String::from_utf8_lossy(&scan.0),
        String::from_utf8_lossy(&scan.1),
        got.len(),
        want.len()
    ))
}

impl Workload for SqlArchive {
    fn name(&self) -> &'static str {
        "sql-archive"
    }

    fn cluster(&self) -> bool {
        false
    }

    fn start(&mut self, w: &mut World) {
        for client in 0..CLIENTS {
            Self::next_turn(w, client);
        }
    }

    fn on_client(&mut self, w: &mut World, client: u32) {
        if self.failed.is_none() {
            self.turn(w);
        }
        Self::next_turn(w, client);
    }

    fn on_completions(&mut self, _w: &mut World, _node: u32, _core: u16, _c: Completions) {}

    fn on_crash(&mut self, _w: &mut World, _node: u32) {}

    fn on_restart(&mut self, _w: &mut World, _node: u32) -> Result<(), Violation> {
        self.failed.clone().map_or(Ok(()), Err)
    }

    fn on_heal(&mut self, _w: &mut World) {}

    fn finish(&mut self, _w: &mut World) -> Result<(), Violation> {
        if let Some(v) = self.failed.clone() {
            return Err(v);
        }
        if self.reads == 0 {
            return Err(Violation::liveness(
                CHECKER,
                format!(
                    "no read of the archive was checked ({} stopped by the store's outage)",
                    self.retried
                ),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn reads_at_any_mark_give_each_document_once_from_local_storage_and_released_files() {
        let mut w = World::new(7, 1, 1, false);
        let mut archive = SqlArchive::default();
        for _ in 0..2_000 {
            archive.turn(&mut w);
        }
        assert_eq!(archive.failed, None);
        assert!(archive.reads > 100, "{}", archive.reads);
        assert!(archive.releases > 3, "{}", archive.releases);
        assert_eq!(archive.finish(&mut w), Ok(()));
    }

    #[test]
    fn a_file_read_before_its_release_gives_the_documents_of_its_window_twice() {
        let mut w = World::new(11, 1, 1, false);
        let mut archive = SqlArchive::default();
        for i in 0..10 {
            archive.tick += 1;
            let version = Version { mark: archive.tick, date: (i * 10) as i64, n: i as i64 };
            archive.docs.insert(key_of(i), vec![version]);
        }
        archive.freeze();
        let before_release = archive.tick + 1;
        archive.release(&mut w);
        assert_eq!(archive.releases, 1);
        let scan = collection();
        // The read's own mark: the window is not released yet, its local documents are read and the file is not.
        let right =
            archive.rows_at(before_release, before_release, &scan).expect("rows").expect("up");
        assert_eq!(
            check(right, archive.want(before_release, &scan), before_release, &scan),
            Ok(())
        );
        // The faulty read takes the file released above its mark: its window comes twice.
        let faulty =
            archive.rows_at(before_release, archive.tick, &scan).expect("rows").expect("up");
        assert!(check(faulty, archive.want(before_release, &scan), before_release, &scan).is_err());
        // At the Release's mark the local documents are hidden and the file gives them once.
        let at = archive.tick;
        let after = archive.rows_at(at, at, &scan).expect("rows").expect("up");
        assert_eq!(check(after, archive.want(at, &scan), at, &scan), Ok(()));
    }
}
