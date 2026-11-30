//! A statement from its text to its rows, as the node runs it on one shard: parsed, planned, analysed, optimized,
//! made physical and driven to its end over tables held in memory, with the tables of the operator queries of the
//! corpus (025 FR-016) at a small scale and an oracle that computes their answers row by row.
#![allow(dead_code)]

pub mod tables;

use std::ops::Deref;
use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{Array, RecordBatch};
use teseladb_columns::datatypes::{Schema, SchemaRef};
use teseladb_sqlexec::driver::StepStats;
use teseladb_sqlexec::memory::MemoryCatalogue;
#[allow(
    unused_imports,
    reason = "some test programs that share this module read the scans, others do not"
)]
pub use teseladb_sqlexec::memory::Scans;
use teseladb_sqlexec::operator::{Batch, StatementEnv};
use teseladb_sqlexec::stage::RangeInfo;
use teseladb_sqlplan::common::{Result, ScalarValue};

/// The tables of a statement, their rows and the functions of the node: the in-memory catalogue of the crate, with
/// what the tests add.
pub struct Catalogue(MemoryCatalogue);

impl Deref for Catalogue {
    type Target = MemoryCatalogue;

    fn deref(&self) -> &MemoryCatalogue {
        &self.0
    }
}

impl Catalogue {
    /// A catalogue with no tables and every function of the node.
    pub fn new() -> Self {
        Self(MemoryCatalogue::new())
    }

    /// The same catalogue with the table `name` of `batches`, spread over `ranges`.
    pub fn with_table(self, name: &str, batches: Vec<Batch>, ranges: Vec<RangeInfo>) -> Self {
        let schema = batches.first().map(RecordBatch::schema).expect("a table has a batch");
        Self(self.0.with_table(name, schema, batches, ranges))
    }

    /// The catalogue of the four tables of the operator queries.
    pub fn operators() -> Self {
        let mut catalogue = Self::new();
        for (name, batches) in tables::all() {
            let rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
            let ranges = (0..3)
                .map(|i| RangeInfo { id: i + 1, node: i as u32, rows: rows as u64 / 3 })
                .collect();
            catalogue = catalogue.with_table(name, batches, ranges);
        }
        catalogue
    }

    /// The rows of `sql` with steps of `units` units, or no limit, and what the steps did.
    pub fn run_with(&self, sql: &str, units: Option<u64>) -> Result<(Vec<Batch>, StepStats)> {
        self.run_in(sql, units, &env())
    }

    /// The rows of `sql`, as text.
    pub fn rows(&self, sql: &str) -> Vec<String> {
        let (batches, _) = self.run_with(sql, Some(97)).unwrap_or_else(|e| panic!("{sql}: {e}"));
        text_rows(&batches)
    }
}

/// The environment of the statements: a large account, batches of 1,024 rows and a fixed seed.
pub fn env() -> StatementEnv {
    StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 34))
}

/// A value as the tests compare it: floats with four decimals, nulls as `NULL`.
pub fn text(value: &ScalarValue) -> String {
    match value {
        _ if value.is_null() => "NULL".to_owned(),
        ScalarValue::Float64(Some(v)) => format!("{v:.4}"),
        ScalarValue::Float32(Some(v)) => format!("{v:.4}"),
        other => other.to_string(),
    }
}

/// Each row of `batches` as its values joined by `|`.
pub fn text_rows(batches: &[Batch]) -> Vec<String> {
    let mut out = Vec::new();
    for batch in batches {
        for row in 0..batch.num_rows() {
            let values: Vec<String> = batch
                .columns()
                .iter()
                .map(|column| {
                    text(&ScalarValue::try_from_array(column.as_ref(), row).expect("a value"))
                })
                .collect();
            out.push(values.join("|"));
        }
    }
    out
}

/// `rows` sorted, for results whose order SQL does not fix.
pub fn sorted(mut rows: Vec<String>) -> Vec<String> {
    rows.sort();
    rows
}

/// The schema of `batches`, for tests that look at the names.
pub fn schema_of(batches: &[Batch]) -> SchemaRef {
    batches.first().map(RecordBatch::schema).unwrap_or_else(|| Rc::new(Schema::empty()))
}

/// Whether a column of `batches` has a null.
pub fn has_null(batches: &[Batch], column: usize) -> bool {
    batches.iter().any(|batch| batch.column(column).null_count() > 0)
}
