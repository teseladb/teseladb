//! Compaction, size-tiered above level 2 and leveled below (FR-007, FR-008, FR-012, FR-036;
//! research R3).
//!
//! What gets compacted:
//! - with `l0_trigger` files in level 0 and level 0 lighter than level 1, the newest files of
//!   level 0 of a similar size, `l0_trigger` or more, join in one file of level 0 (a tier): a
//!   burst of flushes does not rewrite level 1 each time;
//! - with `l0_trigger` files in level 0 as heavy as level 1, or half of `l0_slow`, all of level
//!   0 and the files of level 1 they touch go to level 1 (level 0 moves whole, so a newer copy
//!   never ends below an older one);
//! - otherwise the first level over its size gives one file, in turn by key, with the files of
//!   the next level it touches;
//! - [`Lsm::compact_all`](crate::Lsm::compact_all) sends every file to the last level.
//!
//! The job reads its inputs block by block in chunks, merges them in order of precedence, applies
//! GC to each key ([`gc`]), and writes files of about `target_file_bytes`, cut only
//! between logical keys. They are synced, the directory is synced, and one manifest edit removes
//! the inputs and adds the outputs. The inputs leave the disk when no view holds them.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use teseladb_keys::Hlc;
use teseladb_raftlog::{IoErrno, IoOp};
use teseladb_types::Bytes;

use crate::config::{KnownRows, LsmConfig};
use crate::dict::Training;
use crate::entry::{self, Kind, RangeTombstone};
use crate::error::LsmError;
use crate::gc::{self, Candidate, GcTable};
use crate::ingest::FileRef;
use crate::jobs::END_STEP;
use crate::jobs::{
    ManifestFile, Next, Outcome, STEP_BYTES, ValueSink, Written, attach_values, file_metas,
    write_at, write_end,
};
use crate::manifest::Edit;
use crate::range_tombstone;
use crate::read::corrupt;
use crate::sst::block::{Block, BlockCursor};
use crate::sst::reader::Table;
use crate::sst::value::ValueRef;
use crate::sst::writer::{Split, TableWriter};
use crate::sst::{file_id, file_name};
use crate::version::Version;

/// Token of the reads of the job (block reads of views use small numbers).
pub(crate) const JOB_TOKEN: u64 = u64::MAX;

/// What a compaction takes and where it writes.
#[derive(Debug)]
pub(crate) struct Plan {
    /// Inputs with their level, in order of precedence.
    pub(crate) inputs: Vec<(u8, Arc<Table>)>,
    pub(crate) output_level: usize,
    /// Nothing below the output level touches the inputs' keys.
    pub(crate) bottommost: bool,
    /// Logical keys, in order, where an output file ends before the first key at or past each
    /// one (an ingestion's intervals, FR-024).
    pub(crate) cuts: Vec<Vec<u8>>,
    /// The number of the one output of a tier of level 0 (FR-036), taken when the compaction
    /// starts: every flush after it gets a higher number and stays above it.
    pub(crate) reserved: Option<u64>,
    /// Value files it collects (FR-034): the values its inputs keep in them are read and written
    /// again, to a value file of its own.
    pub(crate) collect: Vec<u64>,
    /// The files below the output level that touch the inputs' keys, when the output level is
    /// not 0: a key none of them may hold, whose newest version is a deletion, goes whole to
    /// the history file (FR-031). `None` keeps every such deletion in the file.
    pub(crate) below: Option<Vec<Arc<Table>>>,
    /// The intervals of a clearing for an ingestion (005 FR-012) whose keys it leaves out, with
    /// the pieces of range tombstones over them: it rewrites the files that hold them beside
    /// other keys ([`clearing_in_level`], [`clearing_of_level_zero`]).
    pub(crate) clears: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Plan {
    /// Whether `key` falls in one of the intervals the compaction clears.
    fn clears_key(&self, key: &[u8]) -> bool {
        self.clears.iter().any(|(start, end)| start.as_slice() <= key && key < end.as_slice())
    }

    /// Whether nothing below the output holds `key`, so that its deletion may leave the file.
    fn nothing_below(&self, key: &[u8]) -> bool {
        // A file's filter answers for its own versions; a chain it sent whole to its history
        // file ends in a deletion, which shows nothing through the one above it.
        self.below.as_ref().is_some_and(|files| {
            let hashes = crate::sst::filter::hashes(key);
            !files.iter().any(|t| {
                t.props.lo.as_slice() <= key
                    && key <= t.props.hi.as_slice()
                    && t.may_contain(hashes)
            })
        })
    }
}

fn span(inputs: &[(u8, Arc<Table>)]) -> (Vec<u8>, Vec<u8>) {
    let lo = inputs.iter().map(|(_, t)| t.props.lo.clone()).min().expect("inputs");
    let hi = inputs.iter().map(|(_, t)| t.props.hi.clone()).max().expect("inputs");
    (lo, hi)
}

fn plan(v: &Version, inputs: Vec<(u8, Arc<Table>)>, output_level: usize) -> Plan {
    let (lo, hi) = span(&inputs);
    let files: Vec<Arc<Table>> =
        (output_level + 1..v.levels.len()).flat_map(|l| v.overlapping(l, &lo, &hi)).collect();
    // A tier of level 0 (FR-036) writes above the older files of level 0 it leaves out, which may hold older
    // versions of its keys: an intent whose `Retract` it holds, a version under its deletion (F018).
    let older_in_level_0 = output_level == 0
        && v.overlapping(0, &lo, &hi)
            .iter()
            .any(|t| !inputs.iter().any(|(_, i)| Arc::ptr_eq(i, t)));
    let bottommost = files.is_empty() && !older_in_level_0;
    let below = (output_level > 0).then_some(files);
    Plan {
        inputs,
        output_level,
        bottommost,
        cuts: Vec::new(),
        reserved: None,
        collect: Vec::new(),
        below,
        clears: Vec::new(),
    }
}

/// Largest ratio between the sizes of the files a tier joins (FR-036).
const TIER_RATIO: u64 = 2;

/// How many of the newest files of level 0 have a similar size: none more than [`TIER_RATIO`]
/// times another (FR-036).
fn similar_newest(l0: &[Arc<Table>]) -> usize {
    let (mut lo, mut hi) = (u64::MAX, 0);
    l0.iter()
        .take_while(|t| {
            let b = t.bytes().max(1);
            (lo, hi) = (lo.min(b), hi.max(b));
            hi <= lo.saturating_mul(TIER_RATIO)
        })
        .count()
}

/// The size each level may reach before it gives a file to the next one (research R3). The
/// deepest level with data keeps its fixed size (`l1_bytes` times the ratio per level) and the
/// last one has no limit; each level above the deepest may hold a tenth of the one below it, and
/// never less than `l1_bytes`. So the deepest level keeps about nine tenths of the data, which
/// bounds the space older versions take in the levels above; fixed sizes alone would let a small
/// data set sit in a level far from full while the levels above it fill with overwritten
/// versions. Level 0 always goes to level 1, so a newer copy never ends below an older one.
pub(crate) fn level_budgets(v: &Version, cfg: &LsmConfig) -> Vec<u64> {
    let mut budgets = vec![u64::MAX; v.levels.len()];
    let Some(last) = (1..v.levels.len()).rev().find(|l| !v.levels[*l].is_empty()) else {
        return budgets;
    };
    // The deepest level with data grows to its fixed size before data goes further down.
    if last < cfg.levels {
        budgets[last] = cfg.level_bytes(last);
    }
    let mut budget: u64 = v.levels[last].iter().map(|t| t.bytes()).sum();
    for level in (1..last).rev() {
        budget = (budget / cfg.level_ratio.max(1)).max(cfg.l1_bytes);
        budgets[level] = budget;
    }
    budgets
}

/// The next compaction, if one is due. `pointers` keeps, per level, the last key compacted.
pub(crate) fn pick(
    v: &Version,
    cfg: &LsmConfig,
    pointers: &mut [Vec<u8>],
    all: bool,
) -> Option<Plan> {
    if all {
        let inputs: Vec<(u8, Arc<Table>)> = v
            .levels
            .iter()
            .enumerate()
            .flat_map(|(l, ts)| ts.iter().map(move |t| (l as u8, t.clone())))
            .collect();
        return (!inputs.is_empty()).then(|| plan(v, inputs, cfg.levels));
    }
    let l0 = &v.levels[0];
    let level_bytes = |l: usize| -> u64 { v.levels[l].iter().map(|t| t.bytes()).sum() };
    // A burst of flushes against a heavier level 1 joins in tiers of level 0 (FR-036).
    let down = level_bytes(0) >= level_bytes(1) || l0.len() >= cfg.l0_down_files();
    let tier = similar_newest(l0);
    if l0.len() >= cfg.l0_trigger && !down && tier >= cfg.l0_trigger {
        let inputs = l0[..tier].iter().map(|t| (0, t.clone())).collect();
        return Some(plan(v, inputs, 0));
    }
    if l0.len() >= cfg.l0_trigger && down {
        let mut inputs: Vec<(u8, Arc<Table>)> = l0.iter().map(|t| (0, t.clone())).collect();
        let (lo, hi) = span(&inputs);
        inputs.extend(v.overlapping(1, &lo, &hi).into_iter().map(|t| (1, t)));
        return Some(plan(v, inputs, 1));
    }
    let budgets = level_budgets(v, cfg);
    let below = v.levels.iter().zip(pointers.iter_mut()).enumerate().take(cfg.levels).skip(1);
    for (n, (files, pointer)) in below {
        let size: u64 = files.iter().map(|t| t.bytes()).sum();
        if size <= budgets[n] {
            continue;
        }
        let chosen = files.iter().find(|t| t.props.lo > *pointer).unwrap_or(&files[0]).clone();
        *pointer = chosen.props.hi.clone();
        let mut inputs = vec![(n as u8, chosen.clone())];
        let next = v.overlapping(n + 1, &chosen.props.lo, &chosen.props.hi);
        inputs.extend(next.into_iter().map(|t| ((n + 1) as u8, t)));
        return Some(plan(v, inputs, n + 1));
    }
    None
}

/// The collection of a value file whose live bytes fell under half of its values (FR-034): one
/// file of a level below 0 that points to it is written again in its level, with the values it
/// keeps there in a value file of its own. Each such compaction takes another of those files,
/// until none points to it and it leaves the disk. Files of level 0 wait for their compaction to
/// level 1, which keeps the precedence of level 0 by number.
pub(crate) fn collect_values(v: &Version) -> Option<Plan> {
    v.sparse_values().iter().copied().find_map(|number| {
        let points = |t: &Arc<Table>| {
            std::iter::once(t)
                .chain(t.history.as_ref())
                .any(|f| f.values.iter().any(|x| x.number == number))
        };
        let (level, t) = v
            .levels
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(l, files)| files.iter().find(|t| points(t)).map(|t| (l, t.clone())))?;
        Some(Plan { collect: vec![number], ..plan(v, vec![(level as u8, t)], level) })
    })
}

