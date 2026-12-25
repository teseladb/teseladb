//! Where the operators of a section take their batches from: the tables, by columns or by rows, and other nodes.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_columns::array::ArrayRef;
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_rel_core::columns::{BATCH_ROWS, ColumnBuilder, ColumnScan};
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::services::{Direction, RowScan, ScanSpec};
use teseladb_rel_core::{Datum, Relation, Row, Session, SqlResult};
use teseladb_sqlplan::common::SqlError as BatchError;

use super::expr::type_of;
use super::run::{Failure, Feed};
use crate::exchange::{Part, Share};
use crate::node::PlanNode;
use crate::rows::Kept;
use crate::state::EState;

type Result<T> = std::result::Result<T, Failure>;

/// The most bytes a batch takes from the rows, unless it has only one.
const BATCH_BYTES: usize = 8 << 20;
/// The largest value in a column whose bytes are all together: a batch of them fits in one.
const TOGETHER_BYTES: usize = 128 << 10;

/// Where the batches of a source come from.
pub(super) enum Origin {
    Table(Table),
    Node(PlanNode),
}

/// The scan of a table: by columns when the store has them.
enum Opened {
    Batches(Box<dyn ColumnScan>),
    Rows(Box<dyn RowScan>),
}

/// A table. When its section runs again its batches are the same, because they are read at the same snapshot and before any
/// condition: from the second time on they are kept, while they fit in `work_mem`.
pub(super) struct Table {
    rel: Rc<Relation>,
    columns: Vec<i16>,
    share: Share,
    scan: Option<Opened>,
    kept: Option<Kept<RecordBatch>>,
    /// Whether they did not fit.
    is_large: bool,
}

/// A source as the session sees it.
pub(super) struct Leaf {
    pub from: Origin,
    pub storages: Vec<Storage>,
    pub schema: SchemaRef,
    pub feed: Rc<RefCell<Feed>>,
}

pub(super) fn schema_of(storages: &[Storage], views: bool) -> SchemaRef {
    let field = |(i, s): (usize, &Storage)| Field::new(i.to_string(), type_of(*s, views), true);
    Rc::new(Schema::new(storages.iter().enumerate().map(field).collect::<Vec<_>>()))
}

fn batch_of(schema: &SchemaRef, columns: Vec<ArrayRef>, rows: usize) -> Result<RecordBatch> {
    let options = RecordBatchOptions::new().with_row_count(Some(rows));
    RecordBatch::try_new_with_options(schema.clone(), columns, &options)
        .map_err(|e| Failure::Columns(e.into()))
}

/// A batch while it is made from rows.
struct Filling {
    builders: Vec<ColumnBuilder>,
    views: bool,
    rows: usize,
    bytes: usize,
}

impl Filling {
    fn new(storages: &[Storage], views: bool) -> Filling {
        let builders = storages.iter().map(|s| ColumnBuilder::new(*s, views)).collect();
        Filling { builders, views, rows: 0, bytes: 0 }
    }

    fn is_full(&self) -> bool {
        self.rows >= BATCH_ROWS || self.bytes >= BATCH_BYTES
    }

    fn add<'a>(&mut self, values: impl Iterator<Item = Option<&'a Datum>>) -> Result<()> {
        for (builder, value) in self.builders.iter_mut().zip(values) {
            if let Some(Datum::Bytes(value)) = value {
                if !self.views && value.len() > TOGETHER_BYTES {
                    let error = "a value is too long for a column";
                    return Err(Failure::Columns(BatchError::Execution(error.into())));
                }
                self.bytes += value.len();
            }
            builder.push(value)?;
        }
        self.rows += 1;
        Ok(())
    }

    fn finish(mut self, schema: &SchemaRef) -> Result<Option<RecordBatch>> {
        if self.rows == 0 {
            return Ok(None);
        }
        let columns = self.builders.iter_mut().map(ColumnBuilder::finish).collect();
        batch_of(schema, columns, self.rows).map(Some)
    }
}

impl Table {
    pub fn new(rel: Rc<Relation>, columns: Vec<i16>, share: Share) -> Table {
        Table { rel, columns, share, scan: None, kept: None, is_large: false }
    }

