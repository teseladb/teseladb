//! The files of the search indexes' segments (011 FR-012): one immutable file per index,
//! `<dbpath>/search/<id>.seg`, written whole under another name, synced and renamed, so that a
//! crash leaves one whole file or the other. At start the node reads them back and serves each
//! index from the mark its file covers instead of analyzing every document again. The directory is
//! synced after each rename and removal so that they survive a crash.
//!
//! The node writes and removes them while it holds the lock of its sessions, in an engine thread
//! of a shard (023 FR-029): waiting there for the disk would block the shard, and parking the
//! thread with the lock held would leave the shard's other engine threads blocked on the lock
//! while the shard cannot run the wake-up. So a write or a removal only records the change in
//! memory and hands it to an ordered writer that runs off the shards ([`wait::spawn_off_shard`]):
//! one at a time, in the order they came, skipping a change a later one of the same index
//! replaced. Until a change is on disk, [`SegmentDir::get`] gives it from memory; a change that
//! fails stays there (its index is served from memory, and its file is written again with the
//! next change) and is logged. The reads of a file wait off the shard too, without the lock.
//!
//! An index may also have graph files, `<id>-<graph>.hnsw` (026 FR-097): the records of an HNSW graph kept as data
//! of the store, written by the same ordered writer and read by ranges off the shard, so that a search reads only
//! the nodes its walk reaches. A restart leaves them where they are; whoever writes one removes it.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use teseladb_io::engine::wait;
use teseladb_wire::commands::search_ops::{SearchIndexes, SegmentStore};

/// Directory of the segment files, under the data directory.
pub const DIRECTORY: &str = "search";

/// Extension of a segment file.
const SEGMENT_EXT: &str = "seg";

/// Extension of a file being written.
const WRITING_EXT: &str = "tmp";

/// Extension of a graph file of an index (026 FR-097).
const GRAPH_EXT: &str = "hnsw";

/// An index's identifier.
type Id = [u8; 12];

/// A file of an index: its segment file, or one of its graph files, `<id>-<graph>.hnsw`, which keep the records
/// of an HNSW graph as data of the store and are read by ranges ([`SegmentStore::read_graph`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct File {
    id: Id,
    graph: Option<u32>,
}

/// The segment file of index `id`.
fn segment(id: Id) -> File {
    File { id, graph: None }
}

/// A change of an index's file not on disk yet.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Change {
    /// Its file is to hold these bytes.
    Put(Arc<[u8]>),
    /// Its file is to go.
    Remove,
}

/// The changes not on disk yet, in their order: the writer takes them one at a time.
#[derive(Debug, Default)]
struct Pending {
    /// The number of the last change.
    last: u64,
    /// The newest change of each index not on disk yet, with its number.
    newest: BTreeMap<File, (u64, Change)>,
    /// The changes in their order, by number; one a later change replaced is skipped.
    queue: VecDeque<(u64, File)>,
    /// Whether a writer runs.
    writing: bool,
    /// Changes that failed since the node started.
    failed: u64,
}

impl Pending {
    /// Records `change` of index `id`; whether a writer has to start for it.
    fn record(&mut self, id: File, change: Change) -> bool {
        self.last += 1;
        self.newest.insert(id, (self.last, change));
        self.queue.push_back((self.last, id));
        !std::mem::replace(&mut self.writing, true)
    }

    /// What `get` gives of index `id` from memory: `Some` while a change of it is not on disk.
    fn newest(&self, id: &File) -> Option<Option<Vec<u8>>> {
        self.newest.get(id).map(|(_, c)| match c {
            Change::Put(b) => Some(b.to_vec()),
            Change::Remove => None,
        })
    }

    /// The next change to write, oldest first, past those replaced; `None` (and the writer
    /// stops) when none is left.
    fn next(&mut self) -> Option<(u64, File, Change)> {
        while let Some((n, id)) = self.queue.pop_front() {
            if let Some((m, change)) = self.newest.get(&id)
                && *m == n
            {
                return Some((n, id, change.clone()));
            }
        }
        self.writing = false;
        None
    }

    /// Change number `n` of index `id` is on disk (`ok`) or failed: once on disk it leaves
    /// memory, unless a later change of the index replaced it.
    fn done(&mut self, n: u64, id: &File, ok: bool) {
        if !ok {
            self.failed += 1;
            return;
        }
        if self.newest.get(id).is_some_and(|(m, _)| *m == n) {
            self.newest.remove(id);
        }
    }
}