/// The compaction an ingestion into `intervals` needs before it starts (FR-024), if any: when
/// every level below level 0 has a file that spans one of the intervals, the ingested files would
/// all go to level 0, and the compaction that takes them out of it rewrites every one. Instead the
/// files of the last level that span the intervals are rewritten in that level, cut at the edges
/// of the intervals, and the ingestion finds the last level free.
pub(crate) fn room_for_ingest(v: &Version, intervals: &[(Vec<u8>, Vec<u8>)]) -> Option<Plan> {
    let spanning = |level: usize| -> Vec<Arc<Table>> {
        let files = v.levels[level].iter();
        files
            .filter(|t| {
                intervals.iter().any(|(start, end)| {
                    t.props.lo.as_slice() < end.as_slice()
                        && start.as_slice() <= t.props.hi.as_slice()
                })
            })
            .cloned()
            .collect()
    };
    let last = v.levels.len() - 1;
    if (1..=last).any(|level| spanning(level).is_empty()) {
        return None;
    }
    let inputs = spanning(last).into_iter().map(|t| (last as u8, t)).collect();
    let mut cuts: Vec<Vec<u8>> =
        intervals.iter().flat_map(|(start, end)| [start.clone(), end.clone()]).collect();
    cuts.sort();
    cuts.dedup();
    Some(Plan { cuts, ..plan(v, inputs, last) })
}

/// Whether the keys of `t` reach into `[start, end)`.
fn reaches(t: &Table, (start, end): &(Vec<u8>, Vec<u8>)) -> bool {
    t.props.lo.as_slice() < end.as_slice() && start.as_slice() <= t.props.hi.as_slice()
}

/// The next compaction a clearing for an ingestion (005 FR-012) runs in `level`, below level 0,
/// with the last key it takes: the first run of neighbouring files of the level, past `after`,
/// whose keys each reach into one of its `intervals`, which the drop of the files whose keys all
/// fall inside left (FR-032), written again in the same level without the keys of the intervals.
/// The files of a level are in key order and what a run's compaction writes stays within the
/// run's keys, so it overlaps no other file of the level, and the next step starts past it: each
/// file of the level is written once. One compaction per interval wrote a file again for every
/// interval its span still reached once its keys were gone, and clearings asked together over
/// many ranges rewrote the same files once per range (lane STOR4: up to 2,000 disk operations a
/// clearing). `None`: no file of the level past `after` reaches into them.
pub(crate) fn clearing_in_level(
    v: &Version,
    level: usize,
    intervals: &[(Vec<u8>, Vec<u8>)],
    after: Option<&[u8]>,
) -> Option<(Plan, Vec<u8>)> {
    let files = &v.levels[level];
    let past = |t: &Arc<Table>| after.is_none_or(|a| t.props.lo.as_slice() > a);
    let reaching = |t: &Arc<Table>| intervals.iter().any(|i| reaches(t, i));
    let first = files.iter().position(|t| past(t) && reaching(t))?;
    let run: Vec<(u8, Arc<Table>)> = files[first..]
        .iter()
        .take_while(|t| reaching(t))
        .map(|t| (level as u8, t.clone()))
        .collect();
    let last = run.last().map(|(_, t)| t.props.hi.clone()).unwrap_or_default();
    Some((Plan { clears: intervals.to_vec(), ..plan(v, run, level) }, last))
}

/// The compaction a clearing runs in level 0, after the deeper levels: the files of level 0 from
/// the newest to the oldest one whose keys reach into one of `intervals`, joined in one file of
/// level 0 without the keys of the intervals, as a tier (FR-036): it goes where those files were,
/// below every newer flush. `None`: no file of level 0 reaches into them.
pub(crate) fn clearing_of_level_zero(
    v: &Version,
    intervals: &[(Vec<u8>, Vec<u8>)],
) -> Option<Plan> {
    let l0 = &v.levels[0];
    let oldest = l0.iter().rposition(|t| intervals.iter().any(|i| reaches(t, i)))?;
    let inputs = l0[..=oldest].iter().map(|t| (0, t.clone())).collect();
    Some(Plan { clears: intervals.to_vec(), ..plan(v, inputs, 0) })
}

/// An export: every version of `[start, end)` up to `ts`, into files of `dir` (FR-009).
#[derive(Clone, Debug)]
pub(crate) struct ExportSpec {
    pub(crate) id: u64,
    pub(crate) start: Vec<u8>,
    pub(crate) end: Vec<u8>,
    pub(crate) ts: Hlc,
    pub(crate) dir: PathBuf,
    /// The export goes to another core of the node, on the same file system: the files it can
    /// hand over whole go as hard links (FR-033).
    pub(crate) link: bool,
    /// The range whose flushed index the export reports when it takes its files
    /// ([`Completions::exported_flushed`](crate::Completions::exported_flushed)), if any.
    pub(crate) range: Option<teseladb_types::GroupId>,
    /// From which mark a value written past `ts` counts, for an export that takes those too ([`crate::Lsm::export_late`]).
    pub(crate) late: Option<CountsFrom>,
}

