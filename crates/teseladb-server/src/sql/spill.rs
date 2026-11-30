//! The files a statement's operators spill (025 FR-035, `contracts/operator-api.md`): files `sql-<n>.run` of the
//! node's temporary store in `<data>/tmp`, written, read and removed by the engine's disk executor of the shard that
//! drives the statement, so a spill never blocks the shard.
//!
//! [`SqlSpill`] is the statement's store as a state machine: a request of an operator ([`IoRequest`]) becomes the
//! disk operations it needs ([`Next::Op`]), each result goes back with [`SqlSpill::resume`], and the last one gives
//! the operator's answer. The shard's coroutine waits for each operation without blocking ([`execute_on_shard`]);
//! an engine thread waits for it parked ([`execute`]). A file's chunks are appended one after another and read back by
//! their number. When the node encrypts at rest each file has a data key of its own, wrapped by the node's master key at
//! its head, and each chunk is sealed bound to the file's name and its number. Every write is checked against the
//! volume first ([`crate::spill::room`]): past 85 % used or a quarter of the volume in temporary files the statement
//! ends with `OutOfDiskSpace` (14031), as when the disk itself is full. A statement's files go when it ends, however it
//! ends ([`SqlSpill::clear`]); a node that stopped without removing them removes them at its start.
//!
//! A node without a data directory has no temporary store: its statements spill to memory.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use teseladb_crypto::at_rest::FileKey;
use teseladb_io::IoClass;
use teseladb_io::engine::disk::ShardDisk;
use teseladb_raftlog::{Disk, FileId, IoDone, IoErrno, IoOp};
use teseladb_sqlexec::driver::MemorySpillStore;
use teseladb_sqlexec::error::{INTERNAL_ERROR, OUT_OF_DISK_SPACE};
use teseladb_sqlexec::operator::{IoRequest, IoResult, SPILL_CHUNK_BYTES, SpillFile};
use teseladb_types::Bytes;

use crate::spill::{self, Space, SpillDisk, TempStore};

/// A file of the statement on disk.
#[derive(Debug)]
struct File {
    id: FileId,
    path: PathBuf,
    /// Its name, which its sealed chunks are bound to.
    name: String,
    /// Its length: where the next chunk goes.
    end: u64,
    /// Where each chunk is and how long it is on disk, by its number.
    chunks: Vec<(u64, u32)>,
    /// Its data key, when the node encrypts at rest.
    key: Option<FileKey>,
}

/// A file about to be made, with the wrapped key that goes at its head (empty in clear).
struct NewFile {
    file: File,
    head: Vec<u8>,
}

impl NewFile {
    fn make(temp: &TempStore) -> Result<NewFile, String> {
        let n = temp.next_file();
        let name = format!("sql-{n}.run");
        let (key, head) = match temp.ring() {
            Some(ring) => {
                let (key, head) = spill::new_key(ring)?;
                (Some(key), head.to_vec())
            }
            None => (None, Vec::new()),
        };
        let file = File {
            id: FileId(n),
            path: PathBuf::from(&name),
            name,
            end: head.len() as u64,
            chunks: Vec::new(),
            key,
        };
        Ok(NewFile { file, head })
    }
}

/// What the operations under way answer once done.
#[derive(Debug)]
enum Then {
    /// A chunk of `plain` bytes written at `at`, `len` bytes on disk.
    Written { file: SpillFile, at: u64, len: u32, plain: u64 },
    /// Chunk `chunk` read.
    Read { file: SpillFile, chunk: u32 },
    /// A file removed.
    Deleted,
}

/// The operations of a request still to run.
#[derive(Debug)]
struct Pending {
    ops: VecDeque<IoOp>,
    then: Then,
    read: Option<Bytes>,
}

/// What the driver must do next for the request under way.
#[derive(Debug)]
pub enum Next {
    /// Run this disk operation and resume with its result.
    Op(IoOp),
    /// Measure the space of the data volume (a `statvfs`, off the shard) and resume with it.
    Space,
    /// The request is done: hand this to the operator.
    Answer(IoResult),
}

