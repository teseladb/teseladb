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
//! the nodes its walk reaches. They describe the index's segment file: a change of the segment file (written again or
//! removed, whatever the path: a drop, a redefinition, more changes, segments that came with a range) removes them,
//! and a start removes those of an index without a segment file.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use teseladb_io::engine::wait;
use teseladb_wire::commands::search_ops::{MakeFile, SearchIndexes, SegmentStore};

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
    /// Its file is to hold the bytes this makes, off the shards (F012).
    Made(Arc<Made>),
    /// Its file is to go.
    Remove,
}

/// The bytes of a file that the store makes ([`SegmentStore::put_made`], F012): once, by the
/// writer or by the first read that needs them before the writer, never on a shard. Making the
/// file of a `vectorSearch` index compacts its graphs, seconds for a large index.
struct Made {
    make: Mutex<Option<MakeFile>>,
    bytes: std::sync::OnceLock<Arc<[u8]>>,
}

impl Made {
    fn new(make: MakeFile) -> Made {
        Made { make: Mutex::new(Some(make)), bytes: std::sync::OnceLock::new() }
    }

    /// The bytes, made now if nobody made them yet; a caller that comes while another makes them
    /// waits for those.
    fn bytes(&self) -> Arc<[u8]> {
        let made = self.bytes.get_or_init(|| {
            let make = self.make.lock().unwrap_or_else(PoisonError::into_inner).take();
            make.map_or_else(|| Arc::from(&[][..]), |make| Arc::from(make()))
        });
        Arc::clone(made)
    }
}

impl std::fmt::Debug for Made {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Made").field("made", &self.bytes.get().map(|b| b.len())).finish()
    }
}

