//! Background jobs that write: flush, manifest rotation and deletion of unused files. A job is a
//! sequence of disk operations with at most one in flight; the LSM asks it for the next one when
//! the previous one is done, and installs its result when it ends.
//!
//! Order of a flush (FR-010): the SST is written and synced, the directory is synced so its name
//! survives, and only then the manifest edit that lists it (with the applied index of each range
//! it holds) is written and synced. A crash before the edit is durable leaves an unlisted file,
//! which recovery deletes; the log of each range still has the entries.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use teseladb_raftlog::IoOp;
use teseladb_types::{Bytes, GroupId};

use crate::config::{KnownRows, LsmConfig};
use crate::entry::{self, Kind};
use crate::manifest::{self, Edit, FileMeta};
use crate::memtable::Memtable;
use crate::recovery::switch_current;
use crate::sst::reader::Table;
use crate::sst::value::ValueRef;
use crate::sst::writer::{Split, TableWriter};
use crate::sst::{file_id, file_name};
use crate::value_track::{Place, SharedTrack};

/// The manifest being appended to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ManifestFile {
    pub(crate) number: u64,
    pub(crate) tail: u64,
    /// Seals each edit when the files are encrypted (013 FR-015).
    pub(crate) encryption: Option<crate::config::Encryption>,
}

impl ManifestFile {
    /// The write of `edit` at the tail, and the sync after it.
    pub(crate) fn append(&mut self, edit: &Edit) -> [IoOp; 2] {
        let region = edit.encode_with(self.encryption.as_ref().map(|e| &*e.0));
        let at = self.tail;
        self.tail += region.len() as u64;
        let file = file_id(self.number);
        [
            IoOp::WriteAt { file, offset: at, data: Bytes::from_vec(region), batch: 0 },
            IoOp::Sync { file, batch: 0 },
        ]
    }
}

/// The manifest description of a file.
pub(crate) fn file_meta(level: u8, t: &Table) -> FileMeta {
    FileMeta {
        level,
        number: t.number,
        size: t.size,
        lo: t.props.lo.clone(),
        hi: t.props.hi.clone(),
        min_ts: t.props.min_ts,
        max_ts: t.props.max_ts,
        history_of: None,
        values: t.values.iter().map(|v| (v.number, v.size)).collect(),
    }
}

/// The records of file `t` of `level` and of its history file, if it has one (FR-031).
pub(crate) fn file_metas(level: u8, t: &Table) -> impl Iterator<Item = FileMeta> {
    let history =
        t.history.as_ref().map(|h| FileMeta { history_of: Some(t.number), ..file_meta(level, h) });
    std::iter::once(file_meta(level, t)).chain(history)
}

/// A writer of a file with blocks of `format.0` bytes, codec `format.1` and the key ring of
/// `format.2`.
fn new_writer(
    format: &(usize, crate::config::Codec, Option<crate::config::Encryption>),
) -> TableWriter {
    let ring = format.2.as_ref().map(|e| &*e.0);
    TableWriter::new(format.0, format.1).sealed(ring)
}

/// `w`, writing the column pieces of 025 FR-058 in `pieces`, and the columns of the rows that `kinds` knows (032
/// FR-013) when they are one of them.
pub(crate) fn with_pieces(
    w: TableWriter,
    pieces: teseladb_keys::columns::Pieces,
    kinds: Option<&KnownRows>,
) -> TableWriter {
    w.with_column_pieces(pieces, kinds)
}

/// `w`, keeping the data blocks it writes for the block cache when `keep` (FR-048).
pub(crate) fn keeping(w: TableWriter, keep: bool) -> TableWriter {
    match keep {
        true => w.keeping_blocks(),
        false => w,
    }
}

/// `w`, storing every document whole unless `pack` (003 FR-024).
pub(crate) fn packing(w: TableWriter, pack: bool) -> TableWriter {
    match pack {
        true => w,
        false => w.unpacked(),
    }
}

/// The value file an output writes its values above the threshold to, from the first one on
/// (FR-034).
#[derive(Debug)]
pub(crate) struct ValueSink {
    threshold: usize,
    file: Option<(u64, TableWriter)>,
    /// The last blocks of its value file, kept when the file ended (FR-048).
    last: Vec<Written>,
}