/// What the driver resumes a request with.
#[derive(Debug)]
pub enum Resume {
    /// The result of the operation [`Next::Op`] gave.
    Done(IoDone),
    /// The space [`Next::Space`] asked for, if it could be measured.
    Space(Option<Space>),
}

/// The temporary store of one statement on one shard.
#[derive(Debug)]
pub struct SqlSpill {
    temp: Option<Arc<TempStore>>,
    memory: MemorySpillStore,
    files: BTreeMap<SpillFile, File>,
    pending: Option<Pending>,
    /// A write that waits for the volume's space.
    waiting: Option<(SpillFile, Vec<u8>)>,
    written: u64,
    most_files: usize,
}

impl Drop for SqlSpill {
    /// A store dropped without its [`SqlSpill::clear`] (a drive lost with a coroutine that failed): its files go now,
    /// removed from this thread (a rare path, so the blocking removal is taken), and their bytes stop counting in the
    /// node's temporary store. A cleared store has no file left and does nothing here.
    fn drop(&mut self) {
        if self.files.is_empty() {
            return;
        }
        let Some(temp) = self.temp.clone() else { return };
        let paths: Vec<PathBuf> = self.files.values().map(|f| temp.root().join(&f.path)).collect();
        drop(self.clear());
        for path in paths {
            // One that cannot go stays until the node's next start removes it; the log says which and why.
            if let Err(e) = std::fs::remove_file(&path) {
                let what =
                    format!("A spill file of a statement was not removed: {}", path.display());
                crate::log::defer_failure(crate::log::Level::Warn, &what, &e);
            }
        }
    }
}

fn internal(message: impl Into<String>) -> IoResult {
    IoResult::Failed { code: INTERNAL_ERROR, message: message.into() }
}

/// The answer of an operation that failed with `errno`: a full disk ends the statement with `OutOfDiskSpace`.
fn io_failed(errno: IoErrno) -> IoResult {
    match errno {
        IoErrno::NoSpace => IoResult::Failed {
            code: OUT_OF_DISK_SPACE,
            message: "the data volume is full: no room for the statement's spill".to_owned(),
        },
        other => internal(format!("a disk operation of the statement's spill failed: {other:?}")),
    }
}

/// The operations that close and remove `file`.
fn gone(file: &File) -> [IoOp; 2] {
    [IoOp::Close { file: file.id }, IoOp::Remove { path: file.path.clone() }]
}

impl SqlSpill {
    /// The store of a statement in the node's temporary store `temp`, or in memory without one.
    #[must_use]
    pub fn new(temp: Option<Arc<TempStore>>) -> SqlSpill {
        SqlSpill {
            temp,
            memory: MemorySpillStore::default(),
            files: BTreeMap::new(),
            pending: None,
            waiting: None,
            written: 0,
            most_files: 0,
        }
    }

    /// The directory whose volume the files take space from, if they go to disk.
    #[must_use]
    pub fn volume(&self) -> Option<PathBuf> {
        self.temp.as_deref().map(|t| t.volume().to_path_buf())
    }

    /// The bytes the operators spilled, before sealing.
    #[must_use]
    pub fn written_bytes(&self) -> u64 {
        self.written + self.memory.written_bytes
    }

    /// The statement's files now.
    #[must_use]
    pub fn open_files(&self) -> usize {
        self.files.len() + self.memory.open_files()
    }

    /// The most files the statement had at once.
    #[must_use]
    pub fn most_files(&self) -> usize {
        self.most_files.max(self.memory.most_files)
    }

    /// Starts `request`.
    pub fn start(&mut self, request: IoRequest) -> Next {
        let Some(temp) = self.temp.clone() else {
            return Next::Answer(self.memory.execute(request));
        };
        match request {
            IoRequest::SpillWrite { file, chunk } => {
                if chunk.len() > SPILL_CHUNK_BYTES {
                    return Next::Answer(internal(format!(
                        "a chunk of {} bytes is over the limit of a spill chunk",
                        chunk.len()
                    )));
                }
                if temp.needs_space() {
                    self.waiting = Some((file, chunk));
                    return Next::Space;
                }
                self.write(&temp, file, chunk)
            }
            IoRequest::SpillRead { file, chunk } => self.read(file, chunk),
            IoRequest::SpillDelete { file } => self.delete(&temp, file),
            // The archive is read by the scans of the cold tier, not through the temporary store.
            request @ IoRequest::ArchiveRead { .. } => Next::Answer(self.memory.execute(request)),
        }
    }

