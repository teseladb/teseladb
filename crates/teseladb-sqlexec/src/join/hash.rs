//! The hash join (025 FR-049, FR-050).
//!
//! The algorithm is the original's: the build side goes into a hash table from the hash of its keys to its rows,
//! chained, and each row of the probe side looks up its key; the kinds of join differ in what they give for the rows
//! without a match. The wrapper is the node's: both sides are split into stretches of the hash (16 partitions); a step
//! reads the rows its budget pays for; when the build side does not fit, its largest partitions go to the temporary
//! store, the probe rows of those partitions follow them there, and each spilled partition is joined alone at the end.
//! A spilled partition that does not fit when it comes back is split again with another seed, up to eight levels, and
//! one that a split cannot divide is joined in chunks of its build rows (FR-034, module `stretch`).
//! Keys are compared as bytes in the row format; a null key never matches. A cross join is a join on no key.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::account::{Charge, MemoryError};
use teseladb_columns::array::{Array, ArrayRef, BooleanArray, UInt32Array, new_null_array};
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::compute::{concat_batches, interleave, take_record_batch};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::hash_table::HashTable;

use crate::aggregate::groups::{INLINE_BYTES, inline_key, inline_length, number_bytes, words_of};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_columns::row::{RowConverter, Rows, SortField};
use teseladb_hash::Keyed;
use teseladb_sqlplan::common::float_semantics::normalize_floats;
use teseladb_sqlplan::common::utils::memory::RecordBatchMemoryTracker;
use teseladb_sqlplan::common::{Result, SqlError};

use super::{BoundsSink, BoundsTracker, BuildSide, JoinType, drops_unmatched_probe_rows};
use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::error;
use crate::error::Invariant;
use crate::operator::{Batch, InputId, Inputs, Operator, SpillFile, StatementEnv, Step, Took};
use crate::physical_expr::PhysicalExpr;
use crate::spill::{SpillCodec, SpillWriter};

mod build;
mod direct;
mod probe;
mod stretch;

use direct::{Direct, Filling, Scattering, Together};
use stretch::{ChunkProbe, Joining, Splitting, Stretch};

const FANOUT: usize = 16;
const NONE: u32 = u32::MAX;

/// A key of at most [`INLINE_BYTES`] bytes, filled with zeros, beside the head of the chain of its build rows and
/// whether the chain has that row alone.
#[derive(Debug, Clone, Copy)]
struct Slot {
    key: [u8; INLINE_BYTES],
    head: u32,
    alone: bool,
}

/// A key that is one number, as it is, beside the head of the chain of its build rows and whether the chain has
/// that row alone.
#[derive(Debug, Clone, Copy)]
struct NumberSlot {
    word: u64,
    head: u32,
    alone: bool,
}

/// The keys of the rows of a batch, as the tables of the join tell them apart.
#[derive(Debug)]
enum Keys {
    /// In the row format.
    Rows(Rows),
    /// The one key column, of numbers: the bytes of each value as a word, the rest zeros.
    Numbers(Vec<u64>),
}

/// The table of a partition, from the hash of a key to the head of the chain of its build rows.
///
/// A probe row that found its key went to five places of the partition, each a miss of the cache with a build side
/// of a million rows: the table, the key kept (its offsets and its bytes), the next row of the chain, the mark of
/// the match and where the row is. `HashJoin::probe` itself was a third of the CPU of a join of ten million rows
/// with a million, 61 ns a probe row (025 campaign, profiled pass t2-all). A short key of one length stays in the
/// table with what the probe needs to know of its chain.
#[derive(Debug)]
enum Table {
    /// The head of each chain, whose key is read from the keys kept to tell it from a row's.
    Kept(HashTable<u32>),
    /// Each key, of `bytes` bytes every one, beside its chain.
    Inline { table: HashTable<Slot>, bytes: usize },
    /// Each key, one number, beside its chain. In the row format a number of eight bytes was written as nine,
    /// hashed as bytes and kept in a slot of 40 with its hash; as itself, it is hashed as a word and kept in one of
    /// 24. Joining ten million rows with a million numbers took 9.0 ns a row with the number as the key of the
    /// table (example `key_floor`), and 17.9 through the row format (example `join_floor`).
    Numbers(HashTable<NumberSlot>),
}

impl Default for Table {
    fn default() -> Table {
        Table::Kept(HashTable::new())
    }
}

impl Part {
    /// Where build row `entry` is: its batch and its place in it. The rows of a partition of one batch are in it
    /// in the order they came, so the row is where its number says and the list of places is not read.
    fn place(&self, entry: u32) -> (u32, u32) {
        if self.batches.len() == 1 {
            debug_assert_eq!(self.rows[entry as usize], (0, entry));
            return (0, entry);
        }
        touched();
        self.rows[entry as usize]
    }
}

/// How many rows before its search or its insertion the places of a row in the table of a partition are asked of
/// the processor ([`HashTable::prefetch`]).
const ASKED_AHEAD: usize = 8;

impl Table {
    /// Asks the processor for the places a search of `hash` reads first.
    #[inline]
    fn prefetch(&self, hash: u64) {
        match self {
            Table::Kept(table) => table.prefetch(hash),
            Table::Inline { table, .. } => table.prefetch(hash),
            Table::Numbers(table) => table.prefetch(hash),
        }
    }

    fn allocated_bytes(&self) -> usize {
        match self {
            Table::Kept(table) => table.allocated_bytes(),
            Table::Inline { table, .. } => table.allocated_bytes(),
            Table::Numbers(table) => table.allocated_bytes(),
        }
    }

    /// The head of the chain of the key `row` of `keys`, and whether the chain is known to have that row alone.
    /// `stored` are the keys of the partition's build rows. The keys of a batch are written as the tables of its
    /// join keep them, the join decides both: a table asked with keys of another kind has none of them.
    fn head(&self, hash: u64, stored: &Rows, keys: &Keys, row: usize) -> Option<(u32, bool)> {
        match (self, keys) {
            (Table::Kept(table), Keys::Rows(keys)) => table
                .find(hash, |&head| stored_row_eq(stored, head, keys, row))
                .map(|&head| (head, false)),
            (Table::Inline { table, bytes }, Keys::Rows(keys)) => {
                let key = inline_key(keys.row(row).data(), *bytes);
                table.find(hash, |slot| slot.key == key).map(|slot| (slot.head, slot.alone))
            }
            (Table::Numbers(table), Keys::Numbers(words)) => {
                let word = words[row];
                table.find(hash, |slot| slot.word == word).map(|slot| (slot.head, slot.alone))
            }
            _ => {
                debug_assert!(false, "the keys of a batch are not written as the table keeps them");
                None
            }
        }
    }

    /// Puts build row `entry`, whose key is `row` of `keys`, at the head of the chain of its key; the head it had,
    /// or [`NONE`].
    fn link(&mut self, hash: u64, entry: u32, stored: &Rows, keys: &Keys, row: usize) -> u32 {
        let keys = match (&*self, keys) {
            (Table::Numbers(_), Keys::Numbers(words)) => {
                let word = words[row];
                let Table::Numbers(table) = self else { return NONE };
                return match table.find_mut(hash, |slot| slot.word == word) {
                    Some(slot) => {
                        slot.alone = false;
                        std::mem::replace(&mut slot.head, entry)
                    }
                    None => {
                        table.insert(hash, NumberSlot { word, head: entry, alone: true });
                        NONE
                    }
                };
            }
            (Table::Kept(_) | Table::Inline { .. }, Keys::Rows(keys)) => keys,
            _ => {
                debug_assert!(false, "the keys of a batch are not written as the table keeps them");
                return NONE;
            }
        };
        match self {
            Table::Numbers(_) => NONE,
            Table::Kept(table) => {
                match table.find_mut(hash, |&head| stored_row_eq(stored, head, keys, row)) {
                    Some(head) => std::mem::replace(head, entry),
                    None => {
                        table.insert(hash, entry);
                        NONE
                    }
                }
            }
            Table::Inline { table, bytes } => {
                let key = inline_key(keys.row(row).data(), *bytes);
                match table.find_mut(hash, |slot| slot.key == key) {
                    Some(slot) => {
                        slot.alone = false;
                        std::mem::replace(&mut slot.head, entry)
                    }
                    None => {
                        table.insert(hash, Slot { key, head: entry, alone: true });
                        NONE
                    }
                }
            }
        }
    }
}

