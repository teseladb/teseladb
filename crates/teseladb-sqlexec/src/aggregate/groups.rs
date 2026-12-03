//! The groups of an aggregation: the values of the group keys of each group, in the row format, and the node's open
//! hash table from the hash of those bytes to the number of the group. It is the original's grouping by rows
//! (`GroupValuesRows`) over the node's table, which grows in stretches so no insertion rebuilds it whole.
//!
//! With millions of groups every row of the input goes to places of memory of its own: the block of the table its
//! hash names, the slot there, and, for a key the table does not keep beside its group, where the keys are kept.
//! Searched one row after another, each waits for its own places before the next starts, and whether its group is
//! new, which no processor guesses, undoes what it had begun of the next: 81 ns a row with 4.3 million groups of a
//! number and a text (025 campaign, profiled pass `u1-all`). The rows of a batch whose keys are kept apart are
//! searched in stages instead ([`GroupTable::intern`]): first every row by its hash alone, then the keys those
//! searches found against the rows', and only then, in the order of the rows, the groups that are new. Within a
//! stage no row waits for another, and the processor fetches the places of several at once. The example
//! `aggregate_floor` measures it: the whole operator took 93.7 ns a row and takes 50.3.
//!
//! The stages are for that case alone. A key the table keeps beside its group is told in the slot, with no other
//! place to wait for, and its rows searched in stages took longer than one after another (28 ns against 20); and
//! a table of a few groups is all in the cache, where three passes over the rows cost more than one.
//!
//! Measured and left out: keys written as the bytes of their values in place of the row format, short enough to
//! stay in the table beside their group. Writing them took 9.0 ns a row against 7.8, and the table, with slots
//! twice as large, was searched in 32 ns against 35 for half the memory: 56 ns a row for the operator.

use teseladb_columns::array::{ArrayRef, new_null_array};
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::DataType;
use teseladb_columns::hash_table::HashTable;
use teseladb_columns::row::{Row, RowConverter, Rows, SortField};
use teseladb_hash::Keyed;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::float_semantics::normalize_floats;

/// The most bytes of a key the table of groups keeps beside the number of its group, and the table of a hash join
/// beside the head of its chain.
pub(crate) const INLINE_BYTES: usize = 16;

/// The bytes a key of `data_type` takes in the row format when every key of the type takes the same: a mark of
/// whether it is null, then its value.
fn fixed_bytes(data_type: &DataType) -> Option<usize> {
    match data_type {
        DataType::Boolean => Some(2),
        other => other.primitive_width().map(|width| 1 + width),
    }
}

/// The length of every key of `types` in the rows of `converter`, when they all have one of at most
/// [`INLINE_BYTES`]: the length the types say, held only if the converter gives it to a key of nulls. A type whose
/// rows the converter writes another way keeps its keys where they were.
pub(crate) fn inline_length(converter: &RowConverter, types: &[DataType]) -> Result<Option<usize>> {
    let said: Option<usize> = types.iter().map(fixed_bytes).sum();
    let Some(bytes) = said.filter(|bytes| (1..=INLINE_BYTES).contains(bytes)) else {
        return Ok(None);
    };
    let nulls: Vec<ArrayRef> = types.iter().map(|t| new_null_array(t, 1)).collect();
    let rows = converter.convert_columns(&nulls)?;
    Ok((rows.row(0).data().len() == bytes).then_some(bytes))
}

/// The key `key`, of `bytes` bytes, filled with zeros to [`INLINE_BYTES`].
pub(crate) fn inline_key(key: &[u8], bytes: usize) -> [u8; INLINE_BYTES] {
    let mut inline = [0_u8; INLINE_BYTES];
    inline[..bytes].copy_from_slice(&key[..bytes]);
    inline
}

/// The key rows of the batches of an aggregation, their hashes, and the converter every partition shares.
#[derive(Debug)]
pub(crate) struct KeyRows {
    converter: RowConverter,
    keyed: Keyed,
    types: Vec<DataType>,
    /// The length of every key, when they all have one of at most [`INLINE_BYTES`]: the table keeps such keys.
    inline: Option<usize>,
}

