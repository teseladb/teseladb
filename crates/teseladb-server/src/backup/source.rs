//! The leader's side of a backup and a replica's side of a restore (039 FR-006, contract `backup-admin.md`), on the
//! core of the range:
//!
//! - A backup at mark `T` first reads what it copies of the range at `T` (a scan of one key): the read waits for the
//!   writes in flight at or below `T` and enters the read cache at `T` over the whole interval, so no write lands at or
//!   below `T` afterwards, and no transaction whose record is there commits at or below it. Then the LSM exports the
//!   versions up to `T`, and the files are opened and read piece by piece ([`CHUNK_BYTES`]) for the node that
//!   coordinates the backup. The export goes after its last piece, or after [`EXPORT_IDLE`] without a request.
//! - The record of a transaction is written a little after the mark it commits at. The records are exported apart, with
//!   those written past `T` that commit at `T` or before ([`Lsm::export_late`]): without them the rows of the
//!   transaction that were resolved would come back and the others would not. The ranges of the records are copied
//!   before those of the rows, so that a record that is no longer there had every row resolved.
//! - A restore gives every replica of the range its files piece by piece, in order. Each piece goes to the disk as it
//!   comes, and is answered once it is there. When they are all here the LSM ingests them into the range's interval,
//!   which must hold nothing. What a restore cut before it ingested is the only data that a cluster which waits for a
//!   backup has there: the LSM clears the interval and the ingestion goes again, once. The data is outside the log on
//!   every replica alike, as before any write to it.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use teseladb_hlc::Hlc;
use teseladb_lsm::{FileRef, Lsm, LsmError};
use teseladb_multiraft::MultiRaftCore;
use teseladb_raft::Role;
use teseladb_raftlog::{FileId, IoDone, IoOp};
use teseladb_range::host::{RangeError, RangeHost, ReadSpec, Reply, ReqId};
use teseladb_range::intents::commits_at;
use teseladb_range::push::TxnView;
use teseladb_range::read::ReadConcern;
use teseladb_range::snapshot::CHUNK_BYTES;
use teseladb_types::{Bytes, GroupId, Nanos, NodeId};

use super::{EXPORT_GONE, Interval, RANGE_CHANGED, RECORDS, ROWS, WEIGHTS, mark_text};
use crate::coresm::CoreSm;
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::transfer::EXPORT_IDLE;

/// File identifiers of this module on the core's disk thread, below the transfers'.
const FILE_BASE: u32 = 0x3f00_0000;
/// Identifiers this module cycles through.
const FILE_SPAN: u32 = 0x00ff_0000;

/// A backup of a range at a mark.
type ExportKey = (GroupId, Hlc);

/// A request's answer.
pub type Answer = Result<RemoteReply, RangeError>;

enum ExportState {
    /// The read at the mark is under way.
    Barrier(ReqId),
    /// The LSM exports: what is left, and the files of what ended.
    Exporting { pending: Vec<u64>, done: Vec<FileRef> },
    /// The exported files are being opened.
    Opening { files: Vec<(FileId, FileRef)>, left: usize, failed: bool },
    /// Ready to be read.
    Ready(Vec<(FileId, FileRef)>),
    /// The read at the mark failed.
    Failed(RangeError),
}

struct Export {
    serial: u64,
    interval: Interval,
    state: ExportState,
    touched: Nanos,
}

/// The files of a restore on their way to the disk.
struct Staging {
    /// Tells its writes from those of a restore that a new one replaced.
    serial: u64,
    dir: PathBuf,
    /// The files, with the bytes that came of each.
    files: Vec<FileRef>,
    /// The last of them, while more pieces of it may come.
    open: Option<FileId>,
    /// Operations of the disk under way.
    left: usize,
    /// Every file came: the ingestion starts when nothing is left.
    whole: bool,
}