/// A data block a job wrote, for the block cache (FR-048): its file's number, its own in the
/// file, and the block as it was before compression.
pub(crate) type Written = (u64, u32, Bytes);

/// The blocks `w` kept since they were last taken, as blocks of file `number`.
fn written_of(number: u64, w: &mut TableWriter) -> impl Iterator<Item = Written> {
    w.take_written().into_iter().map(move |(block, payload)| (number, block, payload))
}

impl ValueSink {
    /// A sink for values longer than `threshold` bytes.
    pub(crate) fn new(threshold: usize) -> ValueSink {
        ValueSink { threshold, file: None, last: Vec::new() }
    }

    /// Whether a version of `kind` with `value` goes to the value file.
    pub(crate) fn wants(&self, kind: Kind, value: &[u8]) -> bool {
        crate::sst::value::separates(self.threshold, kind, value)
    }

    /// Whether it started its value file.
    pub(crate) fn started(&self) -> bool {
        self.file.is_some()
    }

    /// Starts its value file `number` in `dir` with `writer`, queueing its creation.
    pub(crate) fn start(
        &mut self,
        number: u64,
        writer: TableWriter,
        dir: &std::path::Path,
        queued: &mut VecDeque<IoOp>,
    ) {
        queued.push_back(IoOp::Create {
            file: file_id(number),
            path: dir.join(file_name(number)),
            prealloc: 0,
        });
        self.file = Some((number, writer));
    }

    /// Writes the value of `ikey` to the started value file; its number and the reference.
    pub(crate) fn put(&mut self, ikey: &[u8], value: &[u8]) -> (u64, ValueRef) {
        let (number, w) = self.file.as_mut().expect("a value file started");
        (*number, w.add_alone(ikey, value))
    }

    /// The block of its value file that holds the value written last.
    pub(crate) fn last_block(&self) -> u32 {
        self.file.as_ref().map_or(0, |(_, w)| w.blocks_written().saturating_sub(1))
    }

    /// Leaves the value written last out of the blocks kept for the block cache (FR-052).
    pub(crate) fn forget_last(&mut self) {
        if let Some((_, w)) = &mut self.file {
            w.forget_last_written();
        }
    }

    /// The write of what it has ready, when that fills `chunk` bytes.
    pub(crate) fn full_chunk(&mut self, chunk: usize) -> Option<IoOp> {
        let (number, w) = self.file.as_mut().filter(|(_, w)| w.pending() >= chunk)?;
        let (at, bytes) = w.take().expect("a full chunk");
        Some(write_at(*number, at, bytes))
    }

    /// Bytes ready to write.
    pub(crate) fn pending(&self) -> usize {
        self.file.as_ref().map_or(0, |(_, w)| w.pending())
    }

    /// The blocks of its value file written since the last call, when its writer keeps them
    /// (FR-048).
    pub(crate) fn take_written(&mut self) -> Vec<Written> {
        let mut out = std::mem::take(&mut self.last);
        if let Some((number, w)) = &mut self.file {
            out.extend(written_of(*number, w));
        }
        out
    }

    /// Ends its value file, if it started one, queueing its last write and its sync.
    pub(crate) fn finish(&mut self, queued: &mut VecDeque<IoOp>) -> Option<Arc<Table>> {
        let (number, mut w) = self.file.take()?;
        let last = w.last_written();
        self.last.extend(last.into_iter().map(|(block, payload)| (number, block, payload)));
        let (chunks, table) = w.finish(number, Vec::new()).expect("a value file has values");
        write_end(number, chunks, queued);
        Some(Arc::new(table))
    }
}

/// Gives `table` the value files its references point to, from `numbers` by slot, each found
/// with `find` (FR-034).
pub(crate) fn attach_values(table: &mut Table, numbers: &[u64], find: impl Fn(u64) -> Arc<Table>) {
    table.values = numbers.iter().map(|n| find(*n)).collect();
}

/// The write of `chunk` at `offset` of file `number`.
pub(crate) fn write_at(number: u64, offset: u64, chunk: Vec<u8>) -> IoOp {
    IoOp::WriteAt { file: file_id(number), offset, data: Bytes::from_vec(chunk), batch: 0 }
}

