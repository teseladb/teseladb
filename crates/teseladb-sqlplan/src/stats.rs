//! The statistics of a table made of those of its ranges (025 FR-049, 010 FR-029).
//!
//! Each range of a collection keeps, recomputed when it compacts, how many documents it has and, for its indexed
//! fields, how many distinct values, how many nulls and the smallest and the largest. The planner chooses the build
//! side and the order of joins with them. A table is all its ranges: its rows are their sum, its bounds the widest
//! of theirs and its nulls their sum. The distinct values of the table are at least those of its range with the
//! most and at most the sum of all; the estimate is the first, the one that does not count twice a value that two
//! ranges share. Every figure is an estimate, and a field one range does not know is unknown for the table.

use std::collections::BTreeMap;

use teseladb_columns::datatypes::Schema;

use crate::common::ScalarValue;
use crate::common::stats::{ColumnStatistics, Precision, Statistics};

/// What a range knows of one of its fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FieldStatistics {
    /// How many distinct values the field has in the range.
    pub distinct: Option<u64>,
    /// How many documents of the range have the field null or missing.
    pub nulls: Option<u64>,
    /// The smallest value of the field in the range.
    pub min: Option<ScalarValue>,
    /// The largest value of the field in the range.
    pub max: Option<ScalarValue>,
}

/// What a range knows of itself: its documents and its fields, by name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RangeStatistics {
    /// How many documents the range has.
    pub documents: u64,
    /// The fields the range has statistics for.
    pub fields: BTreeMap<String, FieldStatistics>,
}

impl RangeStatistics {
    /// A range of so many documents, with no statistics of its fields yet.
    pub fn new(documents: u64) -> Self {
        Self { documents, fields: BTreeMap::new() }
    }

    /// The range with the statistics of one field.
    pub fn with_field(mut self, name: impl Into<String>, field: FieldStatistics) -> Self {
        self.fields.insert(name.into(), field);
        self
    }
}

fn count(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// The statistics of a field over all the ranges, or `None` when a range does not know the field.
fn column(name: &str, ranges: &[RangeStatistics]) -> ColumnStatistics {
    let mut known = ranges.iter().map(|range| range.fields.get(name));
    let Some(fields) =
        known.by_ref().collect::<Option<Vec<_>>>().filter(|fields| !fields.is_empty())
    else {
        return ColumnStatistics::new_unknown();
    };
    let sum = |of: fn(&FieldStatistics) -> Option<u64>| {
        fields.iter().map(|field| of(field)).sum::<Option<u64>>()
    };
    let nulls = sum(|field| field.nulls);
    let distinct = fields.iter().map(|field| field.distinct).collect::<Option<Vec<_>>>();
    let bound = |of: fn(&FieldStatistics) -> Option<&ScalarValue>, wider: std::cmp::Ordering| {
        let values = fields.iter().map(|field| of(field)).collect::<Option<Vec<_>>>()?;
        values
            .into_iter()
            .try_fold(None::<&ScalarValue>, |widest, value| match widest {
                None => Some(Some(value)),
                Some(widest) => match value.partial_cmp(widest)? {
                    order if order == wider => Some(Some(value)),
                    _ => Some(Some(widest)),
                },
            })?
            .cloned()
    };
    let estimate = |value: Option<ScalarValue>| value.map_or(Precision::Absent, Precision::Inexact);
    ColumnStatistics {
        null_count: nulls.map_or(Precision::Absent, |n| Precision::Inexact(count(n))),
        min_value: estimate(bound(|field| field.min.as_ref(), std::cmp::Ordering::Less)),
        max_value: estimate(bound(|field| field.max.as_ref(), std::cmp::Ordering::Greater)),
        sum_value: Precision::Absent,
        distinct_count: distinct
            .and_then(|distinct| distinct.into_iter().max())
            .map_or(Precision::Absent, |d| Precision::Inexact(count(d))),
        ..ColumnStatistics::new_unknown()
    }
}

/// The statistics of a table of `schema` made of those of its ranges, one column for each field of the schema.
pub fn table_statistics(schema: &Schema, ranges: &[RangeStatistics]) -> Statistics {
    let rows: u64 = ranges.iter().map(|range| range.documents).sum();
    Statistics {
        num_rows: Precision::Inexact(count(rows)),
        total_byte_size: Precision::Absent,
        column_statistics: schema
            .fields()
            .iter()
            .map(|field| column(field.name(), ranges))
            .collect(),
    }
}
