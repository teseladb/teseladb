//! The keys of a sort in the row format: bytes whose order is the order of the sort, so two rows compare as two
//! byte strings, as the original's sort and merge compare them.

use std::rc::Rc;

use teseladb_columns::array::ArrayRef;
use teseladb_columns::datatypes::Schema;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::row::{RowConverter, Rows, SortField};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

use super::merge::head;

/// The expressions of a sort and the converter of their values to rows.
#[derive(Debug)]
pub struct SortKeys {
    exprs: Vec<PhysicalSortExpr>,
    converter: RowConverter,
}

impl SortKeys {
    /// The keys `exprs` over batches with `schema`.
    pub fn try_new(exprs: Vec<PhysicalSortExpr>, schema: &Schema) -> Result<Rc<Self>> {
        let fields = exprs
            .iter()
            .map(|sort| Ok(SortField::new_with_options(sort.expr.data_type(schema)?, sort.options)))
            .collect::<Result<Vec<_>>>()?;
        Ok(Rc::new(Self { exprs, converter: RowConverter::new(fields)? }))
    }

    /// The expressions.
    pub fn exprs(&self) -> &[PhysicalSortExpr] {
        &self.exprs
    }

    /// The key of each row of `batch`.
    pub fn rows(&self, batch: &RecordBatch) -> Result<Rows> {
        let columns = self
            .exprs
            .iter()
            .map(|sort| sort.expr.evaluate(batch)?.into_array(batch.num_rows()))
            .collect::<Result<Vec<ArrayRef>>>()?;
        Ok(self.converter.convert_columns(&columns)?)
    }

    /// Empty keys with room for `rows` rows of `bytes` bytes.
    pub fn empty_rows(&self, rows: usize, bytes: usize) -> Rows {
        self.converter.empty_rows(rows, bytes)
    }

    /// The bytes the converter holds.
    pub fn size(&self) -> usize {
        self.converter.size()
    }
}

/// `batch` sorted by `keys`, with its keys in the new order. Equal keys keep the order they came in.
///
/// Each row is sorted with the first bytes of its key beside it, as a number ([`head`]): two rows are told by
/// their numbers, in the array being sorted, and only two with the same number go to where the keys are. Sorted
/// by their numbers of row alone, every comparison read two keys from the rows: sorting each batch was 8 % and
/// 10 % of the CPU of two sorts of ten million rows (025 campaign, profiled pass `t1-all`).
pub fn sort_batch(keys: &SortKeys, batch: &RecordBatch) -> Result<(RecordBatch, Rows)> {
    let rows = keys.rows(batch)?;
    let mut order: Vec<(u128, u32)> = (0..batch.num_rows() as u32)
        .map(|row| (head(rows.row(row as usize).data()), row))
        .collect();
    order.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| rows.row(a.1 as usize).cmp(&rows.row(b.1 as usize)))
            .then(a.1.cmp(&b.1))
    });
    let mut sorted_rows = keys.empty_rows(order.len(), rows.size());
    for &(_, index) in &order {
        sorted_rows.push(rows.row(index as usize));
    }
    let indices = teseladb_columns::array::UInt32Array::from_iter_values(
        order.iter().map(|&(_, index)| index),
    );
    let sorted = teseladb_columns::compute::take_record_batch(batch, &indices)?;
    Ok((sorted, sorted_rows))
}