/// The rows of the build side of one partition, its table and which rows found a match.
#[derive(Debug, Default)]
struct Part {
    batches: Vec<RecordBatch>,
    rows: Vec<(u32, u32)>,
    keys: Option<Rows>,
    table: Table,
    next: Vec<u32>,
    matched: Vec<bool>,
    /// The bytes of its rows and of their links, which choose the partition to spill; what the operator holds is
    /// counted by buffer (`HashJoin::buffers`).
    held: usize,
    build_file: Option<SpillFile>,
    probe_file: Option<SpillFile>,
    /// The build rows read back from the spill, gathered into whole batches.
    gather: Option<BatchCoalescer>,
    /// The build rows kept in its batches that are not linked into its table yet.
    unlinked: usize,
}

#[derive(Debug)]
enum Phase {
    Build,
    /// Takes the build rows kept together to their partitions (module `direct`).
    Scattering(Scattering),
    /// Fills the direct table with the build rows kept together (module `direct`).
    Filling(Box<Filling>),
    /// Links the build rows of the partitions in memory into their tables, a partition after another.
    Linking(Linking),
    Probe,
    /// Gives the build rows without a match of the partitions in memory.
    Unmatched(usize),
    /// Starts joining the next spilled stretch, or ends.
    NextStretch,
    /// Joins a spilled stretch: reads its build rows, all or a chunk, then a pass over its probe rows.
    Joining(Box<Joining>),
    /// Splits a spilled stretch that does not fit into stretches of the next level.
    Splitting(Box<Splitting>),
    Done,
}

/// Where the linking of the build side goes on: the partition, its batch and the row of the batch.
#[derive(Debug, Default, Clone, Copy)]
struct Linking {
    index: usize,
    batch: usize,
    row: usize,
}

/// What a build row kept in memory will hold once it is linked, besides its columns: its place, its link and its
/// mark (16 bytes, as [`HashJoin::held`] weighs them), and its slot of the table with its part of the free ones
/// (48). The rows of a partition are linked when the build side is whole, and they count for the operator's limit
/// from the moment they are kept; what the tables weigh in the end is weighed again as they are filled.
const UNLINKED_BYTES: usize = 64;

/// The columns of its rows a join gives when the operator after it reads only some: their places among the left
/// columns followed by the right ones, in the order asked, and which of the probe and of the build columns they
/// are. The join gathers no other.
#[derive(Debug)]
struct Given {
    columns: Vec<usize>,
    probe: Vec<bool>,
    build: Vec<bool>,
}

/// The hash join of a left input (0) and a right input (1).
#[derive(Debug)]
pub struct HashJoin {
    kind: JoinType,
    build: BuildSide,
    left_keys: Vec<usize>,
    right_keys: Vec<usize>,
    /// The bytes of each value of the key when it is one column of numbers and a null key matches none: the tables
    /// keep each number as it is ([`Table::Numbers`]).
    numbers: Option<usize>,
    left_schema: SchemaRef,
    right_schema: SchemaRef,
    /// The schema of the batches it gives: the columns of its sides, or those asked for alone ([`Given`]).
    schema: SchemaRef,
    /// The columns the operator after it asked for alone, when it did ([`Operator::give_only`]).
    given: Option<Given>,
    converter: RowConverter,
    /// The length of every key in the converter's rows, when they all have one short enough for the table to keep
    /// ([`Table::Inline`]).
    inline: Option<usize>,
    keyed: Option<Keyed>,
    parts: Vec<Part>,
    /// The buffers the batches of the partitions in memory keep, each counted once for the whole operator: the
    /// parts of a batch split by `take` share the data buffers of its view columns and the values of its
    /// dictionaries, and a batch read back is shared by nothing else.
    buffers: RecordBatchMemoryTracker,
    build_codec: SpillCodec,
    probe_codec: SpillCodec,
    writer: SpillWriter,
    pending: Option<(Batch, usize)>,
    phase: Phase,
    out: Option<BatchCoalescer>,
    flushed: bool,
    ready: VecDeque<Batch>,
    /// The condition a pair with equal keys must also meet, over the left columns followed by the right ones.
    filter: Option<Rc<dyn PhysicalExpr>>,
    /// The schema the condition reads: the left columns and the right ones, all admitting nulls.
    pair_schema: SchemaRef,
    /// Whether a null key equals a null key.
    null_equal: bool,
    /// Whether an anti join keeps the semantics of `NOT IN`.
    null_aware: bool,
    /// The rows of the build side, and whether one of them has a null key.
    build_rows: u64,
    build_has_null: bool,
    /// The build rows so far whose key matches nothing, dealt in turn among the partitions.
    unmatchable: usize,
    /// The spilled stretches still to join, the next first.
    stretches: VecDeque<Stretch>,
    /// Which probe rows of a stretch joined in chunks found a match in an earlier chunk, when the join gives probe
    /// rows by whether they found one.
    chunk_probe: Option<ChunkProbe>,
    /// What the join holds outside the buffers of its batches (its key rows, tables, links and the bits of a
    /// stretch joined in chunks), charged to the statement (FR-034).
    outside: Charge,
    /// A probe batch whose walk stopped inside the chain of a row, the partition it probes (all, when `None`) and
    /// where it resumes.
    resume: Option<(RecordBatch, Option<usize>, Resume)>,
    /// Where the bounds of the build side's keys go once it is whole, and what it gathered of them (025 FR-052).
    bounds: Option<(BoundsSink, BoundsTracker)>,
    /// The probe rows of each partition in memory, kept while the probe side comes when the tables of the build
    /// side do not fit the cache ([`HashJoin::defer`]); empty when each batch is probed as it comes.
    deferred: Vec<Deferred>,
    /// The bytes of the probe rows kept so.
    deferred_bytes: usize,
    /// The probe rows kept that are joined now, a partition after another: each batch, its partition and the row it
    /// goes on from.
    to_probe: VecDeque<(RecordBatch, usize, usize)>,
    /// Where it says what it took, for whoever asked.
    told: Option<Rc<Took>>,
    /// Whether the join may go through a direct table when its build side allows one (module `direct`).
    direct_allowed: bool,
    /// The build side kept together, as it comes, while the join may go through a direct table.
    together: Option<Together>,
    /// The direct table of the build side, once it is whole with keys one a row and close together.
    direct: Option<Direct>,
}

/// The tables of a build side, in bytes, from which its probe rows are joined a partition after another. A probe
/// row goes to a place of its own in the table of its partition: with a build side of a million rows the tables
/// of the sixteen partitions are 36 MiB, every probe row misses the cache, and the join took 45 ns a probe row;
/// joined stretch by stretch through the temporary store, each stretch against a table that stays in the cache,
/// it took 32 (example `join_floor`).
const DEFER_FROM_BYTES: usize = 4 << 20;

/// The probe rows of one partition kept until they are joined: gathered into whole batches.
#[derive(Debug)]
struct Deferred {
    gathered: BatchCoalescer,
    whole: Vec<RecordBatch>,
}

fn nullable(schema: &Schema, nullable: bool) -> Vec<FieldRef> {
    schema
        .fields()
        .iter()
        .map(|field| {
            Rc::new(Field::new(
                field.name(),
                field.data_type().clone(),
                nullable || field.is_nullable(),
            ))
        })
        .collect()
}