enum Restore {
    Staging(Staging),
    /// The LSM ingests the files.
    Ingesting(Ingestion),
    /// The LSM clears the interval of what a cut restore left; then the ingestion goes again, with `flushed` as the
    /// range's flushed index, which the clearing takes back to 0.
    Clearing {
        id: u64,
        ingestion: Ingestion,
        flushed: u64,
    },
    /// The end: ingested, or why not.
    Done(Result<(), String>),
}

/// The files of a restore and where they go.
struct Ingestion {
    id: u64,
    refs: Vec<FileRef>,
    interval: Interval,
    cleared: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tag {
    Open(ExportKey, u64),
    Read {
        id: u64,
        key: ExportKey,
        serial: u64,
        file: u32,
        offset: u64,
    },
    /// A step of a piece of a restore; the last one of the piece has the request to answer.
    Write {
        range: GroupId,
        serial: u64,
        answers: Option<u64>,
    },
    Cleanup,
}

/// The backups and restores of a core's ranges.
pub struct Backups {
    dir: PathBuf,
    nonce: u64,
    next: u64,
    next_file: u32,
    exports: BTreeMap<ExportKey, Export>,
    restores: BTreeMap<GroupId, Restore>,
    ops: VecDeque<(IoOp, Tag)>,
    inflight: VecDeque<Tag>,
    replies: Vec<(u64, Answer)>,
}

fn not_ready() -> Answer {
    Ok(RemoteReply::Piece { ready: false, sizes: Vec::new(), data: Vec::new() })
}

fn failed(why: &str) -> RangeError {
    RangeError::Mutation(teseladb_range::host::MutationError(why.to_owned()))
}

/// What a mark gets that is below what the range keeps, whose oldest is `oldest`.
fn too_old(oldest: Hlc) -> RangeError {
    failed(&format!(
        "the history no longer reaches that mark: the oldest one is {}",
        mark_text(oldest)
    ))
}

/// The part of `[start, end)` that a backup copies: rows, or the records of the transactions and the weights of the
/// loaded models (026 FR-018). A range has one or the other.
pub fn backed_up(start: &[u8], end: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (first, last) = match start >= &ROWS.0[..] {
        true => (&ROWS.0[..], &ROWS.1[..]),
        false => (&RECORDS[..], &WEIGHTS[..]),
    };
    let end = if end.is_empty() { last } else { end.min(last) };
    (start.max(first).to_vec(), end.to_vec())
}

impl Backups {
    /// The backups of a core, with their files under `dir`; `nonce` tells this life's file names from those an earlier
    /// one may have left.
    pub fn new(dir: PathBuf, nonce: u64) -> Backups {
        Backups {
            dir,
            nonce,
            next: 0,
            next_file: 0,
            exports: BTreeMap::new(),
            restores: BTreeMap::new(),
            ops: VecDeque::new(),
            inflight: VecDeque::new(),
            replies: Vec::new(),
        }
    }

    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn name(&mut self, what: &str) -> PathBuf {
        let n = self.number();
        self.dir.join(format!("{what}-{:016x}-{n}", self.nonce))
    }

    fn file_id(&mut self) -> FileId {
        let id = FileId(FILE_BASE + self.next_file);
        self.next_file = (self.next_file + 1) % FILE_SPAN;
        id
    }

    /// The answers ready, with the identifiers [`Backups::request`] gave.
    pub fn take_replies(&mut self) -> Vec<(u64, Answer)> {
        std::mem::take(&mut self.replies)
    }

