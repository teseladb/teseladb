//! A scan in key order that hands over whole data blocks as their column blocks (010 FR-033): a
//! block of documents of one version whose versions the read sees all, and that no other source
//! can change, is the same as its column block's documents in key order.
//!
//! In a file with runs ([`teseladb_keys::columns::Run`]) one column block holds the documents of
//! the data blocks of a run. The scan still decides data block by data block, and hands over at
//! once the documents of those it takes one after the other: the whole run when nothing stands
//! in its way, which one look at the run's span says.

use std::sync::Arc;

use teseladb_keys::Hlc;
use teseladb_keys::columns::ColumnsView;
use teseladb_types::Bytes;

use crate::columns::typed::{RowsView, is_rows};
use crate::cursor::Cursor;
use crate::entry::{self, RangeTombstone};
use crate::read::Step;
use crate::sst::reader::Table;

/// The documents of one data block, or of several that follow one another in a run, as their
/// column block. A version of a block that only serves the history (014) is no document and the
/// batch leaves it out, where a scan of the rows gives it for its reader to pass over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Columns {
    /// The logical key of the batch's last document: a scan that stops after the batch goes on
    /// after it.
    pub last: Vec<u8>,
    /// Documents of the batch.
    pub docs: usize,
    payload: Bytes,
    /// The documents of the column block the batch is: all of them, or those of the data blocks
    /// the scan took of a run.
    rows: std::ops::Range<usize>,
}

impl Columns {
    /// The batch's rows of SQL with the type of each column (032 FR-013); `None` when it is of documents.
    #[must_use]
    pub fn rows(&self) -> Option<RowsView<'_>> {
        RowsView::checked(&self.payload).map(|view| view.of(self.rows.clone()))
    }

    /// The bytes of the block the batch's rows of SQL are in, and which of them they are, to send them to another node;
    /// `None` when it is of documents.
    #[must_use]
    pub fn block(&self) -> Option<(&[u8], std::ops::Range<usize>)> {
        is_rows(&self.payload).then(|| (&*self.payload, self.rows.clone()))
    }

    /// The batch of rows of SQL another node sent, with the key of its last one; `None` for bytes that are not a block or
    /// that does not have those rows.
    #[must_use]
    pub fn of_block(
        last: Vec<u8>,
        block: Vec<u8>,
        rows: std::ops::Range<usize>,
    ) -> Option<Columns> {
        let held = RowsView::parse(&block)?.rows();
        let fits = rows.start < rows.end && rows.end <= held;
        fits.then(|| Columns { last, docs: rows.len(), payload: block.into(), rows })
    }

    /// The batch's columns: those of its documents alone. A scan of rows of SQL asks [`Columns::rows`].
    pub fn view(&self) -> ColumnsView<'_> {
        ColumnsView::checked(&self.payload)
            .expect("a column block checked when it was read")
            .rows(self.rows.clone())
    }
}

/// A step of a scan that asks for columns: a step as any scan's, or a batch of documents.
#[derive(Debug)]
pub enum ColumnStep {
    /// A step as [`crate::Scan::next`] gives.
    Step(Step),
    /// The next documents of the scan, in key order.
    Columns(Columns),
}

/// The batch of data blocks `blocks` of `table`, which follow one another, whose documents are
/// documents `rows` of column block `payload`.
pub(crate) fn batch(
    table: &Table,
    blocks: std::ops::Range<usize>,
    payload: Bytes,
    rows: std::ops::Range<usize>,
) -> Columns {
    let last = entry::logical(table.last_key(blocks.end - 1)).to_vec();
    Columns { last, docs: rows.len(), payload, rows }
}

/// What a scan that takes columns wants of them.
#[derive(Clone, Debug)]
pub(crate) enum Want {
    /// These fields of the documents.
    Fields(Arc<[String]>),
    /// The rows of SQL, whatever columns they have.
    Rows,
}

/// The number of documents of column block `payload`, when it gives what `want` says.
pub(crate) fn fits(payload: &Bytes, want: &Want) -> Option<usize> {
    let want = match want {
        Want::Rows => return RowsView::checked(payload).map(|view| view.rows()),
        Want::Fields(_) if is_rows(payload) => return None,
        Want::Fields(want) => want,
    };
    // The reader checked the block when it read it from its file (`Table::columns`): its names and the kind of each
    // column answer, and the block is opened once, when the scan takes its columns.
    ColumnsView::serves(payload, want)
}

/// What a scan at `read` of keys below `end`, with the range tombstones it sees, knows when it
/// decides whether to take a block's columns.
pub(crate) struct Ask<'a> {
    pub(crate) read: Hlc,
    pub(crate) end: &'a [u8],
    pub(crate) tombstones: &'a [RangeTombstone],
}

/// What a scan that asks for columns knows of the keys a source holds in its span, beyond where the source's cursor
/// stands. A history file the scan leaves closed has its cursor at no entry, and its bounds are those of its one
/// block when it is small: the scan looks once at its first key in the span ([`crate::read::Scan`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Held {
    /// Nothing more than its cursor says.
    #[default]
    Unknown,
    /// No key of the scan's span.
    Nothing,
    /// No key of the scan's span below this logical key.
    From(Vec<u8>),
}

impl Held {
    /// Whether the source may hold a key at or below `hi`.
    fn reaches(&self, hi: &[u8]) -> bool {
        match self {
            Held::Unknown => true,
            Held::Nothing => false,
            Held::From(first) => first.as_slice() <= hi,
        }
    }
}