impl HashJoin {
    /// The join `kind` of `left` and `right` on the pairs of columns `left_keys[i] = right_keys[i]`, building
    /// `build`.
    pub fn try_new(
        kind: JoinType,
        left: SchemaRef,
        right: SchemaRef,
        left_keys: Vec<usize>,
        right_keys: Vec<usize>,
        build: BuildSide,
    ) -> Result<Self> {
        if left_keys.len() != right_keys.len() {
            return Err(SqlError::Plan("a hash join has as many keys on each side".into()));
        }
        let (left_keys, right_keys) = if kind == JoinType::Cross {
            (Vec::new(), Vec::new())
        } else {
            (left_keys, right_keys)
        };
        let fields = if left_keys.is_empty() {
            vec![SortField::new(DataType::Null)]
        } else {
            left_keys
                .iter()
                .map(|&column| SortField::new(left.field(column).data_type().clone()))
                .collect()
        };
        let schema = match kind {
            JoinType::Semi | JoinType::Anti => left.clone(),
            _ => {
                let left_null = matches!(kind, JoinType::Right | JoinType::Full);
                let right_null = matches!(kind, JoinType::Left | JoinType::Full);
                let mut fields = nullable(&left, left_null);
                fields.extend(nullable(&right, right_null));
                Rc::new(Schema::new(fields))
            }
        };
        let (build_schema, probe_schema) = match build {
            BuildSide::Left => (left.clone(), right.clone()),
            BuildSide::Right => (right.clone(), left.clone()),
        };
        let mut pair_fields = nullable(&left, true);
        pair_fields.extend(nullable(&right, true));
        let key_types: Vec<DataType> =
            left_keys.iter().map(|&column| left.field(column).data_type().clone()).collect();
        let converter = RowConverter::new(fields)?;
        let numbers = match (key_types.as_slice(), right_keys.as_slice()) {
            ([left_type], [right_key]) if right.field(*right_key).data_type() == left_type => {
                number_bytes(left_type)
            }
            _ => None,
        };
        Ok(Self {
            numbers,
            filter: None,
            pair_schema: Rc::new(Schema::new(pair_fields)),
            null_equal: false,
            null_aware: false,
            build_rows: 0,
            build_has_null: false,
            unmatchable: 0,
            stretches: VecDeque::new(),
            chunk_probe: None,
            outside: Charge::default(),
            resume: None,
            deferred: Vec::new(),
            deferred_bytes: 0,
            to_probe: VecDeque::new(),
            told: None,
            direct_allowed: true,
            together: None,
            direct: None,
            bounds: None,
            kind,
            build,
            left_keys,
            right_keys,
            left_schema: left,
            right_schema: right,
            schema,
            given: None,
            inline: inline_length(&converter, &key_types)?,
            converter,
            keyed: None,
            parts: (0..FANOUT).map(|_| Part::default()).collect(),
            buffers: RecordBatchMemoryTracker::new(),
            build_codec: SpillCodec::try_new(build_schema)?,
            probe_codec: SpillCodec::try_new(probe_schema)?,
            writer: SpillWriter::default(),
            pending: None,
            phase: Phase::Build,
            out: None,
            flushed: false,
            ready: VecDeque::new(),
        })
    }

    /// The same join, whose pairs with equal keys must also meet `filter`, over the left columns followed by the
    /// right ones; the rows whose pairs it all refused count as rows without a match.
    pub fn with_filter(mut self, filter: Option<Rc<dyn PhysicalExpr>>) -> Self {
        self.filter = filter;
        self
    }

    /// The same join through the tables of its partitions, whatever the keys of its build side: what the tests of
    /// those tables ask for, whose keys are one a row and close together.
    #[cfg(test)]
    fn through_tables(mut self) -> Self {
        self.direct_allowed = false;
        self
    }

    /// The same join, which leaves in `told` the most bytes it held between two steps, among how many partitions the rows
    /// of its build side were and how many of them went to disk.
    pub fn with_took(mut self, told: Rc<Took>) -> Self {
        self.told = Some(told);
        self
    }

    /// The same join, where a null key matches a null key when `null_equal`, as the set operations want.
    pub fn with_null_equal(mut self, null_equal: bool) -> Self {
        self.null_equal = null_equal;
        // A number says nothing of whether it is null: keys that match when both are null go by the row format.
        if null_equal {
            self.numbers = None;
        }
        self
    }

    /// The same join, which as an anti join keeps the semantics of `NOT IN` when `null_aware`: no row when the
    /// right side has a null key, and no left row with a null key unless the right side is empty.
    pub fn with_null_aware(mut self, null_aware: bool) -> Self {
        self.null_aware = null_aware;
        self
    }

    /// The same join, which sends the bounds of its build side's keys to `sink` once the build side is whole (025
    /// FR-052), named by the probe side's key columns. Only a join that never gives a probe row without a match
    /// ([`drops_unmatched_probe_rows`]) sends them: set the null semantics first; for any other the sink is dropped.
    ///
    /// # Errors
    ///
    /// A key type the row format does not take.
    pub fn with_build_bounds(mut self, sink: Option<BoundsSink>) -> Result<Self> {
        let Some(sink) = sink else { return Ok(self) };
        if self.build_keys().is_empty()
            || !drops_unmatched_probe_rows(self.kind, self.build, self.null_equal, self.null_aware)
        {
            return Ok(self);
        }
        let (build_schema, probe_schema) = match self.build {
            BuildSide::Left => (&self.left_schema, &self.right_schema),
            BuildSide::Right => (&self.right_schema, &self.left_schema),
        };
        let names =
            self.probe_keys().iter().map(|&k| probe_schema.field(k).name().clone()).collect();
        let types: Vec<DataType> =
            self.build_keys().iter().map(|&k| build_schema.field(k).data_type().clone()).collect();
        let tracker = BoundsTracker::try_new(names, &types)?;
        self.bounds = Some((sink, tracker));
        Ok(self)
    }

    /// Sends the bounds of the build side's keys, once: the build side is whole.
    fn send_bounds(&mut self) -> Result<()> {
        if let Some((sink, tracker)) = self.bounds.take() {
            (sink.0)(&tracker.bounds()?);
        }
        Ok(())
    }

    /// Whether an anti join gives a probe row: one without a match, under the semantics of `NOT IN` when the join
    /// is null aware.
    fn anti_keeps(&self, found: bool, valid: bool) -> bool {
        if !self.null_aware {
            return !found;
        }
        if self.build_rows == 0 {
            return true;
        }
        !self.build_has_null && valid && !found
    }

    fn build_input(&self) -> InputId {
        match self.build {
            BuildSide::Left => InputId(0),
            BuildSide::Right => InputId(1),
        }
    }

    fn probe_input(&self) -> InputId {
        InputId(1 - self.build_input().0)
    }

    fn build_keys(&self) -> &[usize] {
        match self.build {
            BuildSide::Left => &self.left_keys,
            BuildSide::Right => &self.right_keys,
        }
    }

    fn probe_keys(&self) -> &[usize] {
        match self.build {
            BuildSide::Left => &self.right_keys,
            BuildSide::Right => &self.left_keys,
        }
    }

    /// Whether this is a semi or anti join that builds its left side: the probe rows only mark the build rows they
    /// match, and the build rows are given at the end, the matched ones (semi) or the others (anti).
    fn marks_build(&self) -> bool {
        self.build == BuildSide::Left && matches!(self.kind, JoinType::Semi | JoinType::Anti)
    }

    /// Whether the build rows without a match are given, with nulls on the probe side.
    fn build_outer(&self) -> bool {
        match self.build {
            BuildSide::Left => matches!(self.kind, JoinType::Left | JoinType::Full),
            BuildSide::Right => matches!(self.kind, JoinType::Right | JoinType::Full),
        }
    }

    /// Whether the probe rows without a match are given, with nulls on the build side.
    fn probe_outer(&self) -> bool {
        match self.build {
            BuildSide::Left => matches!(self.kind, JoinType::Right | JoinType::Full),
            BuildSide::Right => matches!(self.kind, JoinType::Left | JoinType::Full),
        }
    }

    /// The key rows of `batch` on `columns`, their hashes and whether each key has no null.
    fn keys_of(
        &self,
        batch: &RecordBatch,
        columns: &[usize],
    ) -> Result<(Keys, Vec<u64>, Vec<bool>)> {
        let keyed = self.keyed.as_ref().invariant("join not started")?;
        if columns.is_empty() {
            // A join on no key, the cross join: every row has the same key, one null that matches.
            let rows = self
                .converter
                .convert_columns(&[new_null_array(&DataType::Null, batch.num_rows())])?;
            let hashes = rows.iter().map(|row| keyed.bytes(row.data())).collect();
            return Ok((Keys::Rows(rows), hashes, vec![true; batch.num_rows()]));
        }
        if let (Some(bytes), [column]) = (self.numbers, columns) {
            // One column of numbers: each value is its own key, hashed as a word, and no key is written. The two
            // zeros of a float are one key, as in the row format.
            let data = normalize_floats(batch.column(*column)).to_data();
            let words = words_of(&data, bytes)?;
            let hashes = words.iter().map(|&word| keyed.word(word)).collect();
            let valid = match data.nulls() {
                Some(nulls) => nulls.iter().collect(),
                None => vec![true; batch.num_rows()],
            };
            return Ok((Keys::Numbers(words), hashes, valid));
        }
        // A float key is normalized (`-0.0` is `0.0`) so that the two zeros SQL holds equal match, as the original's
        // hash join normalizes its keys; the rows it gives keep their own values.
        let arrays: Vec<ArrayRef> =
            columns.iter().map(|&column| normalize_floats(batch.column(column))).collect();
        let rows = self.converter.convert_columns(&arrays)?;
        let hashes = rows.iter().map(|row| keyed.bytes(row.data())).collect();
        // A null key matches nothing, unless nulls are equal: the row format then compares them as equal bytes. The
        // nulls are the logical ones: a column of the Null type has no validity buffer and is null all the same.
        let nulls: Vec<_> = arrays.iter().map(|array| array.logical_nulls()).collect();
        let valid = (0..batch.num_rows())
            .map(|row| {
                self.null_equal || nulls.iter().all(|n| n.as_ref().is_none_or(|n| n.is_valid(row)))
            })
            .collect();
        Ok((Keys::Rows(rows), hashes, valid))
    }