    /// Takes request `req` for range `g`; its answer comes in [`Backups::take_replies`] with `id`. A backup's piece
    /// needs the range's leader (another replica answers `NotLeader`); a restore's request goes to every replica, each
    /// of which ingests the files.
    pub fn request(
        &mut self,
        (core, host): (&mut MultiRaftCore<CoreSm>, &mut RangeHost),
        id: u64,
        (g, req): (GroupId, RemoteReq),
        now: (Nanos, u64),
    ) {
        let status = core.status(g);
        let leads = status.as_ref().is_some_and(|s| s.role == Role::Leader);
        let range = core.state_machine(g).and_then(CoreSm::range).map(|sm| {
            let (s, e) = sm.bounds();
            (backed_up(s, e), sm.gc_threshold())
        });
        let answer = match (req, range) {
            (RemoteReq::BackupFetch { at, .. }, Some((_, oldest))) if leads && at < oldest => {
                Some(Err(too_old(oldest)))
            }
            (RemoteReq::BackupFetch { interval, .. }, Some((has, _)))
                if leads && (interval.0 < has.0 || interval.1 > has.1) =>
            {
                Some(Err(failed(RANGE_CHANGED)))
            }
            (RemoteReq::BackupFetch { at, interval, file, offset }, Some(_)) if leads => {
                self.fetch((core, host), id, (g, at), (file, offset), interval, now)
            }
            (RemoteReq::RestorePiece { file, offset, data }, Some(_)) => {
                self.piece((g, id), file, offset, data)
            }
            (RemoteReq::RestoreHeld, Some(_)) => Some(Ok(self.held(g))),
            (RemoteReq::RestoreIngest { files }, Some(_)) => Some(self.ingest(g, files)),
            _ => {
                let hint = status.map_or(NodeId(0), |s| s.leader);
                Some(Err(RangeError::NotLeader { hint }))
            }
        };
        if let Some(a) = answer {
            self.replies.push((id, a));
        }
    }

    fn fetch(
        &mut self,
        (core, host): (&mut MultiRaftCore<CoreSm>, &mut RangeHost),
        id: u64,
        key: ExportKey,
        (file, offset): (u32, u64),
        interval: Interval,
        (now, wall_ms): (Nanos, u64),
    ) -> Option<Answer> {
        let Some(export) = self.exports.get_mut(&key) else {
            // Only the first piece starts a backup; a later one finds its export gone.
            if (file, offset) != (0, 0) {
                return Some(Err(failed(EXPORT_GONE)));
            }
            let spec = ReadSpec {
                g: key.0,
                key: interval.0.clone(),
                scan: Some((interval.1.clone(), 1)),
                backward: false,
                at: Some(key.1),
                concern: ReadConcern::Linearizable,
                view: TxnView::default(),
                uncertain_to: None,
            };
            let state = ExportState::Barrier(host.read_with(core, spec, now, wall_ms));
            let serial = self.number();
            self.exports.insert(key, Export { serial, interval, state, touched: now });
            return Some(not_ready());
        };
        if export.interval != interval {
            // Another interval of the range, which nobody asks for any more: it goes when it is idle.
            return Some(not_ready());
        }
        export.touched = now;
        match &export.state {
            ExportState::Failed(e) => {
                let e = e.clone();
                self.exports.remove(&key);
                Some(Err(e))
            }
            ExportState::Ready(files) if files.is_empty() => {
                self.exports.remove(&key);
                Some(Ok(RemoteReply::Piece { ready: true, sizes: Vec::new(), data: Vec::new() }))
            }
            ExportState::Ready(files) => {
                let Some((fid, size)) =
                    files.get(file as usize).map(|(f, r)| (*f, r.size)).filter(|f| offset < f.1)
                else {
                    return Some(Err(failed("no such piece in the backup")));
                };
                let len = (size - offset).min(CHUNK_BYTES as u64) as u32;
                let op = IoOp::ReadAt { file: fid, offset, len, token: id };
                let serial = export.serial;
                self.ops.push_back((op, Tag::Read { id, key, serial, file, offset }));
                None
            }
            ExportState::Barrier(_)
            | ExportState::Exporting { .. }
            | ExportState::Opening { .. } => Some(not_ready()),
        }
    }