/// What a scan decides of data blocks `first` to `last` of `table`, which follow one another
/// with their columns in one column block, the cursor seeking `target` into the first or,
/// without one, coming to its first entry. It takes them when the read sees each of their
/// versions, they start where the cursor goes on and end below `ask.end`, no range tombstone
/// touches them and no source of `others` may hold one of their keys, by where its cursor stands
/// and by what the scan knows it holds.
fn choice<'c>(
    table: &Table,
    (first, last): (usize, usize),
    target: Option<&[u8]>,
    ask: &Ask<'_>,
    mut others: impl Iterator<Item = (&'c Cursor, &'c Held)>,
) -> ColumnChoice {
    if table.column_entry(first).is_none() {
        return ColumnChoice::NoColumns;
    }
    let seen = |k| table.column_entry(k).is_some_and(|e| e.max_ts <= ask.read);
    // The batch's last key comes from the index: a short one is not the last block's last
    // document.
    if !(first..=last).all(seen) || !table.exact_last(last) {
        return ColumnChoice::NotSeenWhole;
    }
    let (lo, _) = table.block_span(first);
    let (_, hi) = table.block_span(last);
    let from_start = match (target, first) {
        (None, _) => true,
        (Some(t), 0) => entry::compare(t, &entry::first_version(lo)).is_le(),
        // The block's keys come after `lo`, the last of the block before it.
        (Some(t), _) => entry::compare(t, &entry::after_all_versions(lo)).is_le(),
    };
    if !from_start || hi >= ask.end {
        return ColumnChoice::Edge;
    }
    if ask.tombstones.iter().any(|t| t.start.as_slice() <= hi && t.end.as_slice() > lo) {
        return ColumnChoice::Tombstone;
    }
    match others.find(|(c, held)| held.reaches(hi) && c.may_give(lo, hi, table)) {
        Some((Cursor::Mem(_), _)) => ColumnChoice::Memtable,
        Some(_) => ColumnChoice::OtherFile,
        None => ColumnChoice::Taken,
    }
}

/// Counts `blocks` data blocks decided as `choice`.
fn count(choice: ColumnChoice, blocks: usize) {
    CHOICES[choice as usize].fetch_add(blocks as u64, std::sync::atomic::Ordering::Relaxed);
}

/// How many data blocks of `table` from `i` on a scan takes at once as their columns, the
/// cursor seeking `target` into block `i` or, without one, coming to its first entry: none when
/// it does not take block `i` ([`choice`]); otherwise block `i` and the blocks that follow it in
/// its run, as far as it takes each. The rest of the run is decided at once when nothing stands
/// in its way, which is what a table at rest gives: one answer for some eighty data blocks.
/// `others` gives the scan's other sources each time it is asked.
pub(crate) fn takes_from<'c, I>(
    table: &Table,
    i: usize,
    target: Option<&[u8]>,
    ask: &Ask<'_>,
    others: impl Fn() -> I,
) -> usize
where
    I: Iterator<Item = (&'c Cursor, &'c Held)>,
{
    let run = table.column_run(i);
    let whole = run.len() > 1
        && choice(table, (i, run.end - 1), target, ask, others()) == ColumnChoice::Taken;
    if whole {
        count(ColumnChoice::Taken, run.len());
        return run.len();
    }
    // Block by block: `i` itself, also when it has no columns, for its choice to be counted.
    let mut taken = 0;
    for k in i..run.end.max(i + 1) {
        let target = if k == i { target } else { None };
        let decided = choice(table, (k, k), target, ask, others());
        count(decided, 1);
        if decided != ColumnChoice::Taken {
            break;
        }
        taken += 1;
    }
    taken
}

/// What a scan that asks for columns decided at a data block ([`takes_from`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnChoice {
    /// Its column block was taken.
    Taken,
    /// The block has no column block.
    NoColumns,
    /// A version of the block is above the read's mark, or its last key in the index is cut.
    NotSeenWhole,
    /// The scan starts inside the block or ends in it.
    Edge,
    /// A range tombstone touches the block.
    Tombstone,
    /// A memtable may give a key of the block.
    Memtable,
    /// Another file may give a key of the block.
    OtherFile,
}

impl ColumnChoice {
    /// Every choice, in the order of [`column_choices`].
    pub const ALL: [ColumnChoice; 7] = [
        ColumnChoice::Taken,
        ColumnChoice::NoColumns,
        ColumnChoice::NotSeenWhole,
        ColumnChoice::Edge,
        ColumnChoice::Tombstone,
        ColumnChoice::Memtable,
        ColumnChoice::OtherFile,
    ];

    /// Its label in the metrics.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            ColumnChoice::Taken => "taken",
            ColumnChoice::NoColumns => "no_columns",
            ColumnChoice::NotSeenWhole => "not_seen_whole",
            ColumnChoice::Edge => "edge",
            ColumnChoice::Tombstone => "tombstone",
            ColumnChoice::Memtable => "memtable",
            ColumnChoice::OtherFile => "other_file",
        }
    }
}

static CHOICES: [std::sync::atomic::AtomicU64; 7] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 7];

/// How many data blocks the scans of this process that ask for columns decided each way of
/// [`ColumnChoice::ALL`] (010 FR-033).
#[must_use]
pub fn column_choices() -> [u64; 7] {
    std::array::from_fn(|i| CHOICES[i].load(std::sync::atomic::Ordering::Relaxed))
}