/// The mark that a value counts from, which may be below the one it was written at; `None` when it is that one.
pub type CountsFrom = fn(&[u8]) -> Option<Hlc>;

impl ExportSpec {
    /// Whether version `c` of `value`, written past the mark of the export, travels: it counts from that mark or before.
    fn takes_late(&self, c: &Candidate, value: &Val) -> bool {
        let (Some(from), Val::Inline(value), Kind::Put) = (self.late, value, c.kind) else {
            return false;
        };
        from(value).is_some_and(|mark| mark <= self.ts)
    }
}

/// A file an export links whole, with its precedence group (FR-033).
pub(crate) type Linked = (u32, Arc<Table>);

/// The files of an export that go whole, as hard links (FR-033), with their precedence groups,
/// and the inputs it rewrites. `inputs` are in order of precedence.
///
/// A file goes whole when its keys all fall inside the interval, its versions and those of its
/// history file are all at or below the export's mark, neither has range tombstones nor names a
/// dictionary, and no input rewritten from a deeper group touches its keys: the rewritten files
/// go above every linked group where they are ingested, and an older copy of a version must
/// never end above a newer one. Each file of level 0 is a group, and each deeper level is one.
pub(crate) fn split_links(
    inputs: Vec<(u8, Arc<Table>)>,
    spec: &ExportSpec,
) -> (Vec<Linked>, Vec<(u8, Arc<Table>)>) {
    if !spec.link {
        return (Vec::new(), inputs);
    }
    let mut groups = Vec::with_capacity(inputs.len());
    let mut group = 0u32;
    for (i, (level, _)) in inputs.iter().enumerate() {
        if *level == 0 || i == 0 || inputs[i - 1].0 != *level {
            group += 1;
        }
        groups.push(group);
    }
    let whole = |t: &Table| {
        std::iter::once(t).chain(t.history.as_deref()).all(|f| {
            f.props.max_ts <= spec.ts && f.props.tombstones.is_empty() && f.props.dictionary == 0
        }) && spec.start <= t.props.lo
            && t.props.hi < spec.end
    };
    let mut linked = vec![false; inputs.len()];
    // From the deepest group up: whether a file goes whole depends on the deeper ones only.
    for i in (0..inputs.len()).rev() {
        let t = &inputs[i].1;
        let under = (i + 1..inputs.len()).any(|j| {
            !linked[j]
                && groups[j] > groups[i]
                && inputs[j].1.props.lo <= t.props.hi
                && t.props.lo <= inputs[j].1.props.hi
        });
        linked[i] = whole(t) && !under;
    }
    let mut links = Vec::new();
    let mut rewritten = Vec::new();
    for ((input, g), l) in inputs.into_iter().zip(groups).zip(linked) {
        match l {
            true => links.push((g, input.1)),
            false => rewritten.push(input),
        }
    }
    (links, rewritten)
}

/// The GC description of a version of `kind` at `ts` with `value`: a reference is never a
/// value that only serves the history, which stays with its key (FR-034).
/// `apart`: the version was read from a history file.
fn candidate(key: &[u8], ts: Hlc, kind: Kind, value: &Val, apart: bool) -> Candidate {
    let c = match value {
        Val::Inline(v) => Candidate::new(key, ts, kind, v),
        Val::Ref(..) => Candidate::new(key, ts, kind, &[]),
    };
    // A value that only serves the history and was kept in a file may stand there over an
    // intent of its mark in an older source (FR-047).
    Candidate { over: c.history && !apart, ..c }
}

/// One input read in order.
#[derive(Debug)]
struct Lane {
    table: Arc<Table>,
    /// Whether the table is the history file of an input.
    history: bool,
    next_block: usize,
    blocks: VecDeque<Block>,
    cur: Option<BlockCursor>,
}

impl Lane {
    /// Whether the lane has no entry and blocks left to read ([`Lane::fill`] moves every read
    /// block into the cursor before the lane runs dry).
    fn needs_read(&self) -> bool {
        self.cur.is_none() && self.next_block < self.table.blocks()
    }

    /// A read of whole blocks from the next one, up to `chunk` bytes (at least one block).
    fn read_op(&self, chunk: usize) -> (IoOp, usize) {
        let t = &self.table;
        let first = t.pages(self.next_block).0;
        let mut upto = self.next_block + 1;
        while upto < t.blocks() {
            let (offset, len) = t.pages(upto);
            if offset + len - first > chunk as u64 {
                break;
            }
            upto += 1;
        }
        let (offset, len) = t.pages(upto - 1);
        let len = offset + len - first;
        (
            IoOp::ReadAt {
                file: file_id(t.number),
                offset: first,
                len: len as u32,
                token: JOB_TOKEN,
            },
            upto,
        )
    }

    fn on_read(&mut self, data: &Bytes, upto: usize) -> Result<(), LsmError> {
        let base = self.table.pages(self.next_block).0;
        for b in self.next_block..upto {
            let at = (self.table.pages(b).0 - base) as usize;
            let block =
                data.get(at..).map(|_| data.slice(at..)).ok_or_else(|| corrupt(&self.table, b))?;
            self.blocks
                .push_back(self.table.block(b, &block).map_err(|_| corrupt(&self.table, b))?);
        }
        self.next_block = upto;
        self.fill()
    }

    fn fill(&mut self) -> Result<(), LsmError> {
        while self.cur.as_ref().is_none_or(|c| !c.valid()) {
            let Some(block) = self.blocks.pop_front() else {
                self.cur = None;
                return Ok(());
            };
            let n = self.next_block - self.blocks.len() - 1;
            self.cur = Some(BlockCursor::first(block).map_err(|_| corrupt(&self.table, n))?);
        }
        Ok(())
    }

    /// Moves past the entry the merge just took.
    fn advance(&mut self) -> Result<(), LsmError> {
        let n = self.next_block - self.blocks.len() - 1;
        let c = self.cur.as_mut().expect("the merge takes entries from lanes that have one");
        c.advance().map_err(|_| corrupt(&self.table, n))?;
        self.fill()
    }
}

/// The file being written.
#[derive(Debug)]
struct Output {
    number: u64,
    writer: TableWriter,
    /// Its history file, from its first version on (FR-031).
    history: Option<(u64, TableWriter)>,
    /// Its value file, from the first value that goes apart on (FR-034).
    values: ValueSink,
    /// The value files of its inputs its references point to, by number.
    known: BTreeMap<u64, Arc<Table>>,
    lo: Option<Vec<u8>>,
}

impl Output {
    /// Bytes of the file and of its history file so far.
    fn size(&self) -> u64 {
        self.writer.size() + self.history.as_ref().map_or(0, |(_, h)| h.size())
    }
}

/// A file whose versions are all written, its end prepared in steps (FR-030): the filter of a
/// file of a million keys took its core 65 ms at once.
#[derive(Debug)]
struct Closing {
    out: Output,
    /// The range tombstones it ends with.
    pieces: Vec<RangeTombstone>,
}

/// The versions of a key that ended, on their way to the output (FR-030): which of them stay is
/// decided when the key ends, and they are written a step at a time.
#[derive(Debug)]
struct KeyClose {
    key: Vec<u8>,
    /// Its versions, newest first, each with whether it stays.
    versions: std::iter::Zip<std::vec::IntoIter<(Candidate, Val)>, std::vec::IntoIter<bool>>,
    /// Its newest version kept is a deletion with nothing below the output: it goes to the
    /// history file with the versions under it (FR-031).
    whole: bool,
    /// None of its versions is written yet.
    first: bool,
    /// Whether nothing below the output holds the key, once a version asks.
    below: Option<bool>,
    /// The version written just before, when it is a `Put` with its value in line: the base of
    /// the next one's delta in the history file (FR-035).
    newer: Option<(Vec<u8>, Bytes)>,
}

