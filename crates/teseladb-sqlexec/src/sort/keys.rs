//! The keys of a sort in the row format: bytes whose order is the order of the sort, so two rows compare as two
//! byte strings, as the original's sort and merge compare them.

use std::rc::Rc;

use teseladb_columns::array::ArrayRef;
use teseladb_columns::datatypes::Schema;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::row::{RowConverter, Rows, SortField};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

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
pub fn sort_batch(keys: &SortKeys, batch: &RecordBatch) -> Result<(RecordBatch, Rows)> {
    let rows = keys.rows(batch)?;
    let mut order: Vec<u32> = (0..batch.num_rows() as u32).collect();
    order.sort_by(|&a, &b| rows.row(a as usize).cmp(&rows.row(b as usize)));
    let mut sorted_rows = keys.empty_rows(order.len(), rows.size());
    for &index in &order {
        sorted_rows.push(rows.row(index as usize));
    }
    let indices = teseladb_columns::array::UInt32Array::from(order);
    let sorted = teseladb_columns::compute::take_record_batch(batch, &indices)?;
    Ok((sorted, sorted_rows))
}