impl KeyRows {
    /// Keys of `types`, hashed with `seed`.
    pub(crate) fn try_new(types: &[DataType], seed: u64) -> Result<Self> {
        let converter =
            RowConverter::new(types.iter().map(|t| SortField::new(t.clone())).collect())?;
        let inline = inline_length(&converter, types)?;
        Ok(Self { converter, keyed: Keyed::new(seed), types: types.to_vec(), inline })
    }

    /// The key columns of `rows` with the keys' types. The row format keeps a dictionary's (or a run-end encoded
    /// array's) values, so a key of such a type, also inside a list or a struct, comes back as its values and is
    /// encoded again.
    fn columns<'a>(&self, rows: impl IntoIterator<Item = Row<'a>>) -> Result<Vec<ArrayRef>> {
        self.converter
            .convert_rows(rows)?
            .into_iter()
            .zip(&self.types)
            .map(|(column, data_type)| {
                if column.data_type() == data_type {
                    Ok(column)
                } else {
                    Ok(cast(column.as_ref(), data_type)?)
                }
            })
            .collect()
    }

    /// The rows of `columns` and the hash of each. A float key is normalized first (`-0.0` is `0.0`), so that the two
    /// zeros SQL holds equal fall into one group, as the original's grouping by rows does; the group keeps `0.0`.
    pub(crate) fn rows(&self, columns: &[ArrayRef], hashes: &mut Vec<u64>) -> Result<Rows> {
        let columns: Vec<ArrayRef> = columns.iter().map(normalize_floats).collect();
        let rows = self.converter.convert_columns(&columns)?;
        hashes.clear();
        hashes.extend(rows.iter().map(|row| self.keyed.bytes(row.data())));
        Ok(rows)
    }

    /// The empty groups of a partition.
    pub(crate) fn table(&self) -> GroupTable {
        let table = match self.inline {
            Some(bytes) => Table::Inline { table: HashTable::new(), bytes },
            None => Table::Kept(HashTable::new()),
        };
        GroupTable { values: self.converter.empty_rows(0, 0), table, reads: 0, found: Vec::new() }
    }

    /// The key columns of every group of `groups`, in the order of their numbers, leaving it empty.
    pub(crate) fn take_columns(&self, groups: &mut GroupTable) -> Result<Vec<ArrayRef>> {
        let columns = self.columns(groups.values.iter())?;
        *groups = self.table();
        Ok(columns)
    }

    /// The key columns of the groups numbered `from..from + count` of `groups`, which keeps them.
    pub(crate) fn columns_of(
        &self,
        groups: &GroupTable,
        from: usize,
        count: usize,
    ) -> Result<Vec<ArrayRef>> {
        self.columns(groups.values.iter().skip(from).take(count))
    }

    /// The bytes the converter holds.
    pub(crate) fn size(&self) -> usize {
        self.converter.size()
    }
}

/// A key of at most [`INLINE_BYTES`] bytes, filled with zeros, beside the number of its group.
#[derive(Debug, Clone, Copy)]
struct Inline {
    key: [u8; INLINE_BYTES],
    group: u32,
}

/// The number of no group: what a search by the hash alone gives a row whose hash no group has.
const NO_GROUP: u32 = u32::MAX;