/// A version's value as the merge holds it (FR-034).
#[derive(Clone, Debug)]
enum Val {
    /// The value itself.
    Inline(Bytes),
    /// A reference into a value file of an input.
    Ref(Arc<Table>, ValueRef),
}

/// Where the entry an export takes is from its interval and timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outside {
    /// In the interval, at or below the timestamp: it travels.
    In,
    /// Before the interval's start.
    Before,
    /// At or past the interval's end: nothing after it in its file travels.
    Past,
    /// In the interval, past the timestamp.
    Later,
}

/// What the read in flight is for.
#[derive(Debug)]
enum Reading {
    /// Blocks of lane `.0`, up to block `.1`.
    Lane(usize, usize),
    /// The value of version `.0` of the key in hand, in block `.2` of value file `.1`.
    Value(usize, Arc<Table>, usize, Vec<u8>, ValueRef),
    /// The same, read only to see whether a released window covers it (025 FR-065): it stays a
    /// reference unless it goes.
    Released(usize, Arc<Table>, usize, Vec<u8>, ValueRef),
}

#[derive(Debug, PartialEq, Eq)]
enum Stage {
    Merge,
    /// Every version is written: the files' ends are prepared, then the directory is synced.
    Close,
    Edit,
    Done,
}

/// A compaction in progress.
#[derive(Debug)]
pub(crate) struct CompactJob {
    plan: Plan,
    lanes: Vec<Lane>,
    gc: GcTable,
    /// The job goes into the last level and was handed released windows (025 FR-065): decided
    /// once, so a key of a compaction without any window pays one branch (MQLR row 15).
    drops_released: bool,
    hiding: Vec<RangeTombstone>,
    surviving: Vec<RangeTombstone>,
    key: Option<Vec<u8>>,
    versions: Vec<(Candidate, Val)>,
    /// The key that ended, while its versions are written: no entry is taken until it is done.
    closing_key: Option<KeyClose>,
    /// Which of an output and its history file each version goes to.
    split: Split,
    out: Option<Output>,
    /// The files whose ends are being prepared, oldest first.
    closing: VecDeque<Closing>,
    /// The last blocks of the outputs that ended, kept for the block cache (FR-048).
    last_written: Vec<Written>,
    finished: Vec<Table>,
    started: bool,
    queued: VecDeque<IoOp>,
    reading: Option<Reading>,
    stage: Stage,
    edit: Option<Edit>,
    export: Option<ExportSpec>,
    /// The files an export hands over whole, with their groups (FR-033).
    links: Vec<(u32, Arc<Table>)>,
    /// The LSM's directory, where linked files are.
    home: PathBuf,
    dir: PathBuf,
    chunk: usize,
    block_bytes: usize,
    codec: crate::config::Codec,
    /// Whether its outputs pack documents (003 FR-024).
    pack: bool,
    /// The column pieces of 025 FR-058 its outputs write.
    pieces: teseladb_keys::columns::Pieces,
    /// Who knows the columns of the rows of SQL (032 FR-013).
    row_kinds: Option<KnownRows>,
    /// Whether its outputs keep the blocks they write for the block cache
    /// ([`LsmConfig::keep_written`]).
    keeps: bool,
    /// What it learns of the collections it writes, with [`Codec::ZstdDict`](crate::Codec).
    training: Option<Training>,
    /// Where the core's newest separated values are, which the values this job writes move
    /// (FR-052).
    track: Option<crate::value_track::SharedTrack>,
    /// The bytes written per collection since its dictionary, after its edit.
    dict_written: Option<crate::dict::Written>,
    /// The key ring of encrypted outputs (013 FR-015).
    encryption: Option<crate::config::Encryption>,
    /// Values longer than this go to value files (FR-034).
    separation: usize,
    target: u64,
    /// The cuts of the plan already passed by the keys written.
    passed_cuts: usize,
    /// It makes room for an ingestion: it spends the ingestions' budget (FR-024).
    for_ingest: bool,
    /// A reference that points nowhere it says, found while taking a version.
    broken: Option<LsmError>,
    /// The logical key the inputs are at and the values of its `Put`s passed so far, by
    /// timestamp, with the number of the input each came from: the bases of the history's
    /// deltas that name one (FR-035).
    bases: (Vec<u8>, Vec<(Hlc, Bytes, u64)>),
}

impl CompactJob {
    pub(crate) fn new(cfg: &LsmConfig, plan: Plan, gc: GcTable) -> CompactJob {
        let hiding: Vec<RangeTombstone> =
            plan.inputs.iter().flat_map(|(_, t)| t.props.tombstones.iter().cloned()).collect();
        let surviving: Vec<RangeTombstone> = hiding
            .iter()
            .filter(|t| !gc::drop_tombstone(t, &gc, plan.bottommost))
            .cloned()
            .collect();
        // A clearing leaves no piece of a tombstone over its intervals: the ingestion that follows
        // refuses an interval a tombstone covers.
        let surviving = match plan.clears.is_empty() {
            true => surviving,
            false => range_tombstone::outside(&surviving, &plan.clears),
        };
        // Each input with its history file after it (FR-031), in order of precedence.
        let plan_reserved = plan.reserved.is_some();
        let lanes = plan
            .inputs
            .iter()
            .flat_map(|(_, t)| {
                std::iter::once((t, false)).chain(t.history.as_ref().map(|h| (h, true)))
            })
            .map(|(t, history)| Lane {
                table: t.clone(),
                history,
                next_block: 0,
                blocks: VecDeque::new(),
                cur: None,
            })
            .collect();
        let drops_released = plan.bottommost && !gc.released().is_empty();
        CompactJob {
            plan,
            lanes,
            gc,
            drops_released,
            hiding,
            surviving,
            key: None,
            versions: Vec::new(),
            closing_key: None,
            split: Split::default(),
            out: None,
            closing: VecDeque::new(),
            last_written: Vec::new(),
            finished: Vec::new(),
            started: false,
            queued: VecDeque::new(),
            reading: None,
            stage: Stage::Merge,
            edit: None,
            export: None,
            links: Vec::new(),
            home: cfg.dir.clone(),
            dir: cfg.dir.clone(),
            chunk: cfg.io_chunk_bytes,
            block_bytes: cfg.block_bytes,
            codec: cfg.codec,
            pack: cfg.pack_documents,
            pieces: cfg.column_pieces,
            row_kinds: cfg.row_kinds.clone(),
            keeps: cfg.keep_written,
            training: None,
            track: None,
            dict_written: None,
            encryption: cfg.encryption.clone(),
            separation: cfg.value_separation_bytes,
            // A tier of level 0 is one file, whose number was taken when it started.
            target: match plan_reserved {
                true => u64::MAX,
                false => cfg.target_file_bytes,
            },
            passed_cuts: 0,
            for_ingest: false,
            broken: None,
            bases: (Vec::new(), Vec::new()),
        }
    }

    /// The compaction marked as the one an ingestion needs.
    pub(crate) fn for_ingest(self) -> CompactJob {
        CompactJob { for_ingest: true, ..self }
    }

    /// Whether it makes room for an ingestion.
    pub(crate) fn is_for_ingest(&self) -> bool {
        self.for_ingest
    }

    /// Whether it rewrites files for a clearing before an ingestion ([`clearing_in_level`]).
    pub(crate) fn is_clearing(&self) -> bool {
        !self.plan.clears.is_empty()
    }

    /// Whether `key`, the next one written, is past a cut that the keys before it were not.
    fn passes_cut(&mut self, key: &[u8]) -> bool {
        let before = self.passed_cuts;
        let cuts = &self.plan.cuts;
        while self.passed_cuts < cuts.len() && cuts[self.passed_cuts].as_slice() <= key {
            self.passed_cuts += 1;
        }
        self.passed_cuts > before
    }