/// The segment files of a node's directory.
#[derive(Debug)]
pub struct SegmentDir {
    dir: PathBuf,
    pending: Arc<Mutex<Pending>>,
}

/// The path of `file` in `dir`.
fn file_of(dir: &Path, file: &File) -> PathBuf {
    let hex: String = file.id.iter().map(|b| format!("{b:02x}")).collect();
    match file.graph {
        None => dir.join(format!("{hex}.{SEGMENT_EXT}")),
        Some(n) => dir.join(format!("{hex}-{n}.{GRAPH_EXT}")),
    }
}

/// `len` bytes from position `offset` of `bytes`.
fn range_of(bytes: &[u8], offset: u64, len: usize) -> Result<Vec<u8>, String> {
    usize::try_from(offset)
        .ok()
        .and_then(|start| bytes.get(start..start.checked_add(len)?))
        .map(<[u8]>::to_vec)
        .ok_or_else(|| format!("{len} bytes at {offset} past the end of {} bytes", bytes.len()))
}

/// `len` bytes from position `offset` of the file at `path`, none when it is not there.
fn read_range(path: &Path, offset: u64, len: usize) -> std::io::Result<Option<Vec<u8>>> {
    use std::os::unix::fs::FileExt;
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut buf = vec![0u8; len];
    file.read_exact_at(&mut buf, offset)?;
    Ok(Some(buf))
}

/// Writes `change` of index `id` to its file in `dir`: whole under another name, synced, renamed
/// and the directory synced; or removed and the directory synced.
fn write_change(dir: &Path, id: &File, change: &Change) -> Result<(), String> {
    let path = file_of(dir, id);
    let done = match change {
        Change::Put(bytes) => {
            let tmp = path.with_extension(WRITING_EXT);
            teseladb_io::files::write_whole(&tmp, bytes)
                .and_then(|()| std::fs::rename(&tmp, &path))
                .and_then(|()| teseladb_io::files::sync_dir(dir))
        }
        Change::Remove => match std::fs::remove_file(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r.and_then(|()| teseladb_io::files::sync_dir(dir)),
        },
    };
    done.map_err(|e| format!("{}: {e}", path.display()))
}

/// The changes, locked.
fn locked(p: &Mutex<Pending>) -> MutexGuard<'_, Pending> {
    p.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The writer: writes the changes of `pending` to `dir` one at a time until none is left. Runs
/// off the shards; the lock of the changes is never held while it writes.
fn write_all(dir: &Path, pending: &Mutex<Pending>) {
    loop {
        let Some((n, id, change)) = locked(pending).next() else { return };
        let written = write_change(dir, &id, &change);
        if let Err(e) = &written {
            crate::log::defer(crate::log::Pending {
                id: 0,
                msg: format!("cannot write a search segment, kept in memory: {e}"),
                attr: String::new(),
            });
        }
        locked(pending).done(n, &id, written.is_ok());
    }
}

impl SegmentDir {
    /// The segment files of directory `dir`, which exists.
    #[must_use]
    pub fn at(dir: PathBuf) -> SegmentDir {
        SegmentDir { dir, pending: Arc::default() }
    }

    /// Records `change` of index `id` and starts the writer if none runs: on a shard it runs off
    /// it, on any other thread before this returns.
    fn change(&self, id: &File, change: Change) {
        if !locked(&self.pending).record(*id, change) {
            return;
        }
        let (dir, pending) = (self.dir.clone(), Arc::clone(&self.pending));
        wait::spawn_off_shard(move || write_all(&dir, &pending));
    }

    /// Changes not on disk yet (written, failed or waiting).
    #[must_use]
    pub fn unwritten(&self) -> usize {
        locked(&self.pending).newest.len()
    }

    /// Changes that failed since the node started.
    #[must_use]
    pub fn failed(&self) -> u64 {
        locked(&self.pending).failed
    }
}

impl SegmentStore for SegmentDir {
    fn put(&self, id: &Id, bytes: &[u8]) -> Result<(), String> {
        self.change(&segment(*id), Change::Put(Arc::from(bytes)));
        Ok(())
    }