    /// Resumes the request under way with `resume`.
    pub fn resume(&mut self, resume: Resume) -> Next {
        match resume {
            Resume::Space(space) => {
                let Some(temp) = self.temp.clone() else {
                    return Next::Answer(internal("a measure of the volume for a store in memory"));
                };
                if let Some(space) = space {
                    temp.measured(space);
                }
                match self.waiting.take() {
                    Some((file, chunk)) => self.write(&temp, file, chunk),
                    None => {
                        Next::Answer(internal("a measure of the volume that no write waited for"))
                    }
                }
            }
            Resume::Done(done) => self.done(done),
        }
    }

    /// The operations that close and remove every file of the statement still there, which the driver runs when the
    /// statement ends, well or not; their bytes no longer count.
    pub fn clear(&mut self) -> Vec<IoOp> {
        self.pending = None;
        self.waiting = None;
        let files = std::mem::take(&mut self.files);
        super::metrics::spill_files_closed(files.len() as u64);
        let mut ops = Vec::with_capacity(files.len() * 2);
        for file in files.into_values() {
            if let Some(temp) = &self.temp {
                temp.sub_held(file.end);
            }
            ops.extend(gone(&file));
        }
        ops
    }

    fn write(&mut self, temp: &TempStore, file: SpillFile, chunk: Vec<u8>) -> Next {
        let plain = chunk.len() as u64;
        let made = if self.files.contains_key(&file) {
            None
        } else {
            match NewFile::make(temp) {
                Ok(made) => Some(made),
                Err(e) => return Next::Answer(internal(format!("make a spill file: {e}"))),
            }
        };
        let (name, key, index) = match (&made, self.files.get(&file)) {
            (Some(m), _) => (m.file.name.as_str(), m.file.key.as_ref(), 0),
            (None, Some(f)) => (f.name.as_str(), f.key.as_ref(), f.chunks.len()),
            (None, None) => return Next::Answer(internal("a spill file neither kept nor made")),
        };
        let data = match key {
            Some(key) => match spill::seal(key, &spill::block_aad(name, index as u64), &chunk) {
                Ok(sealed) => sealed,
                Err(e) => return Next::Answer(internal(format!("seal a spill chunk: {e}"))),
            },
            None => chunk,
        };
        let head = made.as_ref().map_or(0, |m| m.head.len() as u64);
        let len = data.len() as u64;
        if let Err(message) = temp.check(head + len) {
            return Next::Answer(IoResult::Failed { code: OUT_OF_DISK_SPACE, message });
        }
        let mut ops = VecDeque::with_capacity(3);
        if let Some(NewFile { file: made, head }) = made {
            ops.push_back(IoOp::Create { file: made.id, path: made.path.clone(), prealloc: 0 });
            if !head.is_empty() {
                let data = Bytes::from(head);
                ops.push_back(IoOp::WriteAt { file: made.id, offset: 0, data, batch: 0 });
            }
            self.files.insert(file, made);
            self.most_files = self.most_files.max(self.files.len());
            super::metrics::spill_file_opened();
        }
        let Some(f) = self.files.get_mut(&file) else {
            return Next::Answer(internal("a spill file that was just made is gone"));
        };
        let at = f.end;
        ops.push_back(IoOp::WriteAt { file: f.id, offset: at, data: Bytes::from(data), batch: 0 });
        // Counted as soon as it is asked for: a write that fails half way still holds what it wrote until the file
        // goes.
        f.end += len;
        temp.add_held(head + len);
        let len = u32::try_from(len).unwrap_or(u32::MAX);
        self.begin(ops, Then::Written { file, at, len, plain })
    }

    fn read(&mut self, file: SpillFile, chunk: u32) -> Next {
        let Some(f) = self.files.get(&file) else {
            return Next::Answer(internal(format!("no spill file {}", file.0)));
        };
        let Some(&(at, len)) = f.chunks.get(chunk as usize) else {
            return Next::Answer(internal(format!("no chunk {chunk} in spill file {}", file.0)));
        };
        let op = IoOp::ReadAt { file: f.id, offset: at, len, token: u64::from(chunk) };
        self.begin(VecDeque::from([op]), Then::Read { file, chunk })
    }