    /// The compaction writing with the collections' dictionaries and training them.
    pub(crate) fn with_training(self, training: Training) -> CompactJob {
        CompactJob { training: Some(training), ..self }
    }

    /// The compaction telling `track` where it leaves the separated values it writes for its
    /// level files: those of a value file it collects, and those it finds with their keys
    /// (FR-052).
    pub(crate) fn tracking(self, track: crate::value_track::SharedTrack) -> CompactJob {
        CompactJob { track: Some(track), ..self }
    }

    /// An export of `spec` from the files `inputs` (in order of precedence), which links the
    /// files of `links` whole (FR-033).
    pub(crate) fn export(
        cfg: &LsmConfig,
        inputs: Vec<(u8, Arc<Table>)>,
        links: Vec<(u32, Arc<Table>)>,
        spec: ExportSpec,
    ) -> CompactJob {
        let first = entry::first_version(&spec.start);
        let tombstones: Vec<RangeTombstone> = inputs
            .iter()
            .flat_map(|(_, t)| t.props.tombstones.iter())
            .filter(|t| t.ts <= spec.ts)
            .cloned()
            .collect();
        let surviving = range_tombstone::pieces(&tombstones, Some(&spec.start), Some(&spec.end));
        let plan = Plan {
            inputs,
            output_level: 0,
            bottommost: false,
            cuts: Vec::new(),
            reserved: None,
            collect: Vec::new(),
            below: None,
            clears: Vec::new(),
        };
        let mut job = CompactJob::new(cfg, plan, GcTable::default());
        for lane in &mut job.lanes {
            lane.next_block = lane.table.find_block(&first).unwrap_or(lane.table.blocks());
        }
        job.hiding = Vec::new();
        job.surviving = surviving;
        job.dir = spec.dir.clone();
        job.export = Some(spec);
        job.links = links;
        job
    }

    /// Whether it is an export, which the compaction budget does not hold back.
    pub(crate) fn is_export(&self) -> bool {
        self.export.is_some()
    }

    /// Bytes the next queued operation moves (for the I/O budget).
    pub(crate) fn takes_budget(op: &IoOp) -> u64 {
        match op {
            IoOp::ReadAt { len, .. } => u64::from(*len),
            IoOp::WriteAt { data, .. } => data.len() as u64,
            _ => 0,
        }
    }

    /// Takes the data of the job's read.
    pub(crate) fn on_read(&mut self, data: Result<Bytes, IoErrno>) -> Result<(), LsmError> {
        let reading = self.reading.take().expect("a read was issued");
        let data = data.map_err(LsmError::Stopped)?;
        match reading {
            Reading::Lane(lane, upto) => self.lanes[lane].on_read(&data, upto),
            Reading::Value(at, file, block, ikey, r) => {
                let value = file
                    .block(block, &data)
                    .and_then(|b| crate::sst::value::value_in(b, &ikey, &r))
                    .map_err(|_| corrupt(&file, block))?;
                self.versions[at].1 = Val::Inline(value);
                Ok(())
            }
            Reading::Released(at, file, block, ikey, r) => {
                let value = file
                    .block(block, &data)
                    .and_then(|b| crate::sst::value::value_in(b, &ikey, &r))
                    .map_err(|_| corrupt(&file, block))?;
                // In line only when it goes: one that stays keeps its place in the value file.
                if self.key.as_deref().is_some_and(|k| self.gc.drops(k, &value)) {
                    self.versions[at].1 = Val::Inline(value);
                }
                Ok(())
            }
        }
    }

    /// `w` keeping the data blocks it writes for the block cache (FR-048), unless the job is an
    /// export, whose files this LSM does not read.
    fn kept(&self, w: TableWriter) -> TableWriter {
        crate::jobs::keeping(w, self.keeps && self.export.is_none())
    }

    /// The data blocks its outputs and their value files wrote since the last call, for the
    /// block cache (FR-048): the first read of each then asks the disk for nothing. None for an
    /// export.
    pub(crate) fn take_written(&mut self) -> Vec<Written> {
        let mut out = std::mem::take(&mut self.last_written);
        let outputs = self.out.iter_mut().chain(self.closing.iter_mut().map(|c| &mut c.out));
        for o in outputs {
            let number = o.number;
            out.extend(o.writer.take_written().into_iter().map(|(b, p)| (number, b, p)));
            out.extend(o.values.take_written());
        }
        out
    }

    /// A writer for the value file of an output: no dictionary, a new data key when the files
    /// are encrypted.
    fn values_writer(&self) -> TableWriter {
        let ring = self.encryption.as_ref().map(|e| &*e.0);
        TableWriter::new(self.block_bytes, self.codec).sealed(ring)
    }

    /// A writer for a new output, with a new data key when the files are encrypted.
    fn writer(&self) -> TableWriter {
        let ring = self.encryption.as_ref().map(|e| &*e.0);
        let w = TableWriter::new(self.block_bytes, self.codec);
        let w = crate::jobs::packing(
            crate::jobs::with_pieces(w, self.pieces, self.row_kinds.as_ref()),
            self.pack,
        );
        let w = match &self.training {
            Some(t) => w.with_dicts(t.current.clone()),
            None => w,
        };
        w.sealed(ring)
    }

    fn start_output(&mut self, first: &[u8], next_file: &mut u64) {
        let number = self.plan.reserved.take().unwrap_or_else(|| {
            *next_file += 1;
            *next_file - 1
        });
        let lo = self.started.then(|| first.to_vec());
        self.started = true;
        self.queued.push_back(IoOp::Create {
            file: file_id(number),
            path: self.dir.join(file_name(number)),
            prealloc: 0,
        });
        let values = ValueSink::new(self.separation);
        let (writer, known) = (self.kept(self.writer()), BTreeMap::new());
        self.out = Some(Output { number, writer, history: None, values, known, lo });
    }

    /// Ends the output in hand at `hi`: its value file now, the rest in steps
    /// ([`CompactJob::close_step`]).
    fn finish_output(&mut self, hi: Option<&[u8]>) {
        let Some(mut o) = self.out.take() else { return };
        if let Some(v) = o.values.finish(&mut self.queued) {
            o.known.insert(v.number, v);
        }
        let pieces = range_tombstone::pieces(&self.surviving, o.lo.as_deref(), hi);
        self.closing.push_back(Closing { out: o, pieces });
    }

    /// One step of the end of the oldest file whose versions are all written (FR-030). Whether
    /// it ended, with its last writes and syncs queued.
    fn close_step(&mut self) -> bool {
        let Some(Closing { out: o, .. }) = self.closing.front_mut() else { return false };
        if !o.writer.prepare(END_STEP) {
            return false;
        }
        if let Some((_, h)) = &mut o.history
            && !h.prepare(END_STEP)
        {
            return false;
        }
        let Closing { out: mut o, pieces } = self.closing.pop_front().expect("checked above");
        // Its last blocks, before its writer goes with the end of the file (FR-048).
        let number = o.number;
        self.last_written.extend(o.writer.last_written().into_iter().map(|(b, p)| (number, b, p)));
        self.last_written.extend(o.values.take_written());
        let find = |n| o.known.get(&n).expect("a value file the output refers to").clone();
        let numbers = o.writer.value_numbers();
        let (chunks, mut table) =
            o.writer.finish(o.number, pieces).expect("an output has versions or tombstones");
        attach_values(&mut table, &numbers, find);
        write_end(o.number, chunks, &mut self.queued);
        if let Some((number, h)) = o.history {
            let numbers = h.value_numbers();
            let (chunks, mut history) =
                h.finish(number, Vec::new()).expect("a history file has versions");
            attach_values(&mut history, &numbers, find);
            write_end(number, chunks, &mut self.queued);
            table.history = Some(Arc::new(history));
        }
        self.finished.push(table);
        true
    }