/// Queues the last writes of file `number` ([`TableWriter::finish`]) and its sync.
pub(crate) fn write_end(number: u64, chunks: Vec<(u64, Bytes)>, queued: &mut VecDeque<IoOp>) {
    for (offset, data) in chunks {
        queued.push_back(IoOp::WriteAt { file: file_id(number), offset, data, batch: 0 });
    }
    queued.push_back(IoOp::Sync { file: file_id(number), batch: 0 });
}

/// What a finished job leaves to install.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// The oldest frozen memtable is in `table` (none if it only had applied indexes).
    Flushed { table: Option<Box<Table>>, edit: Edit },
    /// The manifest is now `manifest`.
    Rotated { manifest: ManifestFile },
    /// Files are gone from the disk.
    Deleted,
    /// A compaction or an ingestion changed the files: `added` with their level, `removed` by
    /// number.
    Changed {
        added: Vec<(u8, Table)>,
        removed: Vec<u64>,
        edit: Edit,
        /// Bytes written per collection since its dictionary, after the edit.
        dict_written: Option<crate::dict::Written>,
        /// It made room for an ingestion (FR-024).
        ingest: bool,
    },
    /// Export `id` wrote `files` (they are not part of the LSM).
    Exported { id: u64, files: Vec<crate::ingest::FileRef> },
    /// Ingestion `id` added these files with this edit, or failed and changed nothing.
    Ingested { id: u64, result: Result<(Vec<(u8, Table)>, Edit), crate::error::LsmError> },
    /// Clearing `id` of `range` over `intervals`: its flushed index went back to 0 (`edit`).
    Reset {
        id: u64,
        range: GroupId,
        intervals: Vec<(Vec<u8>, Vec<u8>)>,
        edit: Edit,
        /// Files whose keys all fall inside the intervals, removed by the edit (FR-032).
        removed: Vec<u64>,
        /// Whether a compaction must leave the intervals empty before the clearing ends.
        compact: bool,
    },
}

/// Bytes of entries a background job takes in one go before it lets its core serve something
/// else (FR-030): merging a megabyte kept the core for several milliseconds.
pub(crate) const STEP_BYTES: usize = 64 << 10;

/// Work of the end of a file a background job does in one step, in keys of its filter
/// ([`TableWriter::prepare`]): about a quarter of a millisecond (FR-030). Building the filter of
/// a file of a million keys at once kept its core 65 ms.
pub(crate) const END_STEP: usize = 4 << 10;

/// The next thing a job wants.
#[derive(Debug)]
pub(crate) enum Next {
    Op(IoOp),
    Done(Box<Outcome>),
    /// No operation to hand out yet and more to do: the job goes on when asked again (FR-030).
    More,
}

/// A flush of the oldest frozen memtable.
#[derive(Debug)]
pub(crate) struct FlushJob {
    mem: Arc<Memtable>,
    number: u64,
    /// The number of its history file, which exists once a key has a version under a value or a
    /// deletion (FR-031).
    history_number: u64,
    /// The number of its value file, which exists once a value goes apart (FR-034).
    values_number: u64,
    values: ValueSink,
    /// Its value file once ended, for the file's references.
    values_file: Option<Arc<Table>>,
    dir: PathBuf,
    chunk: usize,
    /// How its files are written: block size, codec and key ring.
    format: (usize, crate::config::Codec, Option<crate::config::Encryption>),
    writer: Option<TableWriter>,
    /// The writer of the history file, from its first version on.
    history: Option<TableWriter>,
    /// The version added just before, when it is a `Put` with its value in line: the base of the
    /// next one's delta in the history file (FR-035).
    newer: Option<(Vec<u8>, Vec<u8>)>,
    split: Split,
    /// The last internal key written; the next chunk starts after it.
    last: Option<Vec<u8>>,
    table: Option<Table>,
    edit: Edit,
    queued: VecDeque<IoOp>,
    stage: FlushStage,
    /// The last blocks of its file, kept when the file ended (FR-048).
    last_written: Vec<Written>,
    /// Whether its files keep the blocks they write for the block cache
    /// ([`LsmConfig::keep_written`]).
    keeps: bool,
    /// Where the core's newest separated values are, which this flush moves on (FR-052).
    track: Option<SharedTrack>,
}

#[derive(Debug, PartialEq, Eq)]
enum FlushStage {
    Fill,
    /// Every version is written: the ends of the file and of its history file are prepared in
    /// steps (FR-030).
    Close,
    Edit,
    Done,
}