    fn delete(&mut self, temp: &TempStore, file: SpillFile) -> Next {
        let Some(f) = self.files.remove(&file) else {
            return Next::Answer(IoResult::Deleted);
        };
        temp.sub_held(f.end);
        super::metrics::spill_files_closed(1);
        self.begin(VecDeque::from(gone(&f)), Then::Deleted)
    }

    fn begin(&mut self, mut ops: VecDeque<IoOp>, then: Then) -> Next {
        let first = ops.pop_front();
        let pending = Pending { ops, then, read: None };
        match first {
            Some(op) => {
                self.pending = Some(pending);
                Next::Op(op)
            }
            None => Next::Answer(self.answer(pending)),
        }
    }

    fn done(&mut self, done: IoDone) -> Next {
        let Some(mut pending) = self.pending.take() else {
            return Next::Answer(internal("a disk result that no request waited for"));
        };
        // A file that cannot be removed stays until the node's next start removes it.
        let deleting = matches!(pending.then, Then::Deleted);
        match done {
            IoDone::Err { errno, .. } if !deleting => return Next::Answer(io_failed(errno)),
            IoDone::Read { data: Err(errno), .. } => return Next::Answer(io_failed(errno)),
            IoDone::Read { data: Ok(bytes), .. } => pending.read = Some(bytes),
            IoDone::Ok(_) | IoDone::Err { .. } => {}
        }
        match pending.ops.pop_front() {
            Some(op) => {
                self.pending = Some(pending);
                Next::Op(op)
            }
            None => Next::Answer(self.answer(pending)),
        }
    }

    fn answer(&mut self, pending: Pending) -> IoResult {
        match pending.then {
            Then::Written { file, at, len, plain } => {
                let Some(f) = self.files.get_mut(&file) else {
                    return internal("a spill file written to is gone");
                };
                f.chunks.push((at, len));
                self.written += plain;
                let chunk = u32::try_from(f.chunks.len() - 1).unwrap_or(u32::MAX);
                IoResult::Written { file, chunk }
            }
            Then::Read { file, chunk } => {
                let bytes = pending.read.map(|b| b.to_vec()).unwrap_or_default();
                let sealed = self.files.get(&file).and_then(|f| f.key.as_ref().map(|k| (f, k)));
                match sealed {
                    Some((f, key)) => {
                        match spill::open(key, &spill::block_aad(&f.name, u64::from(chunk)), &bytes)
                        {
                            Ok(plain) => IoResult::Bytes(plain),
                            Err(e) => internal(format!("open a spill chunk: {e}")),
                        }
                    }
                    None => IoResult::Bytes(bytes),
                }
            }
            Then::Deleted => IoResult::Deleted,
        }
    }
}

/// The volume's space measured where the caller is: off the shard in an engine thread, at once elsewhere.
fn measure_here(volume: Option<PathBuf>) -> Option<Space> {
    let volume = volume?;
    if teseladb_io::engine::wait::in_engine_thread() {
        teseladb_io::engine::blocking::offload(move || TempStore::measure(&volume))
            .get()
            .ok()
            .flatten()
    } else {
        TempStore::measure(&volume)
    }
}

/// Runs `request` on `disk`, waiting for each operation: in an engine thread, which parks meanwhile, or where blocking
/// is allowed.
pub fn execute(spill: &mut SqlSpill, disk: &mut dyn Disk, request: IoRequest) -> IoResult {
    let mut next = spill.start(request);
    loop {
        next = match next {
            Next::Answer(result) => return result,
            Next::Op(op) => spill.resume(Resume::Done(disk.execute(op))),
            Next::Space => {
                let space = measure_here(spill.volume());
                spill.resume(Resume::Space(space))
            }
        };
    }
}