    /// Starts the history file of the output in hand (FR-031).
    fn start_history(&mut self, next_file: &mut u64) {
        let number = *next_file;
        *next_file += 1;
        self.queued.push_back(IoOp::Create {
            file: file_id(number),
            path: self.dir.join(file_name(number)),
            prealloc: 0,
        });
        let writer = self.writer().for_history();
        self.out.as_mut().expect("an output in hand").history = Some((number, writer));
    }

    /// Drops the newest version kept at or below the threshold of `key` when it is a document a
    /// released window covers (025 FR-065): the versions under it already go.
    fn drop_released(&self, key: &[u8], keep: &mut [bool]) {
        let Some(threshold) = self.gc.threshold(key) else { return };
        let newest = self
            .versions
            .iter()
            .zip(keep.iter())
            .position(|((c, _), k)| *k && c.ts <= threshold && c.kind == Kind::Put);
        let Some(i) = newest else { return };
        if let (_, Val::Inline(value)) = &self.versions[i]
            && self.gc.drops(key, value)
        {
            keep[i] = false;
        }
    }

    /// Hands out the chunks the output in hand has whole: of its file, of its history file and of
    /// its value file.
    fn hand_out_chunks(&mut self) {
        let Some(o) = &mut self.out else { return };
        self.queued.extend(o.values.full_chunk(self.chunk));
        if o.writer.pending() >= self.chunk {
            let (at, chunk) = o.writer.take().expect("pending bytes");
            self.queued.push_back(write_at(o.number, at, chunk));
        }
        if let Some((number, h)) = &mut o.history
            && h.pending() >= self.chunk
        {
            let (at, chunk) = h.take().expect("pending bytes");
            self.queued.push_back(write_at(*number, at, chunk));
        }
    }

    /// Decides the versions of the key in hand, which ended. They are written a step at a time
    /// ([`CompactJob::close_key_step`]), and nothing else is taken from the inputs meanwhile.
    fn begin_close(&mut self) {
        let Some(key) = self.key.take() else { return };
        let cands: Vec<Candidate> = self.versions.iter().map(|(c, _)| c.clone()).collect();
        let keep = match &self.export {
            // Every version up to the timestamp; a `Retract` goes with the intent it merged with.
            // One that met no intent here stays when files go whole: its intent may be in one of
            // them, below the files written (FR-033).
            Some(spec) => self
                .versions
                .iter()
                .map(|(c, value)| match c.ts > spec.ts {
                    true => spec.takes_late(c, value),
                    false => c.kind != Kind::Retract || (!self.links.is_empty() && !c.shadowed),
                })
                .collect(),
            // A key of a clearing's interval goes with every version (005 FR-012).
            None if self.plan.clears_key(&key) => vec![false; cands.len()],
            // The derived writes of a dropped search index (026 FR-066), where no older version
            // below would show again.
            None if self.gc.dropped(&key) && self.plan.nothing_below(&key) => {
                vec![false; cands.len()]
            }
            None => {
                let mut keep = gc::keep(
                    &key,
                    &cands,
                    self.gc.threshold(&key),
                    &self.hiding,
                    self.plan.bottommost,
                );
                // A released document goes only into the last level, where no older version is
                // left below to show again (025 FR-065).
                if self.drops_released {
                    self.drop_released(&key, &mut keep);
                }
                keep
            }
        };
        let versions = std::mem::take(&mut self.versions);
        // A key whose newest version kept is a deletion, with nothing below the output that
        // holds it: the deletion and the versions under it go to the history file, and the file
        // keeps the key's bounds and mark, so a read below the deletion opens that history file
        // (FR-031; 002 run p46: scans walked 1.24 deletions for each item they gave).
        let whole = self.export.is_none()
            && versions
                .iter()
                .zip(&keep)
                .find(|(_, k)| **k)
                .is_some_and(|((c, _), _)| c.kind == Kind::Delete)
            && self.plan.nothing_below(&key);
        let versions = versions.into_iter().zip(keep);
        self.closing_key =
            Some(KeyClose { key, versions, whole, first: true, below: None, newer: None });
    }

    /// Writes the versions that stay of the key that ended, until the entries of this step, whose
    /// bytes `taken` counts, make a step or none is left (FR-030), and hands out what is whole of
    /// what it wrote. A key with tens of thousands of versions, as a row every transaction
    /// writes has with a day of history, held its core from 32 to 283 ms when they went in one
    /// call.
    fn close_key_step(&mut self, next_file: &mut u64, taken: &mut usize) {
        let Some(mut close) = self.closing_key.take() else { return };
        let (key, whole) = (std::mem::take(&mut close.key), close.whole);
        while *taken < STEP_BYTES {
            let Some(((c, value), stays)) = close.versions.next() else { break };
            // A version that goes costs the look at it.
            *taken += key.len().max(1);
            if !stays {
                continue;
            }
            if close.first {
                close.first = false;
                let cut = self.passes_cut(&key);
                if self.out.as_ref().is_some_and(|o| cut || o.size() >= self.target) {
                    self.finish_output(Some(&key));
                }
                if self.out.is_none() {
                    self.start_output(&key, next_file);
                }
            }
            let ikey = entry::internal_key(&key, c.ts);
            if let Val::Inline(v) = &value {
                *taken += v.len();
            }
            if whole && c.kind == Kind::Delete {
                self.out.as_mut().expect("started above").writer.cover(&ikey);
            }
            // An export writes every version to its files: they are ingested as they are.
            // A value that only serves the history goes to the history file, and the file
            // takes its bounds; one that a file kept, for the intent of its mark an older
            // source may hold, stays until nothing below the output holds its key (FR-047).
            // Neither counts among the versions of its key that the split sees.
            let split = !whole
                && self.export.is_none()
                && match c.history {
                    true => {
                        !c.over || *close.below.get_or_insert_with(|| self.plan.nothing_below(&key))
                    }
                    false => self.split.sets_apart(&ikey, c.kind),
                };
            if split && c.history {
                self.out.as_mut().expect("started above").writer.span(&ikey);
            }
            let apart = whole || split;
            if apart && self.out.as_ref().is_some_and(|o| o.history.is_none()) {
                self.start_history(next_file);
            }
            // An export writes every value with its key: its files go whole to another LSM.
            let goes_apart = match &value {
                Val::Inline(v) => self.export.is_none() && self.out_wants(c.kind, v),
                Val::Ref(..) => false,
            };
            if goes_apart && self.out.as_ref().is_some_and(|o| !o.values.started()) {
                let number = *next_file;
                *next_file += 1;
                let w = self.kept(self.values_writer());
                let o = self.out.as_mut().expect("started above");
                o.values.start(number, w, &self.dir, &mut self.queued);
            }
            let o = self.out.as_mut().expect("started above");
            let stored = match &value {
                Val::Ref(file, r) => {
                    o.known.insert(file.number, file.clone());
                    Some((file.number, *r))
                }
                Val::Inline(v) if goes_apart => Some(o.values.put(&ikey, v)),
                Val::Inline(_) => None,
            };
            // A value this job wrote in a value file of its own (FR-052): set apart for the
            // history it is not left for the block cache, and in the level file it is where
            // the track finds the value of its version from here on.
            if let (true, Some((file, _)), Some(track)) = (goes_apart, &stored, &self.track) {
                if apart {
                    o.values.forget_last();
                } else {
                    let at = crate::value_track::Place {
                        file: *file,
                        block: o.values.last_block(),
                        ts: c.ts,
                    };
                    track.lock().place(&key, at);
                }
            }
            let w = match &mut o.history {
                Some((_, h)) if apart => h,
                _ => &mut o.writer,
            };
            match (&stored, &value, &close.newer) {
                (Some((file, r)), _, _) => w.add_ref(&ikey, c.kind, *file, r),
                (None, Val::Inline(v), Some((nkey, nvalue))) if apart => {
                    w.add_old(&ikey, c.kind, v, (nkey, nvalue));
                }
                (None, Val::Inline(v), _) => w.add(&ikey, c.kind, v),
                (None, Val::Ref(..), _) => unreachable!("a reference is stored as one"),
            }
            close.newer = match (&stored, &value) {
                (None, Val::Inline(v)) if c.kind == Kind::Put => Some((ikey.clone(), v.clone())),
                _ => None,
            };
            if let (Some(t), Val::Inline(v), None) = (&mut self.training, &value, &stored) {
                t.note(&key, v);
            }
        }
        self.hand_out_chunks();
        if close.versions.len() > 0 {
            close.key = key;
            self.closing_key = Some(close);
        }
    }