    /// Puts a piece on the disk and answers request `id` once it is there. The first piece of the first file starts a
    /// restore again.
    fn piece(
        &mut self,
        (g, id): (GroupId, u64),
        file: u32,
        offset: u64,
        data: Vec<u8>,
    ) -> Option<Answer> {
        if (file, offset) == (0, 0) {
            if let Some(Restore::Staging(old)) = self.restores.remove(&g) {
                self.drop_staging(old);
            }
            let (serial, dir) = (self.number(), self.name("restore"));
            let staging =
                Staging { serial, dir, files: Vec::new(), open: None, left: 0, whole: false };
            self.restores.insert(g, Restore::Staging(staging));
        }
        let new = self.file_id();
        let Some(Restore::Staging(s)) = self.restores.get_mut(&g).filter(|r| !is_whole(r)) else {
            return Some(Err(failed("no restore of this range is receiving files")));
        };
        let mut ops = Vec::new();
        let (held, at) = (s.files.len(), file as usize);
        let open = match s.open {
            Some(open) if at + 1 == held && s.files[at].size == offset => open,
            _ if at == held && offset == 0 => {
                ops.extend(close(s.open.take()));
                let path = s.dir.join(format!("{file:06}.sst"));
                ops.push(IoOp::Create { file: new, path: path.clone(), prealloc: 0 });
                s.files.push(FileRef::new(path, 0));
                *s.open.insert(new)
            }
            _ => return Some(Err(failed("a restore's piece came out of order"))),
        };
        if !data.is_empty() {
            s.files[at].size += data.len() as u64;
            ops.push(IoOp::WriteAt { file: open, offset, data: Bytes::from_vec(data), batch: 0 });
        }
        if ops.is_empty() {
            return Some(Ok(RemoteReply::Restored { done: false }));
        }
        s.left += ops.len();
        let (serial, last) = (s.serial, ops.len() - 1);
        self.ops.extend(ops.into_iter().enumerate().map(|(i, op)| {
            (op, Tag::Write { range: g, serial, answers: (i == last).then_some(id) })
        }));
        None
    }

    /// What this replica has of a restore: whether it ended, and the bytes of each file that came.
    fn held(&self, g: GroupId) -> RemoteReply {
        let (ready, sizes) = match self.restores.get(&g) {
            Some(Restore::Staging(s)) => (false, s.files.iter().map(|f| f.size).collect()),
            Some(Restore::Ingesting(i) | Restore::Clearing { ingestion: i, .. }) => {
                (false, i.refs.iter().map(|f| f.size).collect())
            }
            Some(Restore::Done(r)) => (r.is_ok(), Vec::new()),
            None => (false, Vec::new()),
        };
        RemoteReply::Piece { ready, sizes, data: Vec::new() }
    }

    fn ingest(&mut self, g: GroupId, count: u32) -> Answer {
        match self.restores.get_mut(&g) {
            None => Err(failed("no restore of this range is under way")),
            Some(Restore::Done(Ok(()))) => Ok(RemoteReply::Restored { done: true }),
            Some(Restore::Done(Err(why))) => Err(failed(why)),
            Some(Restore::Ingesting(_) | Restore::Clearing { .. }) => {
                Ok(RemoteReply::Restored { done: false })
            }
            Some(Restore::Staging(s)) if s.whole => Ok(RemoteReply::Restored { done: false }),
            Some(Restore::Staging(s)) => {
                if s.files.len() != count as usize {
                    return Err(failed("the restore's files did not all come"));
                }
                // There is one open: a restore is of one file at least.
                let ops = close(s.open.take());
                (s.whole, s.left) = (true, s.left + ops.len());
                let tag = Tag::Write { range: g, serial: s.serial, answers: None };
                self.ops.extend(ops.into_iter().map(|op| (op, tag)));
                Ok(RemoteReply::Restored { done: false })
            }
        }
    }