/// [`execute`] on `disk`, or without one for a store in memory, which needs none.
pub fn execute_in(
    spill: &mut SqlSpill,
    // The trait object's lifetime is its own (`Option` does not let `&mut (dyn Disk + 'static)` shorten).
    disk: Option<&mut (dyn Disk + '_)>,
    request: IoRequest,
) -> IoResult {
    match disk {
        Some(disk) => execute(spill, disk, request),
        None => match spill.start(request) {
            Next::Answer(result) => result,
            other => internal(format!("a spill without a disk asked for {other:?}")),
        },
    }
}

/// Removes the files of the statement still there on `disk`, as [`execute`] does its operations.
pub fn clear(spill: &mut SqlSpill, disk: &mut dyn Disk) {
    for op in spill.clear() {
        log_failed_removal(&disk.execute(op));
    }
}

/// A removal of a spill file that failed is logged: the file stays until the node's next start removes it, and
/// nothing else would tell why the temporary store holds it.
fn log_failed_removal(done: &IoDone) {
    if let IoDone::Err { op, errno } = done {
        let what = format!("A spill file of a statement was not removed ({op:?})");
        crate::log::defer_failure(crate::log::Level::Warn, &what, &format!("{errno:?}"));
    }
}

/// Runs `op` on the shard's executor, without blocking the shard.
async fn call(disk: &ShardDisk, op: IoOp) -> IoDone {
    let shown = op.without_data();
    disk.call(op, IoClass::Data).await.unwrap_or(IoDone::Err { op: shown, errno: IoErrno::Io })
}

/// Runs `request` from the shard's coroutine: each operation on the shard's executor and the measure of the volume on a
/// thread that is not a shard, waited for without blocking the shard.
pub async fn execute_on_shard(
    spill: &mut SqlSpill,
    disk: &ShardDisk,
    request: IoRequest,
) -> IoResult {
    let mut next = spill.start(request);
    loop {
        next = match next {
            Next::Answer(result) => return result,
            Next::Op(op) => {
                let done = call(disk, op).await;
                spill.resume(Resume::Done(done))
            }
            Next::Space => {
                let space = match spill.volume() {
                    Some(volume) => {
                        teseladb_io::engine::blocking::offload(move || TempStore::measure(&volume))
                            .await
                            .ok()
                            .flatten()
                    }
                    None => None,
                };
                spill.resume(Resume::Space(space))
            }
        };
    }
}

/// Removes the files of the statement still there, from the shard's coroutine.
pub async fn clear_on_shard(spill: &mut SqlSpill, disk: &ShardDisk) {
    for op in spill.clear() {
        log_failed_removal(&call(disk, op).await);
    }
}

/// The store of a leaf fragment this node runs for a statement of the cluster (025 FR-035): its operators spill to the
/// node's temporary store through the disk executor of the shard it runs on, which the fragment's engine thread waits
/// for parked, as the spread coordinator's drive does; a node without a data directory spills to memory.
pub struct FragmentStore {
    spill: SqlSpill,
    disk: Option<Box<dyn Disk>>,
}

impl std::fmt::Debug for FragmentStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FragmentStore")
            .field("spill", &self.spill)
            .field("on_disk", &self.disk.is_some())
            .finish()
    }
}

impl FragmentStore {
    /// The store of a fragment on the calling shard, in the node's temporary store `temp` (`None`: in memory).
    ///
    /// # Errors
    ///
    /// Outside an engine thread, or when the shard's executor of the temporary store cannot be opened.
    pub fn on_shard(temp: Option<Arc<TempStore>>) -> Result<FragmentStore, String> {
        let disk = match &temp {
            Some(t) => Some(
                spill::ShardSpillDisk::new(t.root().to_path_buf())
                    .disk()
                    .map_err(|e| format!("the temporary store: {}", e.message))?,
            ),
            None => None,
        };
        Ok(FragmentStore::over(SqlSpill::new(temp), disk))
    }

    /// The store `spill` over `disk` (`None`: in memory).
    #[must_use]
    pub fn over(spill: SqlSpill, disk: Option<Box<dyn Disk>>) -> FragmentStore {
        FragmentStore { spill, disk }
    }

    /// The statement's store.
    #[must_use]
    pub fn spill(&self) -> &SqlSpill {
        &self.spill
    }
}

impl crate::sql_fragments::FragmentSpill for FragmentStore {
    fn execute(&mut self, request: IoRequest) -> IoResult {
        execute_in(&mut self.spill, self.disk.as_deref_mut(), request)
    }