/// Two makers are the same change only when they are the same one.
impl PartialEq for Made {
    fn eq(&self, other: &Made) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Made {}

/// The bytes `change` gives a read, made off the shards for a change the store makes: `None` for
/// a removal.
fn bytes_of(change: Change) -> Result<Option<Arc<[u8]>>, String> {
    match change {
        Change::Put(bytes) => Ok(Some(bytes)),
        Change::Made(made) => wait::off_shard(move || made.bytes())
            .map(Some)
            .map_err(|e| format!("cannot make a search segment: {e}")),
        Change::Remove => Ok(None),
    }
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
    /// Records `change` of `file`; whether a writer has to start for it. The graph files of an index describe its
    /// segment file, so a change of the segment file also removes those not on disk yet ([`write_change`] removes
    /// those on disk).
    fn record(&mut self, file: File, change: Change) -> bool {
        self.push(file, change);
        if file.graph.is_none() {
            let graphs =
                File { id: file.id, graph: Some(0) }..=File { id: file.id, graph: Some(u32::MAX) };
            let put: Vec<File> = self
                .newest
                .range(graphs)
                .filter(|(_, (_, c))| !matches!(c, Change::Remove))
                .map(|(f, _)| *f)
                .collect();
            for graph in put {
                self.push(graph, Change::Remove);
            }
        }
        !std::mem::replace(&mut self.writing, true)
    }

    /// Queues `change` of `file` as its newest.
    fn push(&mut self, file: File, change: Change) {
        self.last += 1;
        self.newest.insert(file, (self.last, change));
        self.queue.push_back((self.last, file));
    }

    /// The change of `file` that a read takes from memory: `Some` while one is not on disk.
    fn newest(&self, file: &File) -> Option<Change> {
        self.newest.get(file).map(|(_, c)| c.clone())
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

/// Index `id` in hexadecimal, as its files are named.
fn hex_of(id: &Id) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

/// The index of a file named `<hex>`, its identifier in hexadecimal.
fn id_of(hex: &str) -> Option<Id> {
    if hex.len() != 2 * 12 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut id = [0u8; 12];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(id)
}

/// The index of the graph file at `path`, `<id>-<graph>.hnsw`; `None` for any other file.
fn graph_of(path: &Path) -> Option<Id> {
    if path.extension()? != GRAPH_EXT {
        return None;
    }
    let (hex, graph) = path.file_stem()?.to_str()?.split_once('-')?;
    graph.parse::<u32>().ok()?;
    id_of(hex)
}

/// Removes from `dir` every graph file of index `id`, and syncs the directory when one went.
fn remove_graph_files(dir: &Path, id: &Id) -> std::io::Result<()> {
    let mut removed = false;
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if graph_of(&path) == Some(*id) {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                r => r?,
            }
            removed = true;
        }
    }
    if removed { teseladb_io::files::sync_dir(dir) } else { Ok(()) }
}

/// The path of `file` in `dir`.
fn file_of(dir: &Path, file: &File) -> PathBuf {
    let hex = hex_of(&file.id);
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
/// and the directory synced; or removed and the directory synced. A change of a segment file also removes the
/// index's graph files on disk, which describe the segment file it replaces or removes.
fn write_change(dir: &Path, id: &File, change: &Change) -> Result<(), String> {
    let path = file_of(dir, id);
    let written = write_file_change(dir, &path, change);
    let done = match id.graph {
        None => written.and_then(|()| remove_graph_files(dir, &id.id)),
        Some(_) => written,
    };
    done.map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes `change` to the file at `path` in `dir`.
fn write_file_change(dir: &Path, path: &Path, change: &Change) -> std::io::Result<()> {
    let write = |bytes: &[u8]| {
        let tmp = path.with_extension(WRITING_EXT);
        teseladb_io::files::write_whole(&tmp, bytes)
            .and_then(|()| std::fs::rename(&tmp, path))
            .and_then(|()| teseladb_io::files::sync_dir(dir))
    };
    match change {
        Change::Put(bytes) => write(bytes),
        // The writer runs off the shards: it makes the bytes here.
        Change::Made(made) => write(&made.bytes()),
        Change::Remove => match std::fs::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r.and_then(|()| teseladb_io::files::sync_dir(dir)),
        },
    }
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
        let newest = locked(&self.pending).newest(id);
        if let Some(change) = newest {
            return bytes_of(change).map(|b| b.map(|b| b.to_vec()));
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

    fn put_made(&self, id: &Id, make: MakeFile) -> Result<(), String> {
        self.change(&segment(*id), Change::Made(Arc::new(Made::new(make))));
        Ok(())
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
        let newest = locked(&self.pending).newest(&file);
        if let Some(change) = newest {
            return bytes_of(change)?.map(|b| range_of(&b, offset, len)).transpose();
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
/// The graph files of an index left without a segment file (dropped before their removal reached the disk, or
/// whose segment file was damaged) go too (026 FR-097).
pub fn open(data: &Path, indexes: &mut SearchIndexes) -> std::io::Result<()> {
    let dir = data.join(DIRECTORY);
    std::fs::create_dir_all(&dir)?;
    let mut kept = std::collections::BTreeSet::new();
    let mut graphs = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        match path.extension().and_then(|e| e.to_str()) {
            Some(SEGMENT_EXT) => {
                if !indexes.restore(&std::fs::read(&path)?) {
                    std::fs::remove_file(&path)?;
                    continue;
                }
                let stem = path.file_stem().and_then(|s| s.to_str());
                kept.extend(stem.and_then(id_of));
            }
            // A file a crash left half written.
            Some(WRITING_EXT) => std::fs::remove_file(&path)?,
            Some(GRAPH_EXT) => graphs.extend(graph_of(&path).map(|id| (id, path))),
            _ => {}
        }
    }
    for (_, path) in graphs.iter().filter(|(id, _)| !kept.contains(id)) {
        std::fs::remove_file(path)?;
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
        Shipped { collection: 7, version: 2, files: Vec::new(), unfinished: false }
    }

    fn put(b: &[u8]) -> Change {
        Change::Put(Arc::from(b))
    }

    /// What a read of `file` takes from the changes in memory: `Some` while one is not on disk.
    fn read_of(p: &Pending, file: &File) -> Option<Option<Vec<u8>>> {
        p.newest(file).map(|c| bytes_of(c).expect("bytes").map(|b| b.to_vec()))
    }

    /// F012: the file of a segment the store makes is made by its writer, off the shards, in the order of the
    /// changes; a read that comes first makes it, once.
    #[test]
    fn a_file_the_store_makes_is_made_once_by_the_writer_or_the_first_read() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let data = scratch("made");
        let dir = data.join(DIRECTORY);
        std::fs::create_dir_all(&dir).unwrap();
        let store = SegmentDir::at(dir.clone());
        let id = [4u8; 12];
        let made = Arc::new(AtomicUsize::new(0));
        let maker = |bytes: &'static [u8]| -> MakeFile {
            let made = Arc::clone(&made);
            Box::new(move || {
                made.fetch_add(1, Ordering::Relaxed);
                bytes.to_vec()
            })
        };
        store.put_made(&id, maker(b"first")).expect("put");
        let file = file_of(&dir, &segment(id));
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"first",
            "a thread that is not a shard writes it at once"
        );
        assert_eq!(
            (store.get(&id).unwrap(), made.load(Ordering::Relaxed)),
            (Some(b"first".to_vec()), 1)
        );
        // A read before the writer makes it once; the writer writes those bytes.
        let mut p = Pending::default();
        let a = segment(id);
        p.record(a, Change::Made(Arc::new(Made::new(maker(b"second")))));
        assert_eq!(read_of(&p, &a), Some(Some(b"second".to_vec())));
        assert_eq!(read_of(&p, &a), Some(Some(b"second".to_vec())));
        let (_, _, change) = p.next().expect("the change");
        write_change(&dir, &a, &change).expect("written");
        assert_eq!(
            (std::fs::read(&file).unwrap(), made.load(Ordering::Relaxed)),
            (b"second".to_vec(), 2)
        );
        std::fs::remove_dir_all(&data).unwrap();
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
        assert_eq!(read_of(&p, &a), Some(Some(b"a2".to_vec())));
        assert_eq!(read_of(&p, &b), Some(None));
        // a1 and b1 were replaced: the writer goes to a2, then to b's removal.
        assert_eq!(p.next(), Some((3, a, put(b"a2"))));
        p.done(3, &a, true);
        assert_eq!(read_of(&p, &a), None, "on disk: reads go to the file");
        // A change that comes while the writer writes another is written after it.
        assert!(!p.record(a, put(b"a3")));
        assert_eq!(p.next(), Some((4, b, Change::Remove)));
        p.done(4, &b, true);
        assert_eq!(p.next(), Some((5, a, put(b"a3"))));
        // A failure leaves it in memory.
        p.done(5, &a, false);
        assert_eq!((p.failed, read_of(&p, &a)), (1, Some(Some(b"a3".to_vec()))));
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
        assert_eq!(read_of(&p, &a), Some(Some(b"new".to_vec())));
    }

    /// 026 FR-097: a graph file of an index is written as its segment file and read by ranges; a restart leaves it.
    #[test]
    fn graph_files_are_written_read_by_ranges_and_removed() {
        let data = scratch("graph");
        open(&data, &mut SearchIndexes::default()).expect("open");
        let store = SegmentDir::at(data.join(DIRECTORY));
        let id = [5u8; 12];
        store.put(&id, &shipped().encode(&id)).expect("its segment file");
        let bytes: Vec<u8> = (0..5_000u32).map(|i| (i % 251) as u8).collect();
        store.put_graph(&id, 3, &bytes).expect("put");
        let path = data.join(DIRECTORY).join("050505050505050505050505-3.hnsw");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(store.read_graph(&id, 3, 100, 20).unwrap(), Some(bytes[100..120].to_vec()));
        assert_eq!(store.read_graph(&id, 3, 4_990, 10).unwrap(), Some(bytes[4_990..].to_vec()));
        assert!(store.read_graph(&id, 3, 4_995, 10).is_err(), "past the end");
        assert_eq!(store.read_graph(&id, 4, 0, 1).unwrap(), None, "another graph");
        assert_eq!(store.get(&id).unwrap(), Some(shipped().encode(&id)), "another file");
        // A restart leaves the graph files of an index with a segment file.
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
        use teseladb_search::segment::hnsw::{DEFAULT_M, Hnsw, Rerank};
        use teseladb_search::vector::{Quantization, Similarity};
        use teseladb_wire::commands::search_graphs::{graph_file, open_graph, put_graph};
        const NODES: usize = 6_000;
        const CANDIDATES: usize = 20;
        let data = scratch("graph-search");
        open(&data, &mut SearchIndexes::default()).expect("open");
        let store = SegmentDir::at(data.join(DIRECTORY));
        // Pseudo-random components in [-0.5, 0.5) (SplitMix64).
        let mut s = 0u64;
        let mut next = move || {
            s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        };
        let vectors: Vec<Option<Vec<f32>>> =
            (0..NODES).map(|_| Some((0..8).map(|_| next()).collect())).collect();
        for (graph, q) in [Quantization::None, Quantization::Binary].into_iter().enumerate() {
            let g = Hnsw::build(8, Similarity::Euclidean, q, DEFAULT_M, vectors.clone());
            put_graph(&store, &[9u8; 12], graph as u32, &g).expect("written");
            assert_eq!(store.unwritten(), 0, "on disk");
            let file = graph_file(&store, &[9u8; 12], graph as u32).expect("its table");
            let stored = open_graph(&file).expect("its header");
            let query = [0.1, -0.2, 0.3, 0.0, 0.25, -0.4, 0.05, 0.2];
            let got = stored.search(&query, CANDIDATES, 10, |_| true).expect("searched");
            assert_eq!(got, g.search(&query, CANDIDATES, 10, |_| true), "{q:?}");
            // Level 0 keeps the candidates times the oversampling of the quantization, and each reads at most the
            // neighbours a node keeps there, twice DEFAULT_M; the bound is below the whole graph.
            let most = CANDIDATES * Rerank::defaults(q).oversampling.max(1) * 2 * DEFAULT_M;
            assert!(most < NODES, "{q:?}: {most}");
            let read = stored.nodes_read();
            assert!(read <= most, "{q:?}: {read} nodes read, at most {most}");
        }
        std::fs::remove_dir_all(&data).unwrap();
    }

    /// The graph files in `dir`, by name.
    fn graph_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.ends_with(".hnsw"))
            .collect();
        names.sort();
        names
    }