    /// Whether the output in hand sends a version of `kind` with `value` to its value file.
    fn out_wants(&self, kind: Kind, value: &[u8]) -> bool {
        crate::sst::value::separates(self.separation, kind, value)
    }

    /// Gives the entry lane `i` is at its base when its value is a delta against a version
    /// elsewhere, one of its key the inputs passed already, and keeps its value when it may be
    /// the base of one after it (FR-035).
    fn give_base(&mut self, i: usize) -> Result<(), LsmError> {
        let number = self.lanes[i].table.number;
        // The data file whose history file the lane reads, if it does.
        let owner = self
            .lanes
            .iter()
            .find(|l| l.table.history.as_ref().is_some_and(|h| h.number == number))
            .map(|l| l.table.number);
        let lane = &mut self.lanes[i];
        let c = lane.cur.as_mut().expect("has an entry");
        let (logical, ts) = entry::split(c.key());
        if self.bases.0 != logical {
            self.bases.0 = logical.to_vec();
            self.bases.1.clear();
        }
        // Versions of a key come newest first, so the base of a delta came before it. It is the
        // version of its own history file or of that file's data file: another input may hold
        // the same internal key with another value, an intent resolved at its own timestamp,
        // which shadows the one the delta was written against.
        if let Some(base) = c.base() {
            let at = entry::split(&base).1;
            let found = self
                .bases
                .1
                .iter()
                .rev()
                .find(|(t, _, from)| *t == at && (*from == number || Some(*from) == owner));
            let value = found.ok_or_else(|| corrupt(&lane.table, 0))?.1.clone();
            c.resolve(&value).map_err(|_| corrupt(&lane.table, 0))?;
        }
        if c.pending().is_some() {
            return Err(corrupt(&lane.table, 0));
        }
        if c.kind() == Kind::Put && !c.is_ref() {
            self.bases.1.push((ts, c.value(), number));
        }
        Ok(())
    }

    /// Queues the read of the value of the version just taken, internal key `ikey`, when it is
    /// a reference that this job does not move: an export writes values with their keys, and a
    /// collection writes the values of the files it collects again (FR-034).
    fn fetch_if_rewritten(&mut self, ikey: Vec<u8>) {
        let at = self.versions.len() - 1;
        let Val::Ref(file, r) = &self.versions[at].1 else { return };
        let rewritten = self.export.is_some() || self.plan.collect.contains(&file.number);
        if !rewritten && !self.may_be_released(at) {
            return;
        }
        let block = match crate::sst::value::block_of(file, &ikey, r) {
            Ok(b) => b,
            Err(_) => {
                self.broken = Some(corrupt(file, 0));
                return;
            }
        };
        let (offset, len) = file.pages(block);
        self.queued.push_back(IoOp::ReadAt {
            file: file_id(file.number),
            offset,
            len: len as u32,
            token: JOB_TOKEN,
        });
        self.reading = Some(match rewritten {
            true => Reading::Value(at, file.clone(), block, ikey, *r),
            false => Reading::Released(at, file.clone(), block, ikey, *r),
        });
    }

    /// Whether version `at` of the key in hand is the one `drop_released` decides on and
    /// its value must be read to decide: a compaction into the last level, a key of a released
    /// span, and the newest `Put` at or below the key's threshold (025 FR-065). Only such
    /// documents cost a read; the MQL path, with no window handed, one `is_empty` check.
    fn may_be_released(&self, at: usize) -> bool {
        if !self.drops_released || self.export.is_some() {
            return false;
        }
        let Some(key) = self.key.as_deref() else { return false };
        let Some(threshold) = self.gc.threshold(key) else { return false };
        let (c, _) = &self.versions[at];
        c.kind == Kind::Put
            && c.ts <= threshold
            && self.versions[..at].iter().all(|(n, _)| n.ts > threshold)
            && self.gc.covers(key)
    }

    fn merge(&mut self, next_file: &mut u64) -> Result<(), LsmError> {
        if let Some(e) = self.broken.take() {
            return Err(e);
        }
        // The bytes of the entries taken in this call: past a step, the job yields (FR-030).
        let mut taken = 0;
        loop {
            if taken >= STEP_BYTES {
                return Ok(());
            }
            // The key that ended goes first, a step at a time, and what it wrote is handed out
            // before another entry is taken.
            if self.closing_key.is_some() {
                self.close_key_step(next_file, &mut taken);
                if !self.queued.is_empty() {
                    return Ok(());
                }
                continue;
            }
            if let Some(i) = self.lanes.iter().position(Lane::needs_read) {
                let (op, upto) = self.lanes[i].read_op(self.chunk);
                self.reading = Some(Reading::Lane(i, upto));
                self.queued.push_back(op);
                return Ok(());
            }
            let mut best: Option<usize> = None;
            for (i, l) in self.lanes.iter().enumerate() {
                if let Some(c) = &l.cur
                    && best.is_none_or(|b| {
                        let other = self.lanes[b].cur.as_ref().expect("has an entry");
                        entry::compare(c.key(), other.key()).is_lt()
                    })
                {
                    best = Some(i);
                }
            }
            let Some(i) = best else {
                // The last key ends with the inputs.
                if self.key.is_some() {
                    self.begin_close();
                    continue;
                }
                if self.out.is_none() && !self.surviving.is_empty() {
                    let n = *next_file;
                    *next_file += 1;
                    self.queued.push_back(IoOp::Create {
                        file: file_id(n),
                        path: self.dir.join(file_name(n)),
                        prealloc: 0,
                    });
                    let (writer, values) = (self.writer(), ValueSink::new(self.separation));
                    let known = BTreeMap::new();
                    self.out =
                        Some(Output { number: n, writer, history: None, values, known, lo: None });
                }
                self.finish_output(None);
                self.stage = Stage::Close;
                return Ok(());
            };
            // An export passes over what is outside its interval before giving bases: a version
            // there may be a delta against one it never reads, the lane of its data file closed
            // at the end or opened after the start (FR-035). A version past its timestamp is
            // passed over too, after it, since it is the base of older ones that travel.
            let outside = self.export.as_ref().map(|spec| {
                let c = self.lanes[i].cur.as_ref().expect("has an entry");
                let (logical, ts) = entry::split(c.key());
                match (logical >= spec.end.as_slice(), logical < spec.start.as_slice()) {
                    (true, _) => Outside::Past,
                    (_, true) => Outside::Before,
                    _ if ts > spec.ts && spec.late.is_none() => Outside::Later,
                    _ => Outside::In,
                }
            });
            if outside == Some(Outside::Past) {
                let lane = &mut self.lanes[i];
                (lane.cur, lane.next_block) = (None, lane.table.blocks());
                lane.blocks.clear();
                continue;
            }
            // An entry that is taken and is of another key ends the key in hand, whose versions
            // are written before anything of the entry is.
            if matches!(outside, None | Some(Outside::In)) && self.key.is_some() {
                let c = self.lanes[i].cur.as_ref().expect("has an entry");
                if self.key.as_deref() != Some(entry::split(c.key()).0) {
                    self.begin_close();
                    continue;
                }
            }
            if outside != Some(Outside::Before) {
                self.give_base(i)?;
            }
            if matches!(outside, Some(Outside::Before | Outside::Later)) {
                let c = self.lanes[i].cur.as_ref().expect("has an entry");
                taken += c.key().len() + c.value_slice().len();
                self.lanes[i].advance()?;
                continue;
            }
            let c = self.lanes[i].cur.as_ref().expect("has an entry");
            let (logical, ts) = entry::split(c.key());
            let (kind, raw) = (c.kind(), c.value());
            taken += c.key().len() + raw.len();
            let value = match c.is_ref() {
                false => Val::Inline(raw),
                true => {
                    let t = &self.lanes[i].table;
                    let r = ValueRef::decode(&raw).map_err(|_| corrupt(t, 0))?;
                    Val::Ref(t.value_file(r.slot).map_err(|_| corrupt(t, 0))?.clone(), r)
                }
            };
            let ikey = c.key().to_vec();
            // The key before it, if there was one, ended above.
            if self.key.is_none() {
                self.key = Some(logical.to_vec());
            }
            match self.versions.last_mut() {
                // Faulty variant (004 T032): the intent survives the `Retract` that resolved it.
                #[cfg(teseladb_bug = "resolved_intent_reappears")]
                Some((last, v)) if last.ts == ts && last.kind == Kind::Retract => {
                    let apart = self.lanes[i].history;
                    (*last, *v) =
                        (candidate(entry::logical(&ikey), ts, kind, &value, apart), value);
                }
                Some((last, _)) if last.ts == ts => last.shadowed = true,
                _ => {
                    let apart = self.lanes[i].history;
                    let c = candidate(entry::logical(&ikey), ts, kind, &value, apart);
                    self.versions.push((c, value));
                    self.fetch_if_rewritten(ikey);
                }
            }
            self.lanes[i].advance()?;
            if let Some(e) = self.broken.take() {
                return Err(e);
            }
            if !self.queued.is_empty() {
                return Ok(());
            }
        }
    }