    fn get(&self, id: &Id) -> Result<Option<Vec<u8>>, String> {
        let id = &segment(*id);
        if let Some(newest) = locked(&self.pending).newest(id) {
            return Ok(newest);
        }
        let path = file_of(&self.dir, id);
        let shown = path.display().to_string();
        let read = wait::off_shard(move || match std::fs::read(&path) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        });
        read.and_then(|r| r).map_err(|e| format!("{shown}: {e}"))
    }

    fn remove(&self, id: &Id) -> Result<(), String> {
        self.change(&segment(*id), Change::Remove);
        Ok(())
    }

    fn put_graph(&self, id: &Id, graph: u32, bytes: &[u8]) -> Result<(), String> {
        self.change(&File { id: *id, graph: Some(graph) }, Change::Put(Arc::from(bytes)));
        Ok(())
    }

    fn read_graph(
        &self,
        id: &Id,
        graph: u32,
        offset: u64,
        len: usize,
    ) -> Result<Option<Vec<u8>>, String> {
        let file = File { id: *id, graph: Some(graph) };
        // A change not on disk yet is read from memory, without copying the rest of the file.
        let newest = locked(&self.pending).newest.get(&file).map(|(_, c)| c.clone());
        match newest {
            Some(Change::Put(bytes)) => return range_of(&bytes, offset, len).map(Some),
            Some(Change::Remove) => return Ok(None),
            None => {}
        }
        let path = file_of(&self.dir, &file);
        let shown = path.display().to_string();
        let read = wait::off_shard(move || read_range(&path, offset, len));
        read.and_then(|r| r).map_err(|e| format!("{shown}: {e}"))
    }

    fn remove_graph(&self, id: &Id, graph: u32) -> Result<(), String> {
        self.change(&File { id: *id, graph: Some(graph) }, Change::Remove);
        Ok(())
    }
}