impl FlushJob {
    /// A flush of `mem` into file `number`, with `history_number` for its history file;
    /// `next_file` is the counter after both.
    pub(crate) fn new(
        cfg: &LsmConfig,
        mem: Arc<Memtable>,
        (number, history_number, values_number): (u64, u64, u64),
        next_file: u64,
    ) -> FlushJob {
        let has_data = !mem.is_empty();
        let edit = Edit {
            flushed: mem.applied().iter().map(|(r, a)| (*r, a.last)).collect(),
            resets: Vec::new(),
            next_file,
            ..Edit::default()
        };
        let mut queued = VecDeque::new();
        if has_data {
            queued.push_back(IoOp::Create {
                file: file_id(number),
                path: cfg.dir.join(file_name(number)),
                prealloc: 0,
            });
        }
        let format = (cfg.block_bytes, cfg.codec, cfg.encryption.clone());
        FlushJob {
            mem,
            number,
            history_number,
            values_number,
            values: ValueSink::new(cfg.value_separation_bytes),
            values_file: None,
            dir: cfg.dir.clone(),
            chunk: cfg.io_chunk_bytes,
            writer: has_data.then(|| {
                let w = with_pieces(new_writer(&format), cfg.column_pieces, cfg.row_kinds.as_ref());
                keeping(packing(w, cfg.pack_documents), cfg.keep_written)
            }),
            format,
            history: None,
            newer: None,
            split: Split::default(),
            last: None,
            table: None,
            edit,
            queued,
            stage: if has_data { FlushStage::Fill } else { FlushStage::Edit },
            last_written: Vec::new(),
            keeps: cfg.keep_written,
            track: None,
        }
    }

    /// The flush telling `track` the separated values it leaves in its file and the keys it
    /// writes a newer version of (FR-052).
    pub(crate) fn tracking(self, track: SharedTrack) -> FlushJob {
        FlushJob { track: Some(track), ..self }
    }

    /// What the version `ikey` of `kind`, just written, does to the separated values of its
    /// key (FR-052). Set apart for the history, its own value, in value file `stored`, is not
    /// left for the block cache. In the file, a value or a deletion that does not only serve
    /// the history takes the values tracked under it out of the caches, and its own value is
    /// tracked from here on; an intent's is tracked beside the one under it.
    fn note_value(
        &mut self,
        ikey: &[u8],
        kind: Kind,
        stored: Option<u64>,
        (history, aside): (bool, bool),
    ) {
        let Some(track) = &self.track else { return };
        if aside {
            if stored.is_some() {
                self.values.forget_last();
            }
            return;
        }
        let mut track = track.lock();
        let (key, ts) = entry::split(ikey);
        if !history && matches!(kind, Kind::Put | Kind::Delete) && !track.is_empty() {
            track.newer(key, ts);
        }
        if let Some(file) = stored {
            track.place(key, Place { file, block: self.values.last_block(), ts });
        }
    }

    /// The data blocks its file and its value file wrote since the last call, for the block
    /// cache (FR-048): the first read of each then asks the disk for nothing.
    pub(crate) fn take_written(&mut self) -> Vec<Written> {
        let mut out = std::mem::take(&mut self.last_written);
        if let Some(w) = &mut self.writer {
            out.extend(written_of(self.number, w));
        }
        out.extend(self.values.take_written());
        out
    }

    /// The most bytes one of its two writers has ready to write.
    fn pending(&self) -> usize {
        let of = |w: &Option<TableWriter>| w.as_ref().map_or(0, TableWriter::pending);
        of(&self.writer).max(of(&self.history)).max(self.values.pending())
    }