thread_local! {
    /// The rows this thread's aggregations asked their tables of groups for ([`rows_asked`]).
    static ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the rows a table of groups is asked for.
#[inline]
fn asked(rows: usize) {
    #[cfg(test)]
    ASKED.with(|asked| asked.set(asked.get() + rows as u64));
    #[cfg(not(test))]
    let _ = rows;
}

/// The rows the tables of groups of this thread were asked for since the last call, in the tests.
#[cfg(test)]
pub(crate) fn rows_asked() -> u64 {
    ASKED.with(|asked| asked.replace(0))
}

/// The groups from which the rows of a batch are searched in stages: a table of fewer is in the cache, and its
/// rows are searched one after another.
const STAGED_FROM: usize = 8192;

#[cfg(test)]
thread_local! {
    /// The rows this thread's tables searched with the keys read as the search went ([`chained`]).
    static CHAINED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a row searched with the keys read as the search goes, each key waited for before the
/// search goes on: every row of a small table, and of a large one the rows whose key no group had when their
/// batch came.
#[inline]
fn chained() {
    #[cfg(test)]
    CHAINED.with(|chained| chained.set(chained.get() + 1));
}

/// The table from the hash of a key to its group.
#[derive(Debug)]
enum Table {
    /// The number of each group, whose key is read from the keys kept to tell it from a row's.
    Kept(HashTable<u32>),
    /// Each key, of `bytes` bytes every one, beside the number of its group: a row's key is told from a group's
    /// where the table finds it, without going to the keys kept.
    Inline { table: HashTable<Inline>, bytes: usize },
}

/// The groups of one partition of an aggregation.
#[derive(Debug)]
pub(crate) struct GroupTable {
    /// The key of every group, in the order of their numbers: what the groups give when they go out.
    values: Rows,
    table: Table,
    /// The keys read from `values` to tell a row's key from the key of a group ([`GroupTable::key_reads`]).
    reads: u64,
    /// The group each row of the batch being interned would be of, by its hash alone.
    found: Vec<u32>,
}

impl GroupTable {
    /// The number of groups.
    pub(crate) fn len(&self) -> usize {
        self.values.num_rows()
    }

    /// The bytes the groups hold.
    pub(crate) fn size(&self) -> usize {
        let table = match &self.table {
            Table::Kept(table) => table.allocated_bytes(),
            Table::Inline { table, .. } => table.allocated_bytes(),
        };
        self.values.size() + table
    }

    /// How many keys of groups were read from where they are kept, each at its own place in memory, to tell them
    /// from the key of a row.
    #[cfg(test)]
    fn key_reads(&self) -> u64 {
        self.reads
    }

    /// The number of the group of each of the rows `which` of `rows`, adding the groups not seen yet.
    pub(crate) fn intern(
        &mut self,
        rows: &Rows,
        which: &[usize],
        hashes: &[u64],
        out: &mut Vec<usize>,
    ) {
        out.clear();
        asked(which.len());
        match &mut self.table {
            Table::Kept(table) => {
                // The search of a row with the keys read as it goes: its key against those of the groups of its
                // hash and, if none is it, a new group.
                type Kept = HashTable<u32>;
                let search = |row: usize, table: &mut Kept, values: &mut Rows, reads: &mut u64| {
                    chained();
                    let key = rows.row(row);
                    let hash = hashes[row];
                    let kept = |&group: &u32| {
                        *reads += 1;
                        values.row(group as usize) == key
                    };
                    match table.find(hash, kept) {
                        Some(&group) => group as usize,
                        None => {
                            let group = values.num_rows();
                            values.push(key);
                            table.insert(hash, group as u32);
                            group
                        }
                    }
                };
                if self.values.num_rows() < STAGED_FROM {
                    // A table of few groups is in the cache: its rows are searched one after another, with
                    // nothing else done for each.
                    for &row in which {
                        chained();
                        let key = rows.row(row);
                        let hash = hashes[row];
                        let values = &self.values;
                        let reads = &mut self.reads;
                        let kept = |&group: &u32| {
                            *reads += 1;
                            values.row(group as usize) == key
                        };
                        let group = match table.find(hash, kept) {
                            Some(&group) => group as usize,
                            None => {
                                let group = self.values.num_rows();
                                self.values.push(key);
                                table.insert(hash, group as u32);
                                group
                            }
                        };
                        out.push(group);
                    }
                    return;
                }
                // By the hash alone: the group of the first key of each row's hash, with no key read.
                let found = &mut self.found;
                found.clear();
                found.extend(which.iter().map(|&row| {
                    table.find(hashes[row], |_| true).map_or(NO_GROUP, |&group| group)
                }));
                // The keys of those groups against the rows': another key of the same hash leaves the row
                // without a group here.
                let mut read = 0;
                for (found, &row) in found.iter_mut().zip(which) {
                    if *found != NO_GROUP {
                        read += 1;
                        if self.values.row(*found as usize) != rows.row(row) {
                            *found = NO_GROUP;
                        }
                    }
                }
                self.reads += read;
                // In the order of the rows, those without a group: a row before it in the batch may have added
                // its key, or its key may be another of its hash; if neither, its group is new.
                for (&found, &row) in found.iter().zip(which) {
                    out.push(match found {
                        NO_GROUP => search(row, table, &mut self.values, &mut self.reads),
                        group => group as usize,
                    });
                }
            }
            Table::Inline { table, bytes } => {
                for &row in which {
                    let key = rows.row(row);
                    let hash = hashes[row];
                    let inline = inline_key(key.data(), *bytes);
                    let group = match table.find(hash, |kept| kept.key == inline) {
                        Some(kept) => kept.group as usize,
                        None => {
                            let group = self.values.num_rows();
                            self.values.push(key);
                            table.insert(hash, Inline { key: inline, group: group as u32 });
                            group
                        }
                    };
                    out.push(group);
                }
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{Array, AsArray, Float64Array, ListArray};
    use teseladb_columns::datatypes::Float64Type;

    use super::*;

    fn groups_of(columns: &[ArrayRef]) -> (Vec<usize>, Vec<ArrayRef>) {
        let types: Vec<DataType> = columns.iter().map(|c| c.data_type().clone()).collect();
        let keys = KeyRows::try_new(&types, 7).expect("keys");
        let mut hashes = Vec::new();
        let rows = keys.rows(columns, &mut hashes).expect("rows");
        let mut table = keys.table();
        let mut out = Vec::new();
        let all: Vec<usize> = (0..columns[0].len()).collect();
        table.intern(&rows, &all, &hashes, &mut out);
        let taken = keys.take_columns(&mut table).expect("columns");
        (out, taken)
    }

    /// The groups of `columns`, each row interned, and the keys the table read back from where it keeps them.
    fn reads_of(columns: &[ArrayRef]) -> (usize, u64) {
        let types: Vec<DataType> = columns.iter().map(|c| c.data_type().clone()).collect();
        let keys = KeyRows::try_new(&types, 7).expect("keys");
        let mut hashes = Vec::new();
        let rows = keys.rows(columns, &mut hashes).expect("rows");
        let mut table = keys.table();
        let mut out = Vec::new();
        let all: Vec<usize> = (0..columns[0].len()).collect();
        table.intern(&rows, &all, &hashes, &mut out);
        // The groups are the first rows of each key, in their order, whatever the table keeps.
        let mut first = std::collections::HashMap::new();
        for (row, group) in out.iter().enumerate() {
            let key = rows.row(row).data().to_vec();
            assert_eq!(*first.entry(key).or_insert(*group), *group, "row {row}");
        }
        assert_eq!(first.len(), table.len());
        // Before the groups are given: giving them leaves the table as new.
        let reads = table.key_reads();
        let taken = keys.take_columns(&mut table).expect("columns");
        assert_eq!(taken[0].len(), first.len());
        (first.len(), reads)
    }

    /// The table told a row's key from a group's by reading the group's key from where the keys are kept, a place
    /// of its own in memory for each row of the input: with a million groups in ten million rows, the table of
    /// groups was 29.5 % of the node's CPU (025 campaign, profiled pass a1-pass). A key of one short fixed length,
    /// as a number or a date or a few of them, is kept in the table beside the number of its group.
    #[test]
    fn keys_of_one_short_length_are_told_apart_without_reading_the_keys_kept() {
        use teseladb_columns::array::{Int32Array, Int64Array, StringArray};
        let numbers: ArrayRef = Rc::new(Int64Array::from_iter((0..10_000).map(|n| {
            // A null among them, which is a key as any other.
            (n % 1_000 != 7).then_some(n % 1_000)
        })));
        let (groups, reads) = reads_of(&[Rc::clone(&numbers)]);
        assert_eq!(groups, 1_000);
        assert_eq!(reads, 0, "keys of nine bytes read back");
        // Two columns of fixed width, fourteen bytes.
        let small: ArrayRef = Rc::new(Int32Array::from_iter_values((0..10_000).map(|n| n % 3)));
        let (groups, reads) = reads_of(&[Rc::clone(&numbers), small]);
        assert_eq!(groups, 3_000);
        assert_eq!(reads, 0, "keys of fourteen bytes read back");
        // Texts have no one length: their keys stay where they were, and are read from there.
        let texts: ArrayRef = Rc::new(StringArray::from_iter_values(
            (0..10_000).map(|n| format!("text {}", n % 1_000)),
        ));
        let (groups, reads) = reads_of(&[texts]);
        assert_eq!(groups, 1_000);
        assert!(reads >= 9_000, "{reads} keys of texts read back");
        // Three numbers of eight bytes are past what the table keeps beside a group.
        let (groups, reads) = reads_of(&[Rc::clone(&numbers), Rc::clone(&numbers), numbers]);
        assert_eq!(groups, 1_000);
        assert!(reads >= 9_000, "{reads} keys of twenty-seven bytes read back");
    }

    /// The rows of a batch whose keys a large table already has are found in stages, none waiting for the key of
    /// another: only a row whose key no group had when its batch came is searched with the keys read as the
    /// search goes. Searched all that way, 4.3 million groups of a number and a text took 81 ns a row. A table of
    /// a few groups is in the cache, and its rows are searched one after another.
    #[test]
    fn a_row_whose_group_is_in_a_large_table_is_found_without_a_search_that_waits_for_keys() {
        use teseladb_columns::array::StringArray;
        let texts = |rows: std::ops::Range<usize>, of: usize| -> ArrayRef {
            Rc::new(StringArray::from_iter_values(rows.map(|n| format!("text {}", n % of))))
        };
        let keys = KeyRows::try_new(&[DataType::Utf8], 7).expect("keys");
        let mut table = keys.table();
        let (mut hashes, mut out) = (Vec::new(), Vec::new());
        CHAINED.with(|chained| chained.set(0));
        // The first batch brings ten thousand keys: each is searched as it is added.
        let rows = keys.rows(&[texts(0..10_000, 10_000)], &mut hashes).expect("rows");
        let all: Vec<usize> = (0..10_000).collect();
        table.intern(&rows, &all, &hashes, &mut out);
        assert_eq!((table.len(), CHAINED.with(|chained| chained.replace(0))), (10_000, 10_000));
        let first = out.clone();
        // The second brings them again and ten new ones, each twice.
        let again: Vec<String> = (0..10_000)
            .map(|n| format!("text {n}"))
            .chain((0..20).map(|n| format!("new {}", n % 10)))
            .collect();
        let again: ArrayRef = Rc::new(StringArray::from_iter_values(again));
        let rows = keys.rows(&[again], &mut hashes).expect("rows");
        let all: Vec<usize> = (0..10_020).collect();
        table.intern(&rows, &all, &hashes, &mut out);
        assert_eq!(table.len(), 10_010);
        assert_eq!(&out[..10_000], first.as_slice());
        assert_eq!(out[10_000..10_010], out[10_010..]);
        assert_eq!(out[10_000..10_010], (10_000..10_010).collect::<Vec<_>>());
        // Only the twenty rows of the new keys: the second of each finds the key the first added.
        assert_eq!(CHAINED.with(|chained| chained.replace(0)), 20);
        // A table of a thousand groups searches every row as it goes.
        let mut small = keys.table();
        let rows = keys.rows(&[texts(0..3_000, 1_000)], &mut hashes).expect("rows");
        let all: Vec<usize> = (0..3_000).collect();
        small.intern(&rows, &all, &hashes, &mut out);
        assert_eq!((small.len(), CHAINED.with(|chained| chained.replace(0))), (1_000, 3_000));
    }

    #[test]
    fn positive_and_negative_zero_fall_into_one_group_kept_as_positive_zero() {
        let zeros: ArrayRef = Rc::new(Float64Array::from(vec![0.0, -0.0, 0.0, 1.0]));
        let (groups, keys) = groups_of(&[zeros]);
        assert_eq!(groups, vec![0, 0, 0, 1]);
        let first = keys[0].as_primitive::<Float64Type>().value(0);
        assert!(first == 0.0 && first.is_sign_positive());
    }

    #[test]
    fn lists_that_differ_only_in_the_sign_of_a_zero_fall_into_one_group() {
        let lists: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Float64Type, _, _>(vec![
            Some(vec![Some(0.0)]),
            Some(vec![Some(-0.0)]),
        ]));
        let (groups, _) = groups_of(&[lists]);
        assert_eq!(groups, vec![0, 0]);
    }
}
