//! The groups of an aggregation: the values of the group keys of each group, in the row format, and the node's open
//! hash table from the hash of those bytes to the number of the group. It is the original's grouping by rows
//! (`GroupValuesRows`) over the node's table, which grows in stretches so no insertion rebuilds it whole.

use teseladb_columns::array::ArrayRef;
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::DataType;
use teseladb_columns::hash_table::HashTable;
use teseladb_columns::row::{Row, RowConverter, Rows, SortField};
use teseladb_hash::Keyed;
use teseladb_sqlplan::common::Result;

/// The key rows of the batches of an aggregation, their hashes, and the converter every partition shares.
#[derive(Debug)]
pub(crate) struct KeyRows {
    converter: RowConverter,
    keyed: Keyed,
    types: Vec<DataType>,
}

impl KeyRows {
    /// Keys of `types`, hashed with `seed`.
    pub(crate) fn try_new(types: &[DataType], seed: u64) -> Result<Self> {
        let converter =
            RowConverter::new(types.iter().map(|t| SortField::new(t.clone())).collect())?;
        Ok(Self { converter, keyed: Keyed::new(seed), types: types.to_vec() })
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

    /// The rows of `columns` and the hash of each.
    pub(crate) fn rows(&self, columns: &[ArrayRef], hashes: &mut Vec<u64>) -> Result<Rows> {
        let rows = self.converter.convert_columns(columns)?;
        hashes.clear();
        hashes.extend(rows.iter().map(|row| self.keyed.bytes(row.data())));
        Ok(rows)
    }

    /// The empty groups of a partition.
    pub(crate) fn table(&self) -> GroupTable {
        GroupTable { values: self.converter.empty_rows(0, 0), table: HashTable::new() }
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

/// The groups of one partition of an aggregation.
#[derive(Debug)]
pub(crate) struct GroupTable {
    values: Rows,
    table: HashTable<u32>,
}

impl GroupTable {
    /// The number of groups.
    pub(crate) fn len(&self) -> usize {
        self.values.num_rows()
    }

    /// The bytes the groups hold.
    pub(crate) fn size(&self) -> usize {
        self.values.size() + self.table.allocated_bytes()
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
        for &row in which {
            let key = rows.row(row);
            let hash = hashes[row];
            let values = &self.values;
            let group = match self.table.find(hash, |&group| values.row(group as usize) == key) {
                Some(&group) => group as usize,
                None => {
                    let group = self.values.num_rows();
                    self.values.push(key);
                    self.table.insert(hash, group as u32);
                    group
                }
            };
            out.push(group);
        }
    }
}