    fn clear(&mut self) {
        match self.disk.as_deref_mut() {
            Some(disk) => clear(&mut self.spill, disk),
            None => drop(self.spill.clear()),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::path::Path;

    use teseladb_crypto::at_rest::CipherMode;
    use teseladb_raftlog::MemDisk;

    use super::*;

    fn temp(ring: Option<teseladb_crypto::at_rest::Encryption>) -> Arc<TempStore> {
        let t = Arc::new(TempStore::new(PathBuf::from("tmp"), PathBuf::from("."), ring));
        // A volume of 1 GiB with 600 MiB free: room for 450 MiB and a quarter of 256 MiB.
        t.measured(Space { free: 600 << 20, total: 1 << 30 });
        t
    }

    fn names(disk: &mut MemDisk) -> Vec<PathBuf> {
        disk.list(Path::new("")).unwrap_or_default()
    }

    /// Writes `chunks` to file 0 and reads them back, removing the file.
    fn round_trip(spill: &mut SqlSpill, disk: &mut MemDisk, chunks: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let file = SpillFile(0);
        for (i, chunk) in chunks.iter().enumerate() {
            let request = IoRequest::SpillWrite { file, chunk: chunk.clone() };
            let written = execute(spill, disk, request);
            assert_eq!(written, IoResult::Written { file, chunk: i as u32 });
        }
        let back = (0..chunks.len())
            .map(|i| {
                let request = IoRequest::SpillRead { file, chunk: i as u32 };
                match execute(spill, disk, request) {
                    IoResult::Bytes(b) => b,
                    other => panic!("{other:?}"),
                }
            })
            .collect();
        assert_eq!(execute(spill, disk, IoRequest::SpillDelete { file }), IoResult::Deleted);
        back
    }

    #[test]
    fn chunks_go_to_a_file_of_the_temporary_store_and_come_back_and_the_file_goes() {
        let mut disk = MemDisk::new();
        let t = temp(None);
        let mut spill = SqlSpill::new(Some(Arc::clone(&t)));
        let chunks = [b"first chunk".to_vec(), vec![9; SPILL_CHUNK_BYTES]];
        let request = IoRequest::SpillWrite { file: SpillFile(7), chunk: chunks[0].clone() };
        assert!(matches!(execute(&mut spill, &mut disk, request), IoResult::Written { .. }));
        let on_disk = names(&mut disk);
        assert_eq!(on_disk.len(), 1);
        assert!(on_disk[0].to_string_lossy().starts_with("sql-"), "{on_disk:?}");
        assert_eq!(t.held(), chunks[0].len() as u64);
        let more = vec![chunks[1].clone()];
        let back = round_trip(&mut spill, &mut disk, &more);
        assert_eq!(back, more, "another file of the statement, numbered on its own");
        assert_eq!(names(&mut disk).len(), 1, "the removed file is gone, the other stays");
        assert_eq!(spill.written_bytes(), (chunks[0].len() + chunks[1].len()) as u64);
    }

    #[test]
    fn a_store_dropped_without_its_clear_removes_its_files_and_gives_their_bytes_back() {
        // A drive lost with its coroutine: nobody runs the store's clear. The files on the volume (here one made by
        // hand where the executor would have made it) go with the store, and the temporary store stops counting them.
        let root = std::env::temp_dir().join(format!("sql-spill-drop-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let t = Arc::new(TempStore::new(root.clone(), root.clone(), None));
        t.measured(Space { free: 600 << 20, total: 1 << 30 });
        let mut disk = MemDisk::new();
        let mut spill = SqlSpill::new(Some(Arc::clone(&t)));
        let request = IoRequest::SpillWrite { file: SpillFile(3), chunk: b"rows".to_vec() };
        assert!(matches!(execute(&mut spill, &mut disk, request), IoResult::Written { .. }));
        let name = names(&mut disk).remove(0);
        std::fs::write(root.join(&name), b"rows").unwrap();
        assert_eq!(t.held(), 4);
        drop(spill);
        assert_eq!(t.held(), 0, "its bytes no longer count");
        assert!(!root.join(&name).exists(), "its file is gone");
        let _ = std::fs::remove_dir(&root);
    }

    #[test]
    fn a_node_that_encrypts_seals_every_chunk_and_reads_it_back() {
        for mode in [CipherMode::Cbc, CipherMode::Gcm] {
            let mut disk = MemDisk::new();
            let ring = crate::at_rest::ring(&[3; crate::at_rest::KEY_LEN], mode);
            let mut spill = SqlSpill::new(Some(temp(Some(ring))));
            let secret = b"a row nobody may read on disk".repeat(100);
            let file = SpillFile(4);
            let request = IoRequest::SpillWrite { file, chunk: secret.clone() };
            assert_eq!(
                execute(&mut spill, &mut disk, request),
                IoResult::Written { file, chunk: 0 }
            );
            let path = names(&mut disk).remove(0);
            let raw = disk.read_all(&path).unwrap();
            assert!(!raw.windows(29).any(|w| w == &secret[..29]), "{mode:?}: sealed on disk");
            let request = IoRequest::SpillRead { file, chunk: 0 };
            assert_eq!(execute(&mut spill, &mut disk, request), IoResult::Bytes(secret));
            clear(&mut spill, &mut disk);
            assert!(names(&mut disk).is_empty());
        }
    }

    #[test]
    fn the_spill_stops_with_out_of_disk_space_before_the_volume_runs_short() {
        let mut disk = MemDisk::new();
        let t = Arc::new(TempStore::new(PathBuf::from("tmp"), PathBuf::from("."), None));
        // 16 % of 1 GiB free: a chunk of 1 MiB fits, two more would leave under 15 %.
        t.measured(Space { free: (1 << 30) / 100 * 16, total: 1 << 30 });
        let mut spill = SqlSpill::new(Some(Arc::clone(&t)));
        let mut codes = Vec::new();
        for _ in 0..20 {
            let request = IoRequest::SpillWrite { file: SpillFile(0), chunk: vec![1; 1 << 20] };
            match execute(&mut spill, &mut disk, request) {
                IoResult::Written { .. } => {}
                IoResult::Failed { code, .. } => codes.push(code),
                other => panic!("{other:?}"),
            }
        }
        assert!(!codes.is_empty(), "the floor of 15 % stopped it");
        assert!(codes.iter().all(|&c| c == OUT_OF_DISK_SPACE), "{codes:?}");
        clear(&mut spill, &mut disk);
        assert_eq!(t.held(), 0);
    }

    #[test]
    fn a_quarter_of_the_volume_in_temporary_files_stops_the_spill() {
        let mut disk = MemDisk::new();
        let t = Arc::new(TempStore::new(PathBuf::from("tmp"), PathBuf::from("."), None));
        t.measured(Space { free: 8 << 20, total: 8 << 20 });
        // Others (an aggregation's runs) hold 1 MiB already; the quarter is 2 MiB.
        t.add_held(1 << 20);
        let mut spill = SqlSpill::new(Some(Arc::clone(&t)));
        let one = |spill: &mut SqlSpill, disk: &mut MemDisk| {
            let request = IoRequest::SpillWrite { file: SpillFile(1), chunk: vec![0; 1 << 20] };
            execute(spill, disk, request)
        };
        assert!(matches!(one(&mut spill, &mut disk), IoResult::Written { .. }));
        assert!(matches!(
            one(&mut spill, &mut disk),
            IoResult::Failed { code: OUT_OF_DISK_SPACE, .. }
        ));
    }

    #[test]
    fn a_full_disk_ends_the_statement_with_out_of_disk_space() {
        let mut spill = SqlSpill::new(Some(temp(None)));
        let request = IoRequest::SpillWrite { file: SpillFile(0), chunk: vec![1; 10] };
        let Next::Op(create) = spill.start(request) else { panic!("a create first") };
        assert!(matches!(create, IoOp::Create { .. }));
        let Next::Op(write) = spill.resume(Resume::Done(IoDone::Ok(create))) else {
            panic!("then the write")
        };
        let full = IoDone::Err { op: write.without_data(), errno: IoErrno::NoSpace };
        let Next::Answer(answer) = spill.resume(Resume::Done(full)) else { panic!("an answer") };
        assert!(matches!(answer, IoResult::Failed { code: OUT_OF_DISK_SPACE, .. }), "{answer:?}");
    }

    #[test]
    fn a_write_measures_the_volume_first_when_no_measure_is_recent() {
        let t = Arc::new(TempStore::new(PathBuf::from("tmp"), PathBuf::from("."), None));
        let mut spill = SqlSpill::new(Some(Arc::clone(&t)));
        let request = IoRequest::SpillWrite { file: SpillFile(0), chunk: vec![1; 10] };
        assert!(matches!(spill.start(request), Next::Space));
        let full = Space { free: 10, total: 1_000 };
        let Next::Answer(answer) = spill.resume(Resume::Space(Some(full))) else {
            panic!("the measure stops it at once")
        };
        assert!(matches!(answer, IoResult::Failed { code: OUT_OF_DISK_SPACE, .. }), "{answer:?}");
        assert!(!t.needs_space());
    }

    #[test]
    fn a_statement_that_ends_leaves_no_file_and_no_counted_byte() {
        let mut disk = MemDisk::new();
        let t = temp(None);
        let mut spill = SqlSpill::new(Some(Arc::clone(&t)));
        for file in 0..3 {
            let request = IoRequest::SpillWrite { file: SpillFile(file), chunk: vec![2; 100] };
            assert!(matches!(execute(&mut spill, &mut disk, request), IoResult::Written { .. }));
        }
        assert_eq!((names(&mut disk).len(), spill.most_files()), (3, 3));
        clear(&mut spill, &mut disk);
        assert!(names(&mut disk).is_empty());
        assert_eq!((t.held(), spill.open_files()), (0, 0));
    }

    /// One disk in memory behind the fragment's store and the test.
    #[derive(Debug, Clone, Default)]
    struct SharedDisk(std::rc::Rc<std::cell::RefCell<MemDisk>>);

    impl SharedDisk {
        fn names(&self) -> Vec<PathBuf> {
            names(&mut self.0.borrow_mut())
        }
    }

    impl Disk for SharedDisk {
        fn list(&mut self, dir: &Path) -> Result<Vec<PathBuf>, IoErrno> {
            self.0.borrow_mut().list(dir)
        }

        fn read_all(&mut self, path: &Path) -> Result<Vec<u8>, IoErrno> {
            self.0.borrow_mut().read_all(path)
        }

        fn execute(&mut self, op: IoOp) -> IoDone {
            self.0.borrow_mut().execute(op)
        }
    }

    #[test]
    fn a_remote_fragment_spills_to_files_of_the_temporary_store_and_leaves_none_when_it_ends() {
        use crate::sql_fragments::FragmentSpill;

        let disk = SharedDisk::default();
        let t = temp(None);
        let mut store =
            FragmentStore::over(SqlSpill::new(Some(Arc::clone(&t))), Some(Box::new(disk.clone())));
        let file = SpillFile(3);
        let chunk = b"rows of a piece".to_vec();
        let request = IoRequest::SpillWrite { file, chunk: chunk.clone() };
        assert_eq!(store.execute(request), IoResult::Written { file, chunk: 0 });
        let on_disk = disk.names();
        assert_eq!(on_disk.len(), 1, "on the disk, not in memory");
        assert!(on_disk[0].to_string_lossy().starts_with("sql-"), "{on_disk:?}");
        assert_eq!(t.held(), chunk.len() as u64);
        let request = IoRequest::SpillRead { file, chunk: 0 };
        assert_eq!(store.execute(request), IoResult::Bytes(chunk));
        store.clear();
        assert!(disk.names().is_empty());
        assert_eq!((t.held(), store.spill().open_files()), (0, 0));
        store.clear();
        assert!(disk.names().is_empty(), "a second clear finds nothing");
    }

    #[test]
    fn without_a_temporary_store_the_statement_spills_to_memory() {
        let mut disk = MemDisk::new();
        let mut spill = SqlSpill::new(None);
        let back = round_trip(&mut spill, &mut disk, &[b"in memory".to_vec()]);
        assert_eq!(back, vec![b"in memory".to_vec()]);
        assert!(names(&mut disk).is_empty(), "nothing on disk");
    }
}