    fn partition(hash: u64) -> usize {
        ((hash >> 40) as usize) % FANOUT
    }

    fn step_inner(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Step> {
        if self.keyed.is_none() {
            if self.null_aware && self.marks_build() {
                // `NOT IN` decides a left row by whether the right side has a null key, known only once it is
                // built: the original never swaps it either.
                return Err(SqlError::Plan("a null-aware anti join builds its right side".into()));
            }
            self.keyed = Some(Keyed::new(env.seed()));
            self.out = Some(BatchCoalescer::new(self.schema.clone(), env.batch_rows));
            self.together = self.may_go_direct().then(Together::default);
        }
        loop {
            if let Some(batch) = self.ready.pop_front() {
                return Ok(Step::Output(batch));
            }
            if self.writer.is_busy() {
                if let Some(request) = self.writer.advance(input.take_io())? {
                    return Ok(Step::NeedIo(request));
                }
                continue;
            }
            if let Some((slice, only, at)) = self.resume.take() {
                // The chain of a probe row goes on where the last step stopped.
                if budget.is_exhausted() {
                    self.resume = Some((slice, only, at));
                    return Ok(Step::Yield);
                }
                if let Some(next) = self.probe(&slice, only, budget, Some(at))? {
                    self.resume = Some((slice, only, next));
                }
                continue;
            }
            if let Some((batch, index, from)) = self.to_probe.pop_front() {
                // The probe rows kept for a partition, joined with it as the rows of the probe side are: half the
                // budget pays for the rows and half for what their matches give.
                let rows = match budget.spent() {
                    0 => rows_within(&batch, from, &Budget::new((budget.remaining() / 2).max(1))),
                    _ => 0,
                };
                if rows == 0 {
                    self.to_probe.push_front((batch, index, from));
                    return Ok(Step::Yield);
                }
                budget.charge(rows, rows_bytes(&batch, from, from + rows));
                let slice = batch.slice(from, rows);
                if from + rows < batch.num_rows() {
                    self.to_probe.push_front((batch, index, from + rows));
                }
                if let Some(at) = self.probe(&slice, Some(index), budget, None)? {
                    self.resume = Some((slice, Some(index), at));
                }
                continue;
            }
            match &mut self.phase {
                Phase::Build | Phase::Probe => {
                    let building = matches!(self.phase, Phase::Build);
                    let id = if building { self.build_input() } else { self.probe_input() };
                    if self.pending.is_none() {
                        match input.take(id) {
                            Some(batch) if batch.num_rows() == 0 => continue,
                            Some(batch) => self.pending = Some((batch, 0)),
                            None if input.is_finished(id) => {
                                if building && self.together.is_some() {
                                    // The build side is whole and kept together: a direct table, if its keys
                                    // allow one, and the partitions if not.
                                    self.phase = self.after_together(env)?;
                                } else if building {
                                    // The build side is whole: each partition keeps its rows in one batch, the
                                    // side's bounds go to the probe side's leaves, and the rows are linked into
                                    // the tables, a partition after another.
                                    self.gather_build()?;
                                    self.send_bounds()?;
                                    self.phase = Phase::Linking(Linking::default());
                                } else {
                                    self.phase = Phase::Unmatched(0);
                                    self.join_deferred()?;
                                    self.end_direct();
                                }
                                continue;
                            }
                            None => return Ok(Step::NeedInput(id)),
                        }
                    }
                    if budget.is_exhausted() {
                        return Ok(Step::Yield);
                    }
                    let Some((batch, from)) = self.pending.take() else { continue };
                    // The probe side takes half the budget: the other half pays for the rows its matches give.
                    let rows = if building || budget.spent() == 0 {
                        rows_within(&batch, from, &Budget::new((budget.remaining() / 2).max(1)))
                    } else {
                        0
                    };
                    let rows = if building { rows_within(&batch, from, budget) } else { rows };
                    if rows == 0 {
                        self.pending = Some((batch, from));
                        return Ok(Step::Yield);
                    }
                    budget.charge(rows, rows_bytes(&batch, from, from + rows));
                    let slice = batch.slice(from, rows);
                    if from + rows < batch.num_rows() {
                        self.pending = Some((batch, from + rows));
                    }
                    if building && self.together.is_some() {
                        self.keep_together(&slice)?;
                        if self.pending.is_none() && self.outgrew_together(env) {
                            self.phase = Self::scattering();
                        }
                    } else if building {
                        self.add_build(&slice)?;
                        // With every partition that holds rows spilled, what is left is the empty tables' one block
                        // each, which no spill gives back, and the rows that come next go to the files: the join goes
                        // on (FR-034). The statement's limit is weighed below.
                        while self.held() > env.operator_memory_limit && self.spill_largest(env)? {}
                        // The statement's memory is weighed once a whole batch is in, as the aggregation weighs it:
                        // what spills does not depend on where the budget cut the steps.
                        if self.pending.is_none() {
                            self.relieve_statement(env)?;
                        }
                    } else if !self.deferred.is_empty() {
                        self.defer(&slice, env)?;
                    } else if let Some(at) = self.probe(&slice, None, budget, None)? {
                        self.resume = Some((slice, None, at));
                    }
                }
                Phase::Scattering(at) => {
                    let at = *at;
                    if budget.is_exhausted() {
                        return Ok(Step::Yield);
                    }
                    self.phase = self.scatter_some(at, budget, env)?;
                }
                Phase::Filling(_) => {
                    if budget.is_exhausted() {
                        return Ok(Step::Yield);
                    }
                    let Phase::Filling(fill) = std::mem::replace(&mut self.phase, Phase::Probe)
                    else {
                        continue;
                    };
                    self.phase = self.fill_some(*fill, budget)?;
                }
                Phase::Linking(at) => {
                    let at = *at;
                    if budget.is_exhausted() {
                        return Ok(Step::Yield);
                    }
                    let next = self.link_some(at, budget)?;
                    // A table weighs what its keys make it weigh: what passes the operator's limit goes to the
                    // store, as while the side came, and the statement's memory is weighed at each partition.
                    while self.held() > env.operator_memory_limit && self.spill_largest(env)? {}
                    if next.is_none_or(|next| next.index != at.index) {
                        self.relieve_statement(env)?;
                    }
                    match next {
                        Some(next) => self.phase = Phase::Linking(next),
                        None => {
                            self.start_deferring(env);
                            self.phase = Phase::Probe;
                        }
                    }
                }
                Phase::Unmatched(index) => {
                    let index = *index;
                    if index >= FANOUT {
                        self.queue_spilled_partitions();
                        self.phase = Phase::NextStretch;
                        continue;
                    }
                    if self.parts[index].probe_file.is_none() {
                        self.unmatched(index)?;
                        self.take_part(index);
                    }
                    self.phase = Phase::Unmatched(index + 1);
                }
                Phase::NextStretch | Phase::Joining(_) | Phase::Splitting(_) => {
                    if let Some(step) = self.step_stretch(budget, input, env)? {
                        return Ok(step);
                    }
                }
                Phase::Done => {
                    if !self.flushed {
                        self.flushed = true;
                        let coalescer = self.out.as_mut().invariant("no coalescer")?;
                        coalescer.finish_buffered_batch()?;
                        while let Some(batch) = coalescer.next_completed_batch() {
                            self.ready.push_back(batch);
                        }
                        continue;
                    }
                    return Ok(Step::Done);
                }
            }
        }
    }

    /// The partitions of the inputs that went to the temporary store, queued as stretches of level 0 in their order.
    /// What was gathered for their files and did not fill a chunk goes to be written: the steps' loop finishes the
    /// writes before the first stretch is read.
    fn queue_spilled_partitions(&mut self) {
        self.writer.flush();
        for index in 0..FANOUT {
            if let Some(build) = self.parts[index].build_file.take() {
                // A partition that got no probe row has a file never written: removing it removes nothing.
                let probe = self.parts[index].probe_file.take().unwrap_or(SpillFile(u64::MAX));
                self.stretches.push_back(Stretch { build, probe, level: 0, chunked: false });
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The places of a partition, other than its table, this thread's joins went to ([`touched`]).
    static PLACES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// The probe rows this thread's joins kept by partition before they joined them ([`kept_for_later`]).
    static KEPT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// The build rows this thread's joins gave by walking the batches of every partition ([`gathered_from_many`]).
    static FROM_MANY: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the build rows of an output gathered from the batches of every partition.
#[inline]
fn gathered_from_many(rows: usize) {
    #[cfg(test)]
    FROM_MANY.with(|many| many.set(many.get() + rows as u64));
    #[cfg(not(test))]
    let _ = rows;
}

#[cfg(test)]
thread_local! {
    /// The matches this thread's joins walked one by one, a probe row and a build row each ([`walked`]).
    static WALKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a match walked on its own: listed as a candidate, then as a pair, then gathered.
#[inline]
fn walked() {
    #[cfg(test)]
    WALKED.with(|walked| walked.set(walked.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// The build rows this thread's joins took to the partition of their hash ([`parted`]).
    static PARTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, build rows taken to the partition of their hash.
#[inline]
fn parted(rows: usize) {
    #[cfg(test)]
    PARTED.with(|parted| parted.set(parted.get() + rows as u64));
    #[cfg(not(test))]
    let _ = rows;
}

#[cfg(test)]
thread_local! {
    /// The build values this thread's joins took by their place in a column of one length ([`taken_by_place`]).
    static BY_PLACE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, build values taken by their place in a column of values of one length.
#[inline]
fn taken_by_place(rows: usize) {
    #[cfg(test)]
    BY_PLACE.with(|values| values.set(values.get() + rows as u64));
    #[cfg(not(test))]
    let _ = rows;
}

/// Counts, in the tests, the probe rows a join keeps for their partitions until the probe side ends.
#[inline]
fn kept_for_later(rows: usize) {
    #[cfg(test)]
    KEPT.with(|kept| kept.set(kept.get() + rows as u64));
    #[cfg(not(test))]
    let _ = rows;
}

/// Counts, in the tests, that a join went to a place of a partition other than its table: a key kept, the next
/// row of a chain, the mark of a match or where a row is. Each is a place of its own in memory.
#[inline]
fn touched() {
    #[cfg(test)]
    PLACES.with(|places| places.set(places.get() + 1));
}

/// Whether the stored key `entry` of a partition equals the key `row` of `keys`.
fn stored_row_eq(stored: &Rows, entry: u32, keys: &Rows, row: usize) -> bool {
    touched();
    stored.row(entry as usize).data() == keys.row(row).data()
}

/// A row of the build side: its partition, its batch in the partition and its place in the batch.
type BuildRef = (usize, u32, u32);

/// Where the probe of a batch resumes: the row whose chain it was walking, the next entry of the chain and whether
/// the row already found a match.
#[derive(Debug, Clone, Copy)]
struct Resume {
    row: usize,
    entry: u32,
    found: bool,
}

impl Operator for HashJoin {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        let step = self.step_inner(budget, input, env).unwrap_or_else(Step::Failed);
        self.hold_outside(env);
        if let Some(told) = &self.told {
            told.held(self.buffers.memory_usage() + self.outside_bytes());
            let used = |part: &&Part| part.build_file.is_some() || !part.batches.is_empty();
            let parts = self.parts.iter().filter(used).count();
            told.parts.set(told.parts.get().max(parts));
        }
        step
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn give_only(&mut self, columns: &[usize]) -> bool {
        // Asked once, before the first step, of a join whose rows are those of its two sides.
        let started = self.keyed.is_some() || self.given.is_some();
        if started || matches!(self.kind, JoinType::Semi | JoinType::Anti) {
            return false;
        }
        let Some(fields) = columns
            .iter()
            .map(|&column| self.schema.fields().get(column).cloned())
            .collect::<Option<Vec<FieldRef>>>()
        else {
            return false;
        };
        let left = self.left_schema.fields().len();
        let mut sides = (vec![false; left], vec![false; self.right_schema.fields().len()]);
        for &column in columns {
            match column.checked_sub(left) {
                Some(right) => sides.1[right] = true,
                None => sides.0[column] = true,
            }
        }
        let (probe, build) = match self.build {
            BuildSide::Left => (sides.1, sides.0),
            BuildSide::Right => (sides.0, sides.1),
        };
        self.given = Some(Given { columns: columns.to_vec(), probe, build });
        self.schema = Rc::new(Schema::new(fields));
        true
    }

    fn inputs(&self) -> usize {
        2
    }

    fn name(&self) -> &'static str {
        "HashJoin"
    }
}

impl HashJoin {
    /// The bytes the join holds outside the buffers of its batches: the key rows, tables and links of the partitions
    /// in memory, the bits of the probe rows of a stretch joined in chunks, and the rows gathered for the files of
    /// the spilled partitions that do not fill a chunk yet.
    fn outside_bytes(&self) -> usize {
        // `held` weighs each build row's place, link and mark at 16 bytes.
        let parts = self.held().saturating_sub(self.buffers.memory_usage());
        parts
            + self.chunk_probe.as_ref().map_or(0, ChunkProbe::bytes)
            + self.writer.gathered_bytes()
    }

    /// Charges the statement with what the join holds outside the buffers now (FR-034): the buffers are charged as
    /// they are reserved, the rest is not.
    fn hold_outside(&mut self, env: &StatementEnv) {
        let bytes = self.outside_bytes();
        self.outside.hold(&env.memory, bytes);
    }

    /// Spills the largest partitions of the build side while the statement's memory is under pressure (FR-034), as
    /// the aggregation, the sort and the window operator relieve it. Past the statement's limit with nothing left to
    /// spill the statement ends with `ExceededMemoryLimit` (146); at the part's ceiling the join goes on, since
    /// other statements give their memory back. Only the build side is weighed so: a spilled stretch read back holds
    /// at most the operator's limit, and the rows the join gives are held by the operators that read them, which
    /// splitting a stretch again would not give back.
    fn relieve_statement(&mut self, env: &StatementEnv) -> Result<()> {
        loop {
            self.hold_outside(env);
            let Err(pressure) = env.memory.check() else { return Ok(()) };
            // What waits gathered for the spilled partitions' files goes out first: writing it gives its memory back
            // without sending another partition to the store.
            if self.writer.gathered_bytes() > 0 {
                self.writer.flush();
                continue;
            }
            if self.spill_largest(env)? {
                continue;
            }
            return match pressure {
                refused @ MemoryError::StatementLimit { .. } => Err(error::from_memory(&refused)),
                _ => Ok(()),
            };
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::{AsArray, Int64Array, StringViewArray};
    use teseladb_columns::datatypes::Int64Type;

    use super::*;
    use crate::driver::{Driver, Node};
    use crate::source::BatchSource;

    /// `SELECT * FROM probe JOIN build USING (k)` with `built` build rows, each key once, and probe rows whose
    /// keys go past them, through the tables of the partitions: what the join gives of each pair's four columns,
    /// sorted, and the probe rows it kept by partition until the probe side ended.
    fn joined(built: i64, probed: i64) -> (Vec<[i64; 4]>, u64) {
        joined_within(built, probed, usize::MAX)
    }

    /// [`joined`] by a join that may go through a direct table.
    fn joined_directly(built: i64, probed: i64) -> (Vec<[i64; 4]>, u64) {
        joined_as(built, probed, usize::MAX, true)
    }

    /// [`joined`] by a join that may hold `limit` bytes.
    fn joined_within(built: i64, probed: i64, limit: usize) -> (Vec<[i64; 4]>, u64) {
        joined_as(built, probed, limit, false)
    }

    /// [`joined`] by a join that may hold `limit` bytes and, when `direct`, go through a direct table.
    fn joined_as(built: i64, probed: i64, limit: usize, direct: bool) -> (Vec<[i64; 4]>, u64) {
        let schema = Rc::new(Schema::new(vec![
            Field::new("k", DataType::Int64, false),
            Field::new("v", DataType::Int64, false),
        ]));
        let side = |rows: i64, key: fn(i64, i64) -> i64, spread: i64| {
            let batches = (0..rows)
                .step_by(4_096)
                .map(|start| {
                    let range = start..(start + 4_096).min(rows);
                    let keys: ArrayRef = Rc::new(Int64Array::from_iter_values(
                        range.clone().map(|n| key(n, spread)),
                    ));
                    let values: ArrayRef =
                        Rc::new(Int64Array::from_iter_values(range.map(|n| n * 3)));
                    RecordBatch::try_new(Rc::clone(&schema), vec![keys, values]).expect("a batch")
                })
                .collect();
            Node::leaf(Box::new(BatchSource::new(Rc::clone(&schema), batches)))
        };
        let join = HashJoin::try_new(
            JoinType::Inner,
            Rc::clone(&schema),
            Rc::clone(&schema),
            vec![0],
            vec![0],
            BuildSide::Right,
        )
        .expect("a join");
        let join = if direct { join } else { join.through_tables() };
        // A probe row in three has no build row: its key is past them.
        let probe = side(probed, |n, spread| (n * 7_919) % spread, built + built / 2);
        let build = side(built, |n, _| n, 0);
        let mut root = Node::new(Box::new(join), vec![probe, build]);
        let env = StatementEnv::new(0, 42, MemoryAccount::new(usize::MAX))
            .with_operator_memory_limit(limit);
        KEPT.with(|kept| kept.set(0));
        let out = Driver::with_units(&env, 4_096).run(&mut root).expect("the run ends");
        let mut rows: Vec<[i64; 4]> = out
            .iter()
            .flat_map(|batch| {
                let column =
                    |at: usize| batch.column(at).as_primitive::<Int64Type>().values().to_vec();
                let (a, b, c, d) = (column(0), column(1), column(2), column(3));
                (0..batch.num_rows())
                    .map(move |row| [a[row], b[row], c[row], d[row]])
                    .collect::<Vec<_>>()
            })
            .collect();
        rows.sort_unstable();
        (rows, KEPT.with(std::cell::Cell::get))
    }

    /// The pairs [`joined`] gives of `built` build rows and `probed` probe rows.
    fn pairs_of(built: i64, probed: i64) -> Vec<[i64; 4]> {
        let mut rows: Vec<[i64; 4]> = (0..probed)
            .map(|n| ((n * 7_919) % (built + built / 2), n * 3))
            .filter(|(key, _)| *key < built)
            .map(|(key, value)| [key, value, key, key * 3])
            .collect();
        rows.sort_unstable();
        rows
    }

    /// An inner join on one key of whole numbers whose build side has one row a key, with its keys close together,
    /// goes through a direct table, the build row of each key at the place of the key: no build row is taken to the
    /// partition of its hash, no key is hashed, and the probe rows are joined as they come. Through the tables of
    /// sixteen partitions such a join took 12.3 ns a probe row with a million build rows and 18.5 with five
    /// million; through a direct table, 3.9 and 7.6 (examples `join_floor` and `direct_floor`).
    #[test]
    fn a_build_side_of_keys_close_together_one_a_row_is_joined_through_a_direct_table() {
        PARTED.with(|parted| parted.set(0));
        let (rows, kept) = joined_directly(200_000, 60_000);
        assert_eq!(rows, pairs_of(200_000, 60_000));
        assert_eq!(PARTED.with(std::cell::Cell::get), 0, "build rows taken to a partition");
        assert_eq!(kept, 0, "probe rows kept by partition");
    }

    /// A join whose next operator reads only some of its columns gives those alone, in the order asked, and
    /// gathers no other: through a direct table and through the tables of its partitions, whether every probe row
    /// finds a build row or not. Asked for none, it gives its rows without a column. The keys of a join are often
    /// read by nothing after it; gathered all the same, they were two of the three columns of what a join of ten
    /// million rows gave (025 campaign, profiled pass `e5-all`).
    #[test]
    fn a_join_asked_for_some_of_its_columns_gives_those_alone() {
        let schema = Rc::new(Schema::new(vec![
            Field::new("k", DataType::Int64, false),
            Field::new("v", DataType::Int64, false),
        ]));
        let side = |rows: i64, modulo: i64| {
            let batches = (0..rows)
                .step_by(1_000)
                .map(|start| {
                    let range = start..(start + 1_000).min(rows);
                    let keys: ArrayRef = Rc::new(Int64Array::from_iter_values(
                        range.clone().map(|n| (n * 7_919) % modulo),
                    ));
                    let values: ArrayRef =
                        Rc::new(Int64Array::from_iter_values(range.map(|n| n * 3 + modulo)));
                    RecordBatch::try_new(Rc::clone(&schema), vec![keys, values]).expect("a batch")
                })
                .collect();
            Node::leaf(Box::new(BatchSource::new(Rc::clone(&schema), batches)))
        };
        let join = |kind: JoinType| {
            let (left, right) = (Rc::clone(&schema), Rc::clone(&schema));
            HashJoin::try_new(kind, left, right, vec![0], vec![0], BuildSide::Right)
                .expect("a join")
        };
        // `probed` probe rows, of which those with a key under 3,000 find their build row.
        let run = |columns: Option<&[usize]>, direct: bool, probed: i64| -> Vec<Vec<i64>> {
            let mut join =
                if direct { join(JoinType::Inner) } else { join(JoinType::Inner).through_tables() };
            if let Some(columns) = columns {
                assert!(join.give_only(columns), "an inner join gives the columns asked for");
            }
            let sides = vec![side(9_000, probed), side(3_000, 3_000)];
            let mut root = Node::new(Box::new(join), sides);
            let env = StatementEnv::new(0, 42, MemoryAccount::new(usize::MAX));
            let out = Driver::with_units(&env, 4_096).run(&mut root).expect("the run ends");
            let mut rows: Vec<Vec<i64>> = out
                .iter()
                .flat_map(|batch| {
                    let columns: Vec<Vec<i64>> = batch
                        .columns()
                        .iter()
                        .map(|column| column.as_primitive::<Int64Type>().values().to_vec())
                        .collect();
                    (0..batch.num_rows())
                        .map(|row| columns.iter().map(|column| column[row]).collect())
                        .collect::<Vec<Vec<i64>>>()
                })
                .collect();
            rows.sort_unstable();
            rows
        };
        for direct in [true, false] {
            // Keys under 3,000: every probe row finds its build row; under 4,500: two in three do.
            for probed in [3_000, 4_500] {
                let whole = run(None, direct, probed);
                assert!(!whole.is_empty());
                let mut expected: Vec<Vec<i64>> =
                    whole.iter().map(|row| vec![row[3], row[1]]).collect();
                expected.sort_unstable();
                assert_eq!(run(Some(&[3, 1]), direct, probed), expected, "direct: {direct}");
                let none = run(Some(&[]), direct, probed);
                assert_eq!(none.len(), whole.len(), "direct: {direct}");
                assert!(none.iter().all(Vec::is_empty));
            }
        }
        // A join that gives the rows of one side, a column it does not have, and a second asking: refused.
        assert!(!join(JoinType::Semi).give_only(&[0]));
        let mut asked = join(JoinType::Inner);
        assert!(!asked.give_only(&[4]));
        assert!(asked.give_only(&[2]));
        assert!(!asked.give_only(&[1]));
    }

    /// A join through a direct table takes the texts of one length of its build side, the letter of a segment or
    /// the code of a country, by the place of each: it reads no offset of the column. Read two offsets a row, the
    /// text of one letter of a million build rows was 18.2 % of the CPU of a join of ten million rows (025
    /// campaign, profiled pass `g9-all`).
    #[test]
    fn a_direct_join_takes_the_texts_of_one_length_of_its_build_side_by_their_place() {
        use teseladb_columns::array::StringArray;

        let left = Rc::new(Schema::new(vec![Field::new("k", DataType::Int64, false)]));
        let right = Rc::new(Schema::new(vec![
            Field::new("id", DataType::Int64, false),
            Field::new("segment", DataType::Utf8, true),
            Field::new("name", DataType::Utf8, true),
        ]));
        let keys: ArrayRef =
            Rc::new(Int64Array::from_iter_values((0..9_000).map(|n| (n * 7_919) % 6_000)));
        let probe = RecordBatch::try_new(Rc::clone(&left), vec![keys]).expect("a batch");
        let ids: ArrayRef = Rc::new(Int64Array::from_iter_values(0..5_000));
        let letter = |n: i64| char::from(b'a' + (n % 8) as u8).to_string();
        let segments: ArrayRef = Rc::new(StringArray::from_iter_values((0..5_000).map(letter)));
        let names: ArrayRef =
            Rc::new(StringArray::from_iter_values((0..5_000).map(|n| format!("user {n}"))));
        let build =
            RecordBatch::try_new(Rc::clone(&right), vec![ids, segments, names]).expect("a batch");
        let join = HashJoin::try_new(
            JoinType::Inner,
            Rc::clone(&left),
            Rc::clone(&right),
            vec![0],
            vec![0],
            BuildSide::Right,
        )
        .expect("a join");
        let sides = vec![
            Node::leaf(Box::new(BatchSource::new(left, vec![probe]))),
            Node::leaf(Box::new(BatchSource::new(right, vec![build]))),
        ];
        let mut root = Node::new(Box::new(join), sides);
        let env = StatementEnv::new(0, 42, MemoryAccount::new(usize::MAX));
        BY_PLACE.with(|values| values.set(0));
        let out = Driver::with_units(&env, 4_096).run(&mut root).expect("the run ends");
        let mut pairs = 0;
        for batch in &out {
            let keys = batch.column(0).as_primitive::<Int64Type>();
            let segments = batch.column(2).as_string::<i32>();
            let names = batch.column(3).as_string::<i32>();
            for row in 0..batch.num_rows() {
                let key = keys.value(row);
                assert_eq!(segments.value(row), letter(key));
                assert_eq!(names.value(row), format!("user {key}"));
                pairs += 1;
            }
        }
        // Some five keys in six have a build row; each took its letter by its place, and its name by its
        // offsets.
        let found = (0..9_000_i64).filter(|n| (n * 7_919) % 6_000 < 5_000).count();
        assert_eq!(pairs, found);
        assert_eq!(BY_PLACE.with(std::cell::Cell::get), found as u64, "letters taken by place");
    }

    /// A probe row goes to a place of its own in the table of its partition. When the tables of the build side do
    /// not fit the cache every probe row misses it: with a million build rows the join took 45 ns a probe row,
    /// and 32 joined stretch by stretch through the temporary store, each stretch against a table that stays in
    /// the cache (example `join_floor`). Such a join keeps its probe rows by partition and joins them a partition
    /// after another; a build side of a few rows is probed as the rows come.
    #[test]
    fn the_probe_rows_of_a_build_side_larger_than_the_cache_are_joined_by_partition() {
        const PROBED: i64 = 60_000;
        let pairs = |built: i64| -> Vec<[i64; 4]> {
            let mut rows: Vec<[i64; 4]> = (0..PROBED)
                .map(|n| ((n * 7_919) % (built + built / 2), n * 3))
                .filter(|(key, _)| *key < built)
                .map(|(key, value)| [key, value, key, key * 3])
                .collect();
            rows.sort_unstable();
            rows
        };
        // 200,000 build rows: tables of some 7 MiB.
        FROM_MANY.with(|many| many.set(0));
        WALKED.with(|walked| walked.set(0));
        let (rows, kept) = joined(200_000, PROBED);
        assert_eq!(rows, pairs(200_000));
        assert_eq!(kept, PROBED as u64, "probe rows kept by partition");
        // Each key of the build side is of one row: the table says the build row of every probe row of a
        // partition, and no match is walked on its own.
        assert_eq!(WALKED.with(|walked| walked.replace(0)), 0, "matches walked one by one");
        // The rows of a partition find their build rows in its one batch: they are taken from it.
        assert_eq!(
            FROM_MANY.with(|many| many.replace(0)),
            0,
            "build rows gathered from every batch"
        );
        // 2,000 build rows are in the cache: every batch is probed as it comes, its rows in every partition.
        let (rows, kept) = joined(2_000, PROBED);
        assert_eq!(rows, pairs(2_000));
        assert_eq!(kept, 0, "probe rows kept by partition");
        assert!(FROM_MANY.with(std::cell::Cell::get) > 0);
    }

    #[test]
    fn the_parts_of_a_build_batch_count_the_view_data_they_share_once() -> Result<()> {
        let schema = Rc::new(Schema::new(vec![
            Field::new("k", DataType::Int64, false),
            Field::new("v", DataType::Utf8View, false),
        ]));
        let keys: ArrayRef = Rc::new(Int64Array::from_iter_values(0..1_000));
        // Values longer than a view holds: they live in the data buffers every part of the batch keeps.
        let views: ArrayRef =
            Rc::new(StringViewArray::from_iter_values((0..1_000).map(|v| format!("{v:0>200}"))));
        let data: usize =
            views.as_string_view().data_buffers().iter().map(|buffer| buffer.capacity()).sum();
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![keys, views]).expect("a batch");
        let mut join = HashJoin::try_new(
            JoinType::Inner,
            Rc::clone(&schema),
            Rc::clone(&schema),
            vec![0],
            vec![0],
            BuildSide::Right,
        )?;
        join.keyed = Some(Keyed::new(42));
        join.add_build(&batch)?;

        let parts = join.parts.iter().filter(|part| !part.batches.is_empty()).count();
        assert!(parts > 1, "the batch is split into {parts} parts");
        // The data once, plus the views and keys each part copied.
        assert!(
            join.buffers.memory_usage() < 2 * data,
            "{} bytes held for {data} bytes of data in {parts} parts",
            join.buffers.memory_usage()
        );
        for index in 0..FANOUT {
            join.take_part(index);
        }
        assert_eq!(join.buffers.memory_usage(), 0);
        Ok(())
    }

    /// The build side comes in the batches of its input, each split among the partitions: a partition holds
    /// thousands of batches of a few rows, and the output of every probe batch read all of them (025 campaign, pass
    /// j1-base: 99 % of a join of two large tables). Once the side is whole each partition keeps one batch.
    #[test]
    fn the_build_rows_of_a_partition_are_gathered_into_one_batch_and_their_links_follow_them()
    -> Result<()> {
        use teseladb_columns::datatypes::Int64Type;

        const ROWS: i64 = 3_000;
        const PER_BATCH: i64 = 7;
        let schema = Rc::new(Schema::new(vec![
            Field::new("k", DataType::Int64, false),
            Field::new("v", DataType::Int64, false),
        ]));
        let mut join = HashJoin::try_new(
            JoinType::Inner,
            Rc::clone(&schema),
            Rc::clone(&schema),
            vec![0],
            vec![0],
            BuildSide::Right,
        )?;
        join.keyed = Some(Keyed::new(42));
        for first in (0..ROWS).step_by(PER_BATCH as usize) {
            let last = (first + PER_BATCH).min(ROWS);
            let keys: ArrayRef = Rc::new(Int64Array::from_iter_values(first..last));
            let values: ArrayRef =
                Rc::new(Int64Array::from_iter_values((first..last).map(|k| k * 10)));
            let batch =
                RecordBatch::try_new(Rc::clone(&schema), vec![keys, values]).expect("a batch");
            join.add_build(&batch)?;
        }
        let small: Vec<usize> = join.parts.iter().map(|part| part.batches.len()).collect();
        assert!(
            small.iter().all(|&batches| batches > 100),
            "many small batches a partition: {small:?}"
        );
        let held = join.buffers.memory_usage();

        join.gather_build()?;
        join.link_all()?;

        let mut seen = Vec::new();
        for part in &join.parts {
            assert_eq!(part.batches.len(), 1, "one batch a partition");
            let batch = &part.batches[0];
            assert_eq!(batch.num_rows(), part.rows.len());
            let keys = batch.column(0).as_primitive::<Int64Type>();
            let values = batch.column(1).as_primitive::<Int64Type>();
            for (entry, &place) in part.rows.iter().enumerate() {
                // The rows keep the order they came in: the link of each is its place in the one batch.
                assert_eq!(place, (0, entry as u32));
                assert_eq!(values.value(entry), keys.value(entry) * 10);
                seen.push(keys.value(entry));
            }
            assert!(
                keys.values().windows(2).all(|pair| pair[0] < pair[1]),
                "in the order they came"
            );
        }
        seen.sort_unstable();
        assert_eq!(seen, (0..ROWS).collect::<Vec<_>>(), "every row once");
        assert!(
            join.buffers.memory_usage() <= held,
            "the gathered batches are counted in place of the small ones"
        );
        // Gathering again changes nothing, and neither does a partition without rows.
        join.gather_build()?;
        assert!(join.parts.iter().all(|part| part.batches.len() == 1));
        for index in 0..FANOUT {
            join.take_part(index);
        }
        assert_eq!(join.buffers.memory_usage(), 0);
        Ok(())
    }

    /// A probe side that does not fit kept whole beside the build side is joined in rounds: the rows kept are
    /// joined when they reach the operator's limit, a partition after another, and the rows that come after are
    /// kept again. Probed as they came from the first round on, each went to the table of another partition.
    #[test]
    fn the_probe_rows_a_limit_does_not_let_keep_whole_are_joined_in_rounds() {
        const BUILT: i64 = 200_000;
        const PROBED: i64 = 1_500_000;
        // The build side holds some 12 MiB and the probe rows 24: under 24 MiB they are kept in rounds.
        let (rows, kept) = joined_within(BUILT, PROBED, 24 << 20);
        assert_eq!(kept, PROBED as u64, "probe rows kept by partition");
        let expected = (0..PROBED).filter(|n| (n * 7_919) % (BUILT + BUILT / 2) < BUILT).count();
        assert_eq!(rows.len(), expected);
        assert!(rows.iter().all(|[key, value, built, built_value]| {
            key == built
                && *built_value == built * 3
                && (value / 3 * 7_919) % (BUILT + BUILT / 2) == *key
        }));
    }

    /// The build rows are linked into the tables once their side is whole, a partition after another and in the
    /// rows each step pays for. Linked as they came, the rows of each batch went to the tables of all the
    /// partitions, none of them in the cache: with five million build rows an insertion took 31 ns (example
    /// `join_floor`).
    #[test]
    fn the_build_rows_are_linked_a_partition_after_another_once_their_side_is_whole() -> Result<()>
    {
        const ROWS: i64 = 20_000;
        const PER_BATCH: i64 = 1_000;
        const A_STEP: u64 = 100;
        let schema = Rc::new(Schema::new(vec![Field::new("k", DataType::Int64, false)]));
        let mut join = HashJoin::try_new(
            JoinType::Inner,
            Rc::clone(&schema),
            Rc::clone(&schema),
            vec![0],
            vec![0],
            BuildSide::Right,
        )?;
        join.keyed = Some(Keyed::new(42));
        for first in (0..ROWS).step_by(PER_BATCH as usize) {
            let keys: ArrayRef = Rc::new(Int64Array::from_iter_values(first..first + PER_BATCH));
            let batch = RecordBatch::try_new(Rc::clone(&schema), vec![keys]).expect("a batch");
            join.add_build(&batch)?;
        }
        assert!(
            join.parts.iter().all(|part| part.rows.is_empty()),
            "no row is linked while its side comes"
        );

        join.gather_build()?;
        let mut at = join.link_some(Linking::default(), &mut Budget::new(A_STEP))?;

        // A step links the rows it pays for, of the first partition that has any.
        let linked: Vec<usize> = join.parts.iter().map(|part| part.rows.len()).collect();
        assert_eq!(linked.iter().sum::<usize>(), A_STEP as usize, "{linked:?}");
        assert_eq!(linked.iter().filter(|&&rows| rows > 0).count(), 1, "{linked:?}");
        let mut steps = 1;
        while let Some(place) = at {
            at = join.link_some(place, &mut Budget::new(A_STEP))?;
            steps += 1;
        }
        assert!(steps >= ROWS as u64 / A_STEP, "{steps} steps");
        let mut rows = 0;
        for part in &join.parts {
            assert_eq!(part.unlinked, 0);
            assert_eq!(
                part.rows.len(),
                part.batches.iter().map(RecordBatch::num_rows).sum::<usize>()
            );
            // Each row is where its number says: the rows of a partition are linked in the order they came.
            assert!(part.rows.iter().enumerate().all(|(entry, &place)| place == (0, entry as u32)));
            rows += part.rows.len();
        }
        assert_eq!(rows, ROWS as usize, "every row once");
        Ok(())
    }

    /// A probe row of an inner join whose key is short and of one length finds its match in the table alone: the
    /// key is there, with the head of its chain and that the chain is that row alone, the join marks no match
    /// nobody reads, and a row of a partition of one batch is where its number says. Each of those was a place of
    /// its own in memory for every probe row: 61 ns a row of a join of ten million rows with a million (025
    /// campaign, profiled pass t2-all).
    #[test]
    fn a_probe_of_short_keys_goes_to_the_table_alone() -> Result<()> {
        // A key of one number is kept as the number, in a slot of 24 bytes with its hash; a key of two numbers,
        // fourteen bytes in the row format, in one of 32.
        let numbers = short_keys_probe(vec![0])?;
        let rows = short_keys_probe(vec![0, 2])?;
        assert!(
            numbers <= 16 * 32 * (8 + 8 * 24),
            "{numbers} bytes of tables for keys of one number"
        );
        assert!(
            rows > numbers,
            "{rows} bytes of tables for keys of two numbers, {numbers} for one"
        );
        Ok(())
    }

    /// The probe of 2,100 rows against 3,000 build rows by the columns `keys`, short and of one length: the
    /// bytes the tables of the join weigh.
    fn short_keys_probe(keys: Vec<usize>) -> Result<usize> {
        use teseladb_columns::array::Int32Array;
        use teseladb_columns::datatypes::Int64Type;

        const BUILD: i64 = 3_000;
        const FOUND: i64 = 2_000;
        let schema = Rc::new(Schema::new(vec![
            Field::new("k", DataType::Int64, false),
            Field::new("v", DataType::Int64, false),
            Field::new("s", DataType::Int32, false),
        ]));
        let rows = |keys: Vec<i64>| {
            let values: ArrayRef =
                Rc::new(Int64Array::from_iter_values(keys.iter().map(|k| k * 10)));
            let small: ArrayRef =
                Rc::new(Int32Array::from_iter_values(keys.iter().map(|k| (k % 1_000) as i32)));
            let keys: ArrayRef = Rc::new(Int64Array::from(keys));
            RecordBatch::try_new(Rc::clone(&schema), vec![keys, values, small]).expect("a batch")
        };
        let mut join = HashJoin::try_new(
            JoinType::Inner,
            Rc::clone(&schema),
            Rc::clone(&schema),
            keys.clone(),
            keys,
            BuildSide::Right,
        )?;
        join.keyed = Some(Keyed::new(42));
        for first in (0..BUILD).step_by(7) {
            join.add_build(&rows((first..(first + 7).min(BUILD)).collect()))?;
        }
        join.gather_build()?;
        join.link_all()?;
        let tables = join.parts.iter().map(|part| part.table.allocated_bytes()).sum();
        join.out = Some(BatchCoalescer::new(Rc::clone(&join.schema), 8192));
        // Two thousand rows with a match and a hundred without.
        let probe = rows((0..FOUND).chain(BUILD + 50..BUILD + 150).collect());

        PLACES.with(|places| places.set(0));
        let resume = join.probe(&probe, None, &mut Budget::unlimited(), None)?;

        assert!(resume.is_none());
        assert_eq!(PLACES.with(std::cell::Cell::get), 0, "places read beyond the tables");
        // The pairs are those of the keys: each probe row with the build row of its key.
        let coalescer = join.out.as_mut().expect("the output");
        coalescer.finish_buffered_batch()?;
        let mut pairs = 0;
        while let Some(batch) = coalescer.next_completed_batch().or_else(|| join.ready.pop_front())
        {
            let left = batch.column(0).as_primitive::<Int64Type>();
            let right = batch.column(3).as_primitive::<Int64Type>();
            let built = batch.column(4).as_primitive::<Int64Type>();
            for row in 0..batch.num_rows() {
                assert_eq!(left.value(row), right.value(row));
                assert_eq!(built.value(row), left.value(row) * 10);
            }
            pairs += batch.num_rows();
        }
        assert_eq!(pairs, FOUND as usize);
        Ok(tables)
    }

    #[test]
    fn the_tables_links_and_chunk_marks_of_a_join_are_charged_to_the_statement_and_given_back()
    -> Result<()> {
        let schema = Rc::new(Schema::new(vec![Field::new("k", DataType::Int64, false)]));
        let keys: ArrayRef = Rc::new(Int64Array::from_iter_values(0..10_000));
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![keys]).expect("a batch");
        let env = StatementEnv::new(0, 7, teseladb_columns::account::MemoryAccount::new(1 << 30));
        let mut join = HashJoin::try_new(
            JoinType::Anti,
            Rc::clone(&schema),
            Rc::clone(&schema),
            vec![0],
            vec![0],
            BuildSide::Right,
        )?;
        join.keyed = Some(Keyed::new(42));
        join.add_build(&batch)?;
        join.link_all()?;
        let before = env.memory.used();

        join.hold_outside(&env);
        let tables = env.memory.used() - before;
        // A stretch joined in chunks marks a million probe rows: one bit each.
        let mut marks = ChunkProbe::default();
        marks.mark(999_999, true);
        join.chunk_probe = Some(marks);
        join.hold_outside(&env);
        let with_marks = env.memory.used() - before;

        assert!(tables >= 10_000 * 16, "{tables} bytes charged for 10,000 build rows");
        assert!(with_marks >= tables + 1_000_000 / 8, "{with_marks} bytes with the marks");
        join.chunk_probe = None;
        for index in 0..FANOUT {
            join.take_part(index);
        }
        join.hold_outside(&env);
        // The partitions taken leave an empty table each, which still holds its first block.
        let empty: usize = join.parts.iter().map(|part| part.table.allocated_bytes()).sum();
        assert_eq!(env.memory.used() - before, empty, "the rows' tables and marks given back");
        drop(join);
        assert_eq!(env.memory.used(), before, "everything given back once the join is dropped");
        Ok(())
    }
}