    /// The host answered read `id`; `true` if it was the read at the mark of a backup, which then exports its interval
    /// (or fails with the read's error).
    pub fn on_host_reply(
        &mut self,
        lsm: &mut Lsm,
        id: ReqId,
        r: &Result<Reply, RangeError>,
    ) -> bool {
        let Some((key, _)) = self
            .exports
            .iter()
            .find(|(_, e)| matches!(e.state, ExportState::Barrier(b) if b == id))
        else {
            return false;
        };
        let key = *key;
        let (late, dir) = (self.name("export"), self.name("export"));
        let e = self.exports.get_mut(&key).expect("found above");
        e.state = match r {
            // The read entered the cache at the mark; an intent met at the mark is exported as it is, with its
            // transaction's record, which the backup copies too.
            Ok(_) | Err(RangeError::ReadIntent { .. }) => {
                let (start, end) = &e.interval;
                let after = end.as_slice().min(&super::PAST_RECORDS[..]);
                let mut pending = Vec::new();
                if start.as_slice() < after {
                    pending.push(lsm.export_late((start, after), key.1, commits_at, late));
                }
                let rest = start.as_slice().max(after);
                if rest < end.as_slice() {
                    pending.push(lsm.export(rest, end, key.1, dir));
                }
                ExportState::Exporting { pending, done: Vec::new() }
            }
            Err(err) => ExportState::Failed(err.clone()),
        };
        true
    }

    /// The LSM finished export `id`; the files come back if it is not one of this module's.
    pub fn on_exported(&mut self, id: u64, files: Vec<FileRef>) -> Result<(), Vec<FileRef>> {
        let found = self.exports.iter().find(
            |(_, e)| matches!(&e.state, ExportState::Exporting { pending, .. } if pending.contains(&id)),
        );
        let Some(key) = found.map(|(k, _)| *k) else { return Err(files) };
        let e = self.exports.get_mut(&key).expect("found above");
        let serial = e.serial;
        let ExportState::Exporting { pending, done } = &mut e.state else {
            unreachable!("found above")
        };
        pending.retain(|p| *p != id);
        done.extend(files);
        if !pending.is_empty() {
            return Ok(());
        }
        let done = std::mem::take(done);
        let files: Vec<(FileId, FileRef)> = done.into_iter().map(|f| (self.file_id(), f)).collect();
        for (fid, f) in &files {
            let op = IoOp::Open { file: *fid, path: f.path.clone() };
            self.ops.push_back((op, Tag::Open(key, serial)));
        }
        let state = match files.len() {
            0 => ExportState::Ready(Vec::new()),
            left => ExportState::Opening { files, left, failed: false },
        };
        self.exports.get_mut(&key).expect("found above").state = state;
        Ok(())
    }

    /// The LSM finished ingestion `id`: the range of a restore it ended well, which the caller snapshots at once, so
    /// that a replica added later receives the data in a snapshot and not by replaying entries that lack it (as a range
    /// born from a split). An interval that holds data is cleared, once, and ingested again. Its result comes back if
    /// it is not one of this module's.
    pub fn on_ingested(
        &mut self,
        lsm: &mut Lsm,
        id: u64,
        r: Result<(), LsmError>,
    ) -> Result<Option<GroupId>, Result<(), LsmError>> {
        let Some(g) = self
            .restores
            .iter()
            .find(|(_, s)| matches!(s, Restore::Ingesting(i) if i.id == id))
            .map(|(g, _)| *g)
        else {
            return Err(r);
        };
        let Some(Restore::Ingesting(ingestion)) = self.restores.remove(&g) else {
            unreachable!("found above")
        };
        let why = match r {
            Ok(()) => {
                // The LSM moved the files in: their directory is empty.
                self.remove_dirs(&ingestion.refs);
                self.restores.insert(g, Restore::Done(Ok(())));
                return Ok(Some(g));
            }
            // What a restore cut before this one ingested: it goes first.
            Err(LsmError::IngestOverlap) if !ingestion.cleared => {
                let flushed = lsm.flushed_index(g);
                let id = lsm.clear_range(g, vec![ingestion.interval.clone()]);
                self.restores.insert(g, Restore::Clearing { id, ingestion, flushed });
                return Ok(None);
            }
            Err(LsmError::IngestOverlap) => {
                "the range is not empty: a restore needs an empty cluster".to_owned()
            }
            Err(other) => format!("the ingestion failed: {other}"),
        };
        self.fail(g, &ingestion.refs, why);
        Ok(None)
    }