    /// 026 FR-097: the graph files of an index describe its segment file, so a segment file written again (a rewrite,
    /// a redefinition, segments that came with a range) or removed (a drop) takes them away, on disk and in memory;
    /// those of another index stay.
    #[test]
    fn a_segment_file_written_or_removed_takes_its_graph_files() {
        let data = scratch("graph-follow");
        open(&data, &mut SearchIndexes::default()).expect("open");
        let dir = data.join(DIRECTORY);
        let store = SegmentDir::at(dir.clone());
        let (id, other) = ([5u8; 12], [6u8; 12]);
        store.put(&id, &shipped().encode(&id)).expect("put");
        for graph in [0, 3, 12] {
            store.put_graph(&id, graph, b"graph").expect("put");
        }
        store.put_graph(&other, 0, b"other").expect("put");
        // A graph file a writer of an earlier start left on disk.
        std::fs::write(dir.join("050505050505050505050505-40.hnsw"), b"old").unwrap();
        assert_eq!(graph_files(&dir).len(), 5);
        // A rewrite.
        store.put(&id, &shipped().encode(&id)).expect("rewritten");
        assert_eq!(graph_files(&dir), ["060606060606060606060606-0.hnsw"]);
        assert_eq!(store.read_graph(&id, 3, 0, 1).unwrap(), None);
        assert_eq!(store.read_graph(&other, 0, 0, 5).unwrap(), Some(b"other".to_vec()));
        // A graph written after the segment file stays until the next change of it.
        store.put_graph(&id, 1, b"graph").expect("put");
        assert_eq!(graph_files(&dir).len(), 2);
        // A drop.
        store.remove(&id).expect("removed");
        assert_eq!(graph_files(&dir), ["060606060606060606060606-0.hnsw"]);
        assert_eq!(store.read_graph(&id, 1, 0, 1).unwrap(), None);
        assert_eq!(store.failed(), 0);
        std::fs::remove_dir_all(&data).unwrap();
    }