    /// The same one from its start.
    pub fn again(mut self, s: &Session) -> Table {
        let is_whole = self.share.part() == Part::WHOLE && !self.share.moved();
        self.share.again();
        match (&mut self.kept, &mut self.scan) {
            (Some(kept), Some(scan)) if is_whole => {
                kept.restart();
                scan.given_again(1, 0);
            }
            (_, scan) => {
                let ran = scan.take().is_some();
                self.kept = (ran && is_whole && !self.is_large).then(|| Kept::new(s));
            }
        }
        self
    }

    fn open(&mut self, s: &mut Session) -> SqlResult<Opened> {
        let part = self.share.part();
        let store = self.share.store(s, &self.rel)?;
        if let Some(scan) = store.scan_columns(s, &self.rel, &self.columns, (part.at, part.of))? {
            return Ok(Opened::Batches(scan));
        }
        let spec = ScanSpec { columns: Some(self.columns.clone()), ..ScanSpec::default() };
        Ok(Opened::Rows(self.share.open(s, &self.rel, spec)?))
    }

    fn next(
        &mut self,
        s: &mut Session,
        schema: &SchemaRef,
        storages: &[Storage],
    ) -> Result<Option<RecordBatch>> {
        if let Some(batch) = self.kept.as_mut().and_then(|kept| kept.next(Direction::Forward)) {
            if let (Some(batch), Some(scan)) = (batch, &mut self.scan) {
                scan.given_again(0, batch.num_rows() as i64);
            }
            return Ok(batch.cloned());
        }
        let batch = self.read(s, schema, storages)?;
        let size = RecordBatch::get_array_memory_size;
        if self.kept.as_mut().is_some_and(|kept| !kept.keep(batch.as_ref(), size)) {
            (self.kept, self.is_large) = (None, true);
        }
        Ok(batch)
    }

    /// The next batch of the store.
    fn read(
        &mut self,
        s: &mut Session,
        schema: &SchemaRef,
        storages: &[Storage],
    ) -> Result<Option<RecordBatch>> {
        if self.scan.is_none() {
            self.scan = Some(self.open(s)?);
        }
        match &mut self.scan {
            None => Ok(None),
            Some(Opened::Batches(scan)) => {
                let Some(batch) = scan.next(s)? else { return Ok(None) };
                let mut columns = Vec::with_capacity(batch.num_columns());
                for (column, field) in batch.columns().iter().zip(schema.fields()) {
                    columns.push(if column.data_type() == field.data_type() {
                        column.clone()
                    } else {
                        cast(column, field.data_type()).map_err(|e| Failure::Columns(e.into()))?
                    });
                }
                batch_of(schema, columns, batch.num_rows()).map(Some)
            }
            Some(Opened::Rows(scan)) => {
                let mut batch = Filling::new(storages, has_views(schema));
                while !batch.is_full() {
                    let Some(row) = scan.next(s, Direction::Forward)? else { break };
                    s.check()?;
                    if self.share.takes() {
                        batch.add(self.columns.iter().map(|column| row.row.get(*column)))?;
                    }
                }
                batch.finish(schema)
            }
        }
    }
}

impl Opened {
    fn given_again(&mut self, starts: i64, rows: i64) {
        match self {
            Opened::Batches(scan) => scan.given_again(starts, rows),
            Opened::Rows(scan) => scan.given_again(starts, rows),
        }
    }
}

fn has_views(schema: &SchemaRef) -> bool {
    schema.fields().iter().any(|f| f.data_type() == &DataType::BinaryView)
}

impl Leaf {
    /// The next batch, or `None` at the end.
    pub fn next(&mut self, s: &mut Session, es: &Rc<EState>) -> Result<Option<RecordBatch>> {
        let node = match &mut self.from {
            Origin::Table(table) => return table.next(s, &self.schema, &self.storages),
            Origin::Node(node) => node,
        };
        let mut batch = Filling::new(&self.storages, has_views(&self.schema));
        while !batch.is_full() {
            let Some(slot) = node.next(s, es, Direction::Forward)? else { break };
            let Row(values) = &slot.row;
            batch.add(values.iter().map(Option::as_ref))?;
        }
        batch.finish(&self.schema)
    }
}