    /// The LSM finished clearing `id`; `false` if it is not one of this module's. The restore's files are ingested
    /// again, with the range's flushed index of before the clearing.
    pub fn on_cleared(&mut self, lsm: &mut Lsm, id: u64) -> bool {
        let Some(g) = self
            .restores
            .iter()
            .find(|(_, s)| matches!(s, Restore::Clearing { id: x, .. } if *x == id))
            .map(|(g, _)| *g)
        else {
            return false;
        };
        let Some(Restore::Clearing { ingestion, flushed, .. }) = self.restores.remove(&g) else {
            unreachable!("found above")
        };
        let interval = vec![ingestion.interval.clone()];
        let id = lsm.ingest_range(ingestion.refs.clone(), interval, (g, flushed));
        self.restores.insert(g, Restore::Ingesting(Ingestion { id, cleared: true, ..ingestion }));
        true
    }

    /// Removes the directories of `files`, once the files are gone from them.
    fn remove_dirs(&mut self, files: &[FileRef]) {
        let dirs: std::collections::BTreeSet<PathBuf> =
            files.iter().filter_map(|f| f.path.parent().map(PathBuf::from)).collect();
        for path in dirs {
            self.ops.push_back((IoOp::RemoveDir { path }, Tag::Cleanup));
        }
    }

    /// Removes files and their directories.
    fn remove(&mut self, files: &[FileRef]) {
        for f in files {
            self.ops.push_back((IoOp::Remove { path: f.path.clone() }, Tag::Cleanup));
        }
        self.remove_dirs(files);
    }

    /// Lets go of the files of a restore that does not go on.
    fn drop_staging(&mut self, staging: Staging) {
        if let Some(file) = staging.open {
            self.ops.push_back((IoOp::Close { file }, Tag::Cleanup));
        }
        self.remove(&staging.files);
    }

    /// Next disk operation.
    pub fn poll_io(&mut self) -> Option<IoOp> {
        let (op, tag) = self.ops.pop_front()?;
        self.inflight.push_back(tag);
        Some(op)
    }

    /// The result of an operation of [`Backups::poll_io`].
    pub fn on_io_done(&mut self, core: &MultiRaftCore<CoreSm>, lsm: &mut Lsm, done: IoDone) {
        let tag = self.inflight.pop_front().expect("an operation of this module in flight");
        let ok = !matches!(done, IoDone::Err { .. } | IoDone::Read { data: Err(_), .. });
        match tag {
            Tag::Cleanup => {}
            Tag::Open(key, serial) => self.opened(key, serial, ok),
            Tag::Read { id, key, serial, file, offset } => {
                let data = match done {
                    IoDone::Read { data: Ok(d), .. } => Some(d.to_vec()),
                    _ => None,
                };
                self.read(id, (key, serial), (file, offset), data);
            }
            Tag::Write { range, serial, answers } => {
                let kept = self.written(core, lsm, (range, serial), ok);
                if let Some(id) = answers {
                    let answer = match kept {
                        true => Ok(RemoteReply::Restored { done: false }),
                        false => Err(failed("the restore's file was not written")),
                    };
                    self.replies.push((id, answer));
                }
            }
        }
    }

    fn opened(&mut self, key: ExportKey, serial: u64, ok: bool) {
        let Some(Export { state: ExportState::Opening { files, left, failed: f }, .. }) =
            self.exports.get_mut(&key).filter(|e| e.serial == serial)
        else {
            return;
        };
        *left -= 1;
        *f |= !ok;
        if *left > 0 {
            return;
        }
        if *f {
            self.drop_export(key);
            return;
        }
        let files = std::mem::take(files);
        self.exports.get_mut(&key).expect("matched above").state = ExportState::Ready(files);
    }