    /// Adds a version to the file or to its history file (FR-031), which starts with its first
    /// one.
    /// `over`: the version may stand over one an older source holds at its key and mark, so it
    /// stays in the file whatever its value (FR-047).
    fn add(&mut self, ikey: &[u8], kind: Kind, value: &[u8], over: bool) {
        let apart = self.values.wants(kind, value);
        if apart && !self.values.started() {
            let w = keeping(new_writer(&self.format), self.keeps);
            self.values.start(self.values_number, w, &self.dir, &mut self.queued);
        }
        let stored = apart.then(|| self.values.put(ikey, value));
        // A delta is against the version above it of the same key (FR-035): a value that only
        // serves the history may be the first of its key in the history file.
        let newer = std::mem::take(&mut self.newer)
            .filter(|(nkey, _)| entry::logical(nkey) == entry::logical(ikey));
        if stored.is_none() && kind == Kind::Put {
            self.newer = Some((ikey.to_vec(), value.to_vec()));
        }
        let to = |w: &mut TableWriter, old: bool| match (&stored, &newer) {
            (Some((file, r)), _) => w.add_ref(ikey, kind, *file, r),
            (None, Some((nkey, nvalue))) if old => w.add_old(ikey, kind, value, (nkey, nvalue)),
            (None, _) => w.add(ikey, kind, value),
        };
        // A value that only serves the history goes to the history file, and the file takes
        // its bounds: no read by key and no scan in key order gives it. One that may stand over
        // an intent of its mark in an older source stays, since there it hides that intent
        // (FR-047). Neither counts among the versions of its key that the split sees.
        let history = stored.is_none() && crate::serves_history(entry::logical(ikey), kind, value);
        let aside = match history {
            true => !over,
            false => self.split.sets_apart(ikey, kind),
        };
        self.note_value(ikey, kind, stored.as_ref().map(|(file, _)| *file), (history, aside));
        if !aside {
            to(self.writer.as_mut().expect("a flush with data has a writer"), false);
            return;
        }
        if history {
            self.writer.as_mut().expect("a flush with data has a writer").span(ikey);
        }
        if self.history.is_none() {
            self.queued.push_back(IoOp::Create {
                file: file_id(self.history_number),
                path: self.dir.join(file_name(self.history_number)),
                prealloc: 0,
            });
            self.history = Some(new_writer(&self.format).for_history());
        }
        to(self.history.as_mut().expect("started above"), true);
    }

    /// Queues the write of what each writer has ready, when it fills a chunk.
    fn write_full_chunks(&mut self) {
        let writers = [(self.number, &mut self.writer), (self.history_number, &mut self.history)];
        for (number, w) in writers {
            let Some(w) = w.as_mut().filter(|w| w.pending() >= self.chunk) else { continue };
            let (at, chunk) = w.take().expect("a full chunk");
            self.queued.push_back(write_at(number, at, chunk));
        }
        self.queued.extend(self.values.full_chunk(self.chunk));
    }

    fn fill(&mut self) {
        let mem = Arc::clone(&self.mem);
        let resume = self.last.take();
        let mut entries = mem.from(resume.as_deref()).peekable();
        let mut last = None;
        let mut taken = 0;
        while self.pending() < self.chunk
            && taken < STEP_BYTES
            && let Some((k, s)) = entries.next()
        {
            self.add(k, s.kind, &s.value, s.over);
            taken += k.len() + s.value.len();
            last = Some(k);
        }
        let more = entries.peek().is_some();
        let next = last.map(<[u8]>::to_vec);
        drop(entries);
        self.last = next.or(resume);
        // Its step is over before the chunk is full: it goes on when asked again (FR-030).
        if more && self.pending() < self.chunk {
            return;
        }
        if more {
            self.write_full_chunks();
            return;
        }
        self.values_file = self.values.finish(&mut self.queued);
        self.stage = FlushStage::Close;
    }

    /// One step of the ends of the file and of its history file; once both are ready, their last
    /// writes and syncs are queued and the flush goes on to its edit.
    fn close(&mut self) {
        let ready = |w: &mut Option<TableWriter>| w.as_mut().is_none_or(|w| w.prepare(END_STEP));
        if !ready(&mut self.writer) || !ready(&mut self.history) {
            return;
        }
        let values = self.values_file.take();
        let find = |_| values.clone().expect("the flush's value file");
        let mem = Arc::clone(&self.mem);
        let mut w = self.writer.take().expect("a flush with data has a writer");
        self.last_written.extend(written_of(self.number, &mut w));
        let numbers = w.value_numbers();
        let (chunks, mut table) = w
            .finish(self.number, mem.tombstones().cloned().collect())
            .expect("a memtable with data writes a file");
        write_end(self.number, chunks, &mut self.queued);
        attach_values(&mut table, &numbers, find);
        if let Some(h) = self.history.take() {
            let numbers = h.value_numbers();
            let (chunks, mut history) =
                h.finish(self.history_number, Vec::new()).expect("a history file has versions");
            attach_values(&mut history, &numbers, find);
            write_end(self.history_number, chunks, &mut self.queued);
            table.history = Some(Arc::new(history));
        }
        self.queued.push_back(IoOp::SyncDir { path: self.dir.clone() });
        self.edit.adds.extend(file_metas(0, &table));
        self.table = Some(table);
        self.stage = FlushStage::Edit;
    }