    /// A graph change not on disk yet goes with the change of its segment file that comes after it: the read gives
    /// none at once, and nothing of it reaches the disk.
    #[test]
    fn a_graph_change_in_memory_goes_with_a_later_segment_change() {
        let mut p = Pending::default();
        let (id, other) = ([5u8; 12], [6u8; 12]);
        let graph = |id, g| File { id, graph: Some(g) };
        p.record(graph(id, 2), put(b"graph"));
        p.record(graph(other, 2), put(b"other"));
        p.record(segment(id), put(b"segment"));
        assert_eq!(read_of(&p, &graph(id, 2)), Some(None), "removed with its segment file");
        assert_eq!(read_of(&p, &graph(other, 2)), Some(Some(b"other".to_vec())));
        let mut order = Vec::new();
        while let Some((n, file, change)) = p.next() {
            order.push((file, change));
            p.done(n, &file, true);
        }
        let want = [
            (graph(other, 2), put(b"other")),
            (segment(id), put(b"segment")),
            (graph(id, 2), Change::Remove),
        ];
        assert_eq!(order, want);
        assert!(p.newest.is_empty());
    }

    /// At start the node removes the graph files of an index without a segment file (dropped while their removal had
    /// not reached the disk, or whose file was damaged) and keeps those of an index it serves.
    #[test]
    fn a_start_removes_the_graph_files_of_an_index_without_a_segment_file() {
        let data = scratch("graph-orphans");
        open(&data, &mut SearchIndexes::default()).expect("open");
        let dir = data.join(DIRECTORY);
        let id = [5u8; 12];
        std::fs::write(dir.join("050505050505050505050505.seg"), shipped().encode(&id)).unwrap();
        std::fs::write(dir.join("050505050505050505050505-0.hnsw"), b"kept").unwrap();
        std::fs::write(dir.join("060606060606060606060606-0.hnsw"), b"no segment").unwrap();
        std::fs::write(dir.join("070707070707070707070707.seg"), b"damaged").unwrap();
        std::fs::write(dir.join("070707070707070707070707-1.hnsw"), b"damaged segment").unwrap();
        std::fs::write(dir.join("notes.hnsw"), b"not a graph file").unwrap();
        open(&data, &mut SearchIndexes::default()).expect("reopen");
        assert_eq!(graph_files(&dir), ["050505050505050505050505-0.hnsw", "notes.hnsw"]);
        std::fs::remove_dir_all(&data).unwrap();
    }
}
