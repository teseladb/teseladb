//! The groups of an aggregation: the values of the group keys of each group, in the row format, and the node's open
//! hash table from the hash of those bytes to the number of the group. It is the original's grouping by rows
//! (`GroupValuesRows`) over the node's table, which grows in stretches so no insertion rebuilds it whole.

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
        GroupTable { values: self.converter.empty_rows(0, 0), table, reads: 0 }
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
        match &mut self.table {
            Table::Kept(table) => {
                for &row in which {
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