    pub(crate) fn next(
        &mut self,
        manifest: &mut ManifestFile,
        next_file: &mut u64,
    ) -> Result<Next, LsmError> {
        // With one operation in flight, the job is not asked again before its read is back.
        loop {
            if let Some(op) = self.queued.pop_front() {
                return Ok(Next::Op(op));
            }
            // The end of a file written goes first, a step a call: the merge waits for it.
            if !self.closing.is_empty() {
                if !self.close_step() {
                    return Ok(Next::More);
                }
                continue;
            }
            match self.stage {
                Stage::Merge => {
                    self.merge(next_file)?;
                    if self.queued.is_empty() && matches!(self.stage, Stage::Merge) {
                        return Ok(Next::More);
                    }
                }
                Stage::Close => {
                    if !self.finished.is_empty() {
                        self.queued.push_back(IoOp::SyncDir { path: self.dir.clone() });
                    }
                    self.stage = Stage::Edit;
                }
                Stage::Edit if self.export.is_some() => {
                    for t in &self.finished {
                        self.queued.push_back(IoOp::Close { file: file_id(t.number) });
                    }
                    // The linked names are durable with the sync of the export's directory.
                    // Each with its history file and their value files, each value file once
                    // (FR-034).
                    let mut linked = std::collections::BTreeSet::new();
                    for (_, t) in &self.links {
                        for f in std::iter::once(t).chain(t.history.as_ref()) {
                            for g in std::iter::once(f).chain(&f.values) {
                                if !linked.insert(g.number) {
                                    continue;
                                }
                                let name = file_name(g.number);
                                let (from, to) = (self.home.join(&name), self.dir.join(&name));
                                self.queued.push_back(IoOp::Link { from, to });
                            }
                        }
                    }
                    if !self.links.is_empty() {
                        self.queued.push_back(IoOp::SyncDir { path: self.dir.clone() });
                    }
                    self.stage = Stage::Done;
                }
                Stage::Done if self.export.is_some() => {
                    let spec = self.export.take().expect("checked");
                    let written = self
                        .finished
                        .iter()
                        .map(|t| FileRef::new(spec.dir.join(file_name(t.number)), t.size));
                    let named = |values: &[Arc<Table>]| -> Vec<(PathBuf, u64)> {
                        values
                            .iter()
                            .map(|v| (spec.dir.join(file_name(v.number)), v.size))
                            .collect()
                    };
                    let linked = self.links.iter().map(|(group, t)| FileRef {
                        values: named(&t.values),
                        history_values: t.history.as_ref().map_or(Vec::new(), |h| named(&h.values)),
                        path: spec.dir.join(file_name(t.number)),
                        size: t.size,
                        history: t
                            .history
                            .as_ref()
                            .map(|h| (spec.dir.join(file_name(h.number)), h.size)),
                        group: *group,
                    });
                    let files = written.chain(linked).collect();
                    return Ok(Next::Done(Box::new(Outcome::Exported { id: spec.id, files })));
                }
                Stage::Edit => {
                    let level = self.plan.output_level as u8;
                    // Each file with its history file (FR-031).
                    let both = |t: &Arc<Table>| std::iter::once(t.clone()).chain(t.history.clone());
                    let mut edit = Edit {
                        adds: self.finished.iter().flat_map(|t| file_metas(level, t)).collect(),
                        removes: self
                            .plan
                            .inputs
                            .iter()
                            .flat_map(|(l, t)| both(t).map(move |f| (*l, f.number)))
                            .collect(),
                        next_file: *next_file,
                        ..Edit::default()
                    };
                    if let Some(t) = &mut self.training {
                        let removed: Vec<u64> = self
                            .plan
                            .inputs
                            .iter()
                            .flat_map(|(_, t)| both(t))
                            .map(|f| f.props.dictionary)
                            .collect();
                        let added: Vec<u64> = self
                            .finished
                            .iter()
                            .flat_map(|t| {
                                let history = t.history.as_ref().map(|h| h.props.dictionary);
                                std::iter::once(t.props.dictionary).chain(history)
                            })
                            .collect();
                        let (trained, dropped, written) = t.finish(&removed, &added);
                        (edit.dictionaries, edit.dropped) = (trained, dropped);
                        self.dict_written = Some(written);
                    }
                    self.queued.extend(manifest.append(&edit));
                    self.stage = Stage::Done;
                    self.edit = Some(edit);
                }
                Stage::Done => {
                    let level = self.plan.output_level as u8;
                    let added = std::mem::take(&mut self.finished)
                        .into_iter()
                        .map(|t| (level, t))
                        .collect();
                    let removed = self.plan.inputs.iter().map(|(_, t)| t.number).collect();
                    let edit = self.edit.take().expect("written in the edit stage");
                    let dict_written = self.dict_written.take();
                    let ingest = self.for_ingest;
                    let o = Outcome::Changed { added, removed, edit, dict_written, ingest };
                    return Ok(Next::Done(Box::new(o)));
                }
            }
        }
    }
}

#[cfg(test)]
mod released_tests {
    use super::*;
    use crate::gc::ReleasedDrop;

    fn plan(bottommost: bool) -> Plan {
        Plan {
            inputs: Vec::new(),
            output_level: 6,
            bottommost,
            cuts: Vec::new(),
            reserved: None,
            collect: Vec::new(),
            below: None,
            clears: Vec::new(),
        }
    }

    #[test]
    fn a_compaction_without_released_windows_decides_once_to_look_at_none() {
        // MQLR row 15: the per-key checks of the cold tier are one branch decided for the job.
        let cfg = LsmConfig::default();
        let drop = ReleasedDrop {
            start: b"a".to_vec(),
            end: b"z".to_vec(),
            field: "t".into(),
            low: 0,
            high: 10,
        };
        let windows = GcTable::default().with_released((&b"a"[..], &b"z"[..]), vec![drop]);
        assert!(!CompactJob::new(&cfg, plan(true), GcTable::default()).drops_released);
        assert!(!CompactJob::new(&cfg, plan(false), windows.clone()).drops_released);
        let job = CompactJob::new(&cfg, plan(true), windows);
        assert!(job.drops_released, "a last-level job with windows drops released documents");
    }
}