/// Opens the segment files of `data`'s directory for `indexes`: creates the directory, gives
/// `indexes` every file already there and removes those that cannot be read (their index is
/// built again), and keeps the segments in that directory from now on. Runs before the engine.
pub fn open(data: &Path, indexes: &mut SearchIndexes) -> std::io::Result<()> {
    let dir = data.join(DIRECTORY);
    std::fs::create_dir_all(&dir)?;
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        match path.extension().and_then(|e| e.to_str()) {
            Some(SEGMENT_EXT) => {
                if !indexes.restore(&std::fs::read(&path)?) {
                    std::fs::remove_file(&path)?;
                }
            }
            // A file a crash left half written.
            Some(WRITING_EXT) => std::fs::remove_file(&path)?,
            _ => {}
        }
    }
    indexes.set_store(Arc::new(SegmentDir::at(dir)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_wire::commands::search_ops::Shipped;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tesela-segdir-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn shipped() -> Shipped {
        Shipped { collection: 7, version: 2, files: Vec::new() }
    }

    fn put(b: &[u8]) -> Change {
        Change::Put(Arc::from(b))
    }

    #[test]
    fn files_are_written_read_back_and_removed() {
        let data = scratch("rw");
        let mut indexes = SearchIndexes::default();
        open(&data, &mut indexes).expect("open");
        let store = SegmentDir::at(data.join(DIRECTORY));
        let id = [1u8; 12];
        let bytes = shipped().encode(&id);
        store.put(&id, &bytes).expect("put");
        let file = data.join(DIRECTORY).join("010101010101010101010101.seg");
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        let big: Vec<u8> = (0..20_000u32).map(|i| i as u8).collect();
        store.put(&id, &big).expect("put a larger one");
        assert_eq!(std::fs::read(&file).unwrap(), big);
        store.put(&id, &bytes).expect("put");
        assert_eq!(store.unwritten(), 0, "a thread that is not a shard writes before it returns");

        // A restart takes the good file, removes a damaged one and a half-written one, and
        // leaves other files alone.
        std::fs::write(data.join(DIRECTORY).join("broken.seg"), b"broken").unwrap();
        std::fs::write(data.join(DIRECTORY).join("half.tmp"), b"half").unwrap();
        std::fs::write(data.join(DIRECTORY).join("notes.txt"), b"other").unwrap();
        let mut restarted = SearchIndexes::default();
        open(&data, &mut restarted).expect("reopen");
        assert!(!data.join(DIRECTORY).join("broken.seg").exists());
        assert!(!data.join(DIRECTORY).join("half.tmp").exists());
        assert!(data.join(DIRECTORY).join("notes.txt").exists());

        assert_eq!(store.get(&id).unwrap(), Some(bytes.clone()));
        store.remove(&id).expect("remove");
        assert!(!file.exists());
        assert_eq!(store.get(&id).unwrap(), None);
        store.remove(&id).expect("a file that is not there is already removed");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn failures_are_kept_in_memory_and_counted() {
        let data = scratch("err");
        std::fs::create_dir_all(&data).unwrap();
        // The directory cannot be made under a file.
        std::fs::write(data.join("file"), b"x").unwrap();
        assert!(open(&data.join("file"), &mut SearchIndexes::default()).is_err());
        // A store whose directory is missing cannot write: what was put stays readable.
        let store = SegmentDir::at(data.join("missing"));
        store.put(&[2u8; 12], b"x").expect("recorded");
        assert_eq!(store.failed(), 1);
        assert_eq!(store.get(&[2u8; 12]).unwrap(), Some(b"x".to_vec()));
        assert!(write_change(&data.join("missing"), &segment([2u8; 12]), &put(b"x")).is_err());
        // A directory where the file should be cannot be removed as a file, nor read.
        let store = SegmentDir::at(data.clone());
        std::fs::create_dir_all(file_of(&data, &segment([3u8; 12]))).unwrap();
        assert!(store.get(&[3u8; 12]).is_err(), "a directory is not a file");
        store.remove(&[3u8; 12]).expect("recorded");
        assert_eq!(store.failed(), 1);
        assert_eq!(store.get(&[3u8; 12]).unwrap(), None, "removed, as far as reads go");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn changes_go_in_their_order_and_a_replaced_one_is_skipped() {
        let (a, b) = (segment([1u8; 12]), segment([2u8; 12]));
        let mut p = Pending::default();
        assert!(p.record(a, put(b"a1")), "the first change starts the writer");
        assert!(!p.record(b, put(b"b1")), "one writer at a time");
        assert!(!p.record(a, put(b"a2")));
        assert!(!p.record(b, Change::Remove));
        // Reads see the newest change of each index.
        assert_eq!(p.newest(&a), Some(Some(b"a2".to_vec())));
        assert_eq!(p.newest(&b), Some(None));
        // a1 and b1 were replaced: the writer goes to a2, then to b's removal.
        assert_eq!(p.next(), Some((3, a, put(b"a2"))));
        p.done(3, &a, true);
        assert_eq!(p.newest(&a), None, "on disk: reads go to the file");
        // A change that comes while the writer writes another is written after it.
        assert!(!p.record(a, put(b"a3")));
        assert_eq!(p.next(), Some((4, b, Change::Remove)));
        p.done(4, &b, true);
        assert_eq!(p.next(), Some((5, a, put(b"a3"))));
        // A failure leaves it in memory.
        p.done(5, &a, false);
        assert_eq!((p.failed, p.newest(&a)), (1, Some(Some(b"a3".to_vec()))));
        assert_eq!(p.next(), None);
        assert!(!p.writing, "the writer stopped");
        assert!(p.record(b, put(b"b2")), "and the next change starts it again");
    }

    #[test]
    fn a_change_written_while_a_later_one_came_stays_for_reads() {
        let a = segment([1u8; 12]);
        let mut p = Pending::default();
        p.record(a, put(b"old"));
        let (n, _, _) = p.next().expect("the change");
        // While the writer writes it, a newer one comes; the older one ending keeps the newer.
        p.record(a, put(b"new"));
        p.done(n, &a, true);
        assert_eq!(p.newest(&a), Some(Some(b"new".to_vec())));
    }

    /// 026 FR-097: a graph file of an index is written as its segment file and read by ranges; a restart leaves it.
    #[test]
    fn graph_files_are_written_read_by_ranges_and_removed() {
        let data = scratch("graph");
        open(&data, &mut SearchIndexes::default()).expect("open");
        let store = SegmentDir::at(data.join(DIRECTORY));
        let id = [5u8; 12];
        let bytes: Vec<u8> = (0..5_000u32).map(|i| (i % 251) as u8).collect();
        store.put_graph(&id, 3, &bytes).expect("put");
        let path = data.join(DIRECTORY).join("050505050505050505050505-3.hnsw");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(store.read_graph(&id, 3, 100, 20).unwrap(), Some(bytes[100..120].to_vec()));
        assert_eq!(store.read_graph(&id, 3, 4_990, 10).unwrap(), Some(bytes[4_990..].to_vec()));
        assert!(store.read_graph(&id, 3, 4_995, 10).is_err(), "past the end");
        assert_eq!(store.read_graph(&id, 4, 0, 1).unwrap(), None, "another graph");
        assert_eq!(store.get(&id).unwrap(), None, "the segment file is another file");
        // A restart leaves graph files alone.
        open(&data, &mut SearchIndexes::default()).expect("reopen");
        assert!(path.exists());
        store.remove_graph(&id, 3).expect("remove");
        assert!(!path.exists());
        assert_eq!(store.read_graph(&id, 3, 0, 1).unwrap(), None);
        std::fs::remove_dir_all(&data).unwrap();
    }

    /// A graph file not on disk yet is read by ranges from memory; a removal not on disk yet reads as none.
    #[test]
    fn a_graph_change_not_on_disk_is_read_from_memory() {
        let data = scratch("graph-mem");
        std::fs::create_dir_all(&data).unwrap();
        // A store whose directory is missing cannot write: what was put stays readable.
        let store = SegmentDir::at(data.join("missing"));
        store.put_graph(&[6u8; 12], 0, b"abcdef").expect("recorded");
        assert_eq!(store.failed(), 1);
        assert_eq!(store.read_graph(&[6u8; 12], 0, 2, 3).unwrap(), Some(b"cde".to_vec()));
        assert!(store.read_graph(&[6u8; 12], 0, 5, 3).is_err());
        store.remove_graph(&[6u8; 12], 0).expect("recorded");
        assert_eq!(store.read_graph(&[6u8; 12], 0, 0, 1).unwrap(), None);
        // A directory where the file should be cannot be read.
        let store = SegmentDir::at(data.clone());
        std::fs::create_dir_all(file_of(&data, &File { id: [7u8; 12], graph: Some(1) })).unwrap();
        assert!(store.read_graph(&[7u8; 12], 1, 0, 1).is_err());
        std::fs::remove_dir_all(&data).unwrap();
    }

    /// 026 FR-097: an HNSW graph written to the node's store and opened again searches like the graph in memory,
    /// reading only the nodes its walk reaches.
    #[test]
    fn a_graph_in_the_segment_directory_searches_like_the_graph_in_memory() {
        use teseladb_search::segment::hnsw::{DEFAULT_M, Hnsw};
        use teseladb_search::vector::{Quantization, Similarity};
        use teseladb_wire::commands::search_graphs::{graph_file, open_graph, put_graph};
        let data = scratch("graph-search");
        open(&data, &mut SearchIndexes::default()).expect("open");
        let store = SegmentDir::at(data.join(DIRECTORY));
        let vectors: Vec<Option<Vec<f32>>> = (0..2_000u32)
            .map(|i| {
                Some((0..8u32).map(|d| ((i * 31 + d * 17) % 97) as f32 / 97.0 - 0.5).collect())
            })
            .collect();
        for (graph, q) in [Quantization::None, Quantization::Binary].into_iter().enumerate() {
            let g = Hnsw::build(8, Similarity::Euclidean, q, DEFAULT_M, vectors.clone());
            put_graph(&store, &[9u8; 12], graph as u32, &g).expect("written");
            assert_eq!(store.unwritten(), 0, "on disk");
            let file = graph_file(&store, &[9u8; 12], graph as u32).expect("its table");
            let stored = open_graph(&file).expect("its header");
            let query = [0.1, -0.2, 0.3, 0.0, 0.25, -0.4, 0.05, 0.2];
            let got = stored.search(&query, 20, 10, |_| true).expect("searched");
            assert_eq!(got, g.search(&query, 20, 10, |_| true), "{q:?}");
            // The binary graph keeps eight times the candidates on level 0: it reaches more nodes.
            let most = if q == Quantization::None { 1_000 } else { 1_400 };
            assert!(stored.nodes_read() < most, "{} nodes read", stored.nodes_read());
        }
        std::fs::remove_dir_all(&data).unwrap();
    }
}