    fn read(
        &mut self,
        id: u64,
        (key, serial): (ExportKey, u64),
        (file, offset): (u32, u64),
        data: Option<Vec<u8>>,
    ) {
        let ready =
            self.exports.get(&key).filter(|e| e.serial == serial).and_then(|e| match &e.state {
                ExportState::Ready(files) => {
                    Some(files.iter().map(|(_, f)| f.size).collect::<Vec<u64>>())
                }
                _ => None,
            });
        let (Some(sizes), Some(data)) = (ready, data) else {
            self.replies.push((id, Err(failed("reading the backup's file failed"))));
            return;
        };
        let last =
            file as usize + 1 == sizes.len() && offset + data.len() as u64 >= sizes[file as usize];
        self.replies.push((id, Ok(RemoteReply::Piece { ready: true, sizes, data })));
        if last {
            self.drop_export(key);
        }
    }

    /// A step of a restore's files ended; whether the restore it was of goes on. The ingestion starts after the last.
    fn written(
        &mut self,
        core: &MultiRaftCore<CoreSm>,
        lsm: &mut Lsm,
        (g, serial): (GroupId, u64),
        ok: bool,
    ) -> bool {
        // A step of a restore that a new one replaced counts for nothing.
        let Some(Restore::Staging(s)) = self.restores.get_mut(&g).filter(|r| is(r, serial)) else {
            return false;
        };
        s.left -= 1;
        if ok && (s.left > 0 || !s.whole) {
            return true;
        }
        let Some(Restore::Staging(s)) = self.restores.remove(&g) else {
            unreachable!("found above")
        };
        let bounds = core.state_machine(g).and_then(CoreSm::range).map(|sm| {
            let (s, e) = sm.bounds();
            backed_up(s, e)
        });
        let why = match (ok, bounds) {
            (true, Some(interval)) => {
                let id = lsm.ingest(s.files.clone(), &interval.0, &interval.1);
                let ingestion = Ingestion { id, refs: s.files, interval, cleared: false };
                self.restores.insert(g, Restore::Ingesting(ingestion));
                return true;
            }
            (false, _) => "writing the restore's files failed",
            (true, None) => "the range left this core",
        };
        self.drop_staging(s);
        self.restores.insert(g, Restore::Done(Err(why.to_owned())));
        false
    }

    /// Ends the restore of `g` with `why`, removing its files.
    fn fail(&mut self, g: GroupId, refs: &[FileRef], why: String) {
        self.remove(refs);
        self.restores.insert(g, Restore::Done(Err(why)));
    }

    /// Closes and removes the files of an export.
    fn drop_export(&mut self, key: ExportKey) {
        let Some(e) = self.exports.remove(&key) else { return };
        let (open, files) = match e.state {
            ExportState::Opening { files, .. } | ExportState::Ready(files) => {
                files.into_iter().unzip()
            }
            // The files of the exports that ended are not open; those still under way come back to the caller of
            // `on_exported`.
            ExportState::Exporting { done, .. } => (Vec::new(), done),
            ExportState::Barrier(_) | ExportState::Failed(_) => (Vec::new(), Vec::new()),
        };
        for file in open {
            self.ops.push_back((IoOp::Close { file }, Tag::Cleanup));
        }
        self.remove(&files);
    }

    /// Removes the exports nobody asked for in [`EXPORT_IDLE`].
    pub fn tick(&mut self, now: Nanos) {
        let idle: Vec<ExportKey> = self
            .exports
            .iter()
            .filter(|(_, e)| now.saturating_since(e.touched) >= EXPORT_IDLE)
            .map(|(k, _)| *k)
            .collect();
        for key in idle {
            self.drop_export(key);
        }
    }
}

/// What ends a file that was written.
fn close(open: Option<FileId>) -> Vec<IoOp> {
    open.map_or_else(Vec::new, |file| vec![IoOp::Sync { file, batch: 0 }, IoOp::Close { file }])
}

/// Whether every file of a restore came already.
fn is_whole(r: &Restore) -> bool {
    matches!(r, Restore::Staging(s) if s.whole)
}

/// Whether a restore is the one that receives files as `serial`.
fn is(r: &Restore, serial: u64) -> bool {
    matches!(r, Restore::Staging(s) if s.serial == serial)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