    pub(crate) fn next(&mut self, manifest: &mut ManifestFile) -> Next {
        loop {
            if let Some(op) = self.queued.pop_front() {
                return Next::Op(op);
            }
            match self.stage {
                FlushStage::Fill => {
                    self.fill();
                    if self.queued.is_empty() && self.stage == FlushStage::Fill {
                        return Next::More;
                    }
                }
                FlushStage::Close => {
                    self.close();
                    if self.queued.is_empty() && self.stage == FlushStage::Close {
                        return Next::More;
                    }
                }
                FlushStage::Edit => {
                    self.queued.extend(manifest.append(&self.edit));
                    self.stage = FlushStage::Done;
                }
                FlushStage::Done => {
                    let edit = std::mem::take(&mut self.edit);
                    return Next::Done(Box::new(Outcome::Flushed {
                        table: self.table.take().map(Box::new),
                        edit,
                    }));
                }
            }
        }
    }
}

/// A sequence of operations known in advance, then an outcome.
#[derive(Debug)]
pub(crate) struct Script {
    ops: VecDeque<IoOp>,
    outcome: Option<Outcome>,
}

impl Script {
    /// Rotation to manifest `number`, which starts with `snapshot` (the whole state); the old
    /// manifest `old` goes away once `CURRENT` names the new one.
    pub(crate) fn rotate(cfg: &LsmConfig, old: u64, number: u64, snapshot: &Edit) -> Script {
        let mut next = ManifestFile { number, tail: 0, encryption: cfg.encryption.clone() };
        let mut ops = VecDeque::new();
        let path = cfg.dir.join(manifest::manifest_name(number));
        ops.push_back(IoOp::Create { file: file_id(number), path, prealloc: 0 });
        ops.extend(next.append(snapshot));
        ops.push_back(IoOp::SyncDir { path: cfg.dir.clone() });
        ops.extend(switch_current(&cfg.dir, number));
        ops.push_back(IoOp::Close { file: file_id(old) });
        ops.push_back(IoOp::Remove { path: cfg.dir.join(manifest::manifest_name(old)) });
        Script { ops, outcome: Some(Outcome::Rotated { manifest: next }) }
    }

    /// The edit that takes the flushed index of `range` back to 0, then [`Outcome::Reset`].
    /// The edit also removes `inside`, the files (level and number) whose keys all fall inside
    /// the intervals (FR-032).
    pub(crate) fn reset(
        manifest: &mut ManifestFile,
        (id, range, intervals): (u64, GroupId, Vec<(Vec<u8>, Vec<u8>)>),
        inside: Vec<(u8, u64)>,
        next_file: u64,
        compact: bool,
    ) -> Script {
        let removed = inside.iter().map(|(_, n)| *n).collect();
        let edit = Edit { resets: vec![range], removes: inside, next_file, ..Edit::default() };
        let ops = manifest.append(&edit).into_iter().collect();
        let outcome = Outcome::Reset { id, range, intervals, edit, removed, compact };
        Script { ops, outcome: Some(outcome) }
    }

    /// Closing and removing files no version holds any more.
    pub(crate) fn delete(cfg: &LsmConfig, numbers: &[u64]) -> Script {
        let mut ops = VecDeque::new();
        for n in numbers {
            ops.push_back(IoOp::Close { file: file_id(*n) });
            ops.push_back(IoOp::Remove { path: cfg.dir.join(file_name(*n)) });
        }
        Script { ops, outcome: Some(Outcome::Deleted) }
    }

    pub(crate) fn next(&mut self) -> Next {
        match self.ops.pop_front() {
            Some(op) => Next::Op(op),
            None => Next::Done(Box::new(self.outcome.take().expect("a script ends once"))),
        }
    }
}
